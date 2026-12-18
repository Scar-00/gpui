use super::*;
use std::sync::Weak;

#[derive(Clone)]
pub struct WgpuContextHandle(pub(crate) WgpuContext);
impl WgpuContextHandle {
    pub fn from_window(window: &gpui::Window) -> Option<Self> {
        Self::from_atlas(window.sprite_atlas())
    }

    /// Access the same context in headless and windowed renderers.
    pub fn from_atlas(atlas: &dyn PlatformAtlas) -> Option<Self> {
        let atlas = (atlas as &dyn std::any::Any).downcast_ref::<WgpuAtlas>()?;
        atlas.context.borrow().clone().map(Self)
    }
    pub fn device(&self) -> &wgpu::Device {
        &self.0.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.0.queue
    }
    pub fn backend(&self) -> crate::WgpuBackend {
        self.0.backend()
    }
    pub fn features(&self) -> wgpu::Features {
        self.device().features()
    }
    pub fn limits(&self) -> wgpu::Limits {
        self.device().limits()
    }
    pub fn texture_format(&self) -> wgpu::TextureFormat {
        self.0.color_texture_format()
    }
    pub fn device_lost(&self) -> bool {
        self.0.device_lost()
    }
    pub fn is_same_device(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0.device, &other.0.device)
    }
}

// Allocate from the upper half of the index space so cached scenes can never
// mistake a dropped target for an ordinary atlas page.
#[derive(Default)]
pub(crate) struct ExternalTextures {
    pub(crate) views: FxHashMap<AtlasTextureId, Weak<wgpu::TextureView>>,
    next: u32,
}
impl ExternalTextures {
    fn register(&mut self, view: &Arc<wgpu::TextureView>) -> AtlasTextureId {
        self.views.retain(|_, v| v.strong_count() > 0);
        if let Some((id, _)) = self
            .views
            .iter()
            .find(|(_, v)| v.as_ptr() == Arc::as_ptr(view))
        {
            return *id;
        }
        let id = self.reserve();
        self.views.insert(id, Arc::downgrade(view));
        id
    }

    /// Effect groups reserve an id on every paint, so wrap within the upper half. An id is
    /// only reused after 2^31 later reservations, long after any scene that recorded it.
    pub(crate) fn reserve(&mut self) -> AtlasTextureId {
        let id = AtlasTextureId {
            index: (1u32 << 31) | self.next,
            kind: AtlasTextureKind::Polychrome,
        };
        self.next = self.next.wrapping_add(1) & !(1u32 << 31);
        id
    }
    pub(super) fn get(&self, id: AtlasTextureId) -> Option<WgpuTextureInfo> {
        Some(WgpuTextureInfo {
            view: (*self.views.get(&id)?.upgrade()?).clone(),
            generation: id.index.into(),
        })
    }
}
/// A reusable offscreen render target suitable for GPUI.
#[derive(Clone)]
pub struct WgpuRenderTarget {
    texture: Arc<wgpu::Texture>,
    pub(crate) view: Arc<wgpu::TextureView>,
    pub(crate) device: Arc<wgpu::Device>,
    size: gpui::Size<gpui::DevicePixels>,
    format: wgpu::TextureFormat,
}

impl WgpuRenderTarget {
    /// Wrap an existing straight-alpha color texture from this context's device.
    /// The caller must supply a texture created by this exact device.
    pub fn from_texture(
        context: &WgpuContextHandle,
        texture: Arc<wgpu::Texture>,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            texture.dimension() == wgpu::TextureDimension::D2
                && texture.depth_or_array_layers() == 1
                && texture.sample_count() == 1
                && texture
                    .usage()
                    .contains(wgpu::TextureUsages::TEXTURE_BINDING)
                && matches!(
                    texture.format(),
                    wgpu::TextureFormat::Bgra8Unorm
                        | wgpu::TextureFormat::Rgba8Unorm
                        | wgpu::TextureFormat::Rgba16Float
                ),
            "expected a sampleable, single-layer RGBA or BGRA texture"
        );
        Ok(Self {
            view: Arc::new(texture.create_view(&Default::default())),
            size: gpui::size(
                DevicePixels(texture.width() as i32),
                DevicePixels(texture.height() as i32),
            ),
            format: texture.format(),
            device: context.0.device.clone(),
            texture,
        })
    }

    /// Creates a render target using GPUI's surface format.
    pub fn new(context: &WgpuContextHandle, size: gpui::Size<gpui::DevicePixels>) -> Self {
        Self::with_format(context, size, context.texture_format())
    }

    /// Creates a render target with an explicit texture format.
    pub fn with_format(
        context: &WgpuContextHandle,
        size: gpui::Size<gpui::DevicePixels>,
        format: wgpu::TextureFormat,
    ) -> Self {
        let size = normalize_target_size(size);
        let texture = create_render_target_texture(context.device(), size, format);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            texture: Arc::new(texture),
            view: Arc::new(view),
            device: context.0.device.clone(),
            size,
            format,
        }
    }

    /// Resizes the target, preserving its texture format.
    pub fn resize(&mut self, context: &WgpuContextHandle, size: gpui::Size<gpui::DevicePixels>) {
        let size = normalize_target_size(size);
        if self.size == size && Arc::ptr_eq(&self.device, &context.0.device) {
            return;
        }

        *self = Self::with_format(context, size, self.format);
    }

    /// Returns the target texture for use as a GPUI surface.
    pub fn texture(&self) -> Arc<wgpu::Texture> {
        Arc::clone(&self.texture)
    }

    /// Creates a GPUI element that composites this target at its layout bounds.
    pub fn surface(&self) -> gpui::Canvas<()> {
        let view = self.view.clone();
        let device = self.device.clone();
        let size = self.size;
        gpui::canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let Some(atlas) =
                    (window.sprite_atlas() as &dyn std::any::Any).downcast_ref::<WgpuAtlas>()
                else {
                    return;
                };
                if !Arc::ptr_eq(&device, &atlas.state.borrow().backend.device) {
                    return;
                }
                let texture_id = atlas.external.borrow_mut().register(&view);
                window.paint_atlas_tile(
                    bounds,
                    AtlasTile {
                        texture_id,
                        tile_id: TileId(0),
                        padding: 0,
                        bounds: Bounds::new(Point::default(), size),
                    },
                    std::rc::Rc::new(view),
                );
            },
        )
    }

    /// Returns the target texture view for rendering.
    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Returns the target dimensions in device pixels.
    pub fn size(&self) -> gpui::Size<gpui::DevicePixels> {
        self.size
    }

    /// Returns the target texture format.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }
}

fn normalize_target_size(size: gpui::Size<gpui::DevicePixels>) -> gpui::Size<gpui::DevicePixels> {
    gpui::size(
        gpui::DevicePixels(size.width.0.max(1)),
        gpui::DevicePixels(size.height.0.max(1)),
    )
}

fn create_render_target_texture(
    device: &wgpu::Device,
    size: gpui::Size<gpui::DevicePixels>,
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gpui-custom-render-target"),
        size: wgpu::Extent3d {
            width: size.width.0 as u32,
            height: size.height.0 as u32,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::{BlendMode, Filter, GradientFill, WgpuEffects, WgpuHeadlessRenderer};
    use gpui::{
        ContentMask, PlatformHeadlessRenderer, PolychromeSprite, Scene, linear_color_stop, rgb,
        size,
    };
    #[test]
    fn ordered_effects_composite_through_atlas() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let atlas = renderer.sprite_atlas();
        let atlas = (atlas.as_ref() as &dyn std::any::Any)
            .downcast_ref::<WgpuAtlas>()
            .unwrap();
        let ctx = WgpuContextHandle::from_atlas(atlas).unwrap();
        let effects = WgpuEffects::new(&ctx);
        let dimensions = size(DevicePixels(32), DevicePixels(16));
        let blank = WgpuRenderTarget::new(&ctx, dimensions);
        let red = Filter::Fill(GradientFill::linear(
            90.,
            [linear_color_stop(rgb(0xff0000), 0.)],
        ));
        let base = effects.apply(&blank, &[red], None)?;
        let mask = GradientFill::linear(
            90.,
            [
                linear_color_stop(gpui::transparent_black(), 0.),
                linear_color_stop(gpui::white(), 1.),
            ],
        );
        let result = effects.apply(
            &base,
            &[
                Filter::Brightness(0.5),
                Filter::Invert(1.),
                Filter::Mask(mask),
            ],
            Some((&base, BlendMode::Difference)),
        )?;
        let texture_id = atlas.external.borrow_mut().register(&result.view);
        let bounds = Bounds::new(Point::default(), size(32.0.into(), 16.0.into()));
        let mut scene = Scene::default();
        scene.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            bounds,
            content_mask: ContentMask { bounds },
            opacity: 1.,
            grayscale: false.into(),
            corner_radii: Default::default(),
            tile: AtlasTile {
                texture_id,
                tile_id: TileId(0),
                padding: 0,
                bounds: Bounds::new(Point::default(), dimensions),
            },
        });
        scene.finish();
        let image = renderer.render_scene_to_image(&scene, dimensions)?;
        let left = image.pixels()[0];
        let right = image.pixels()[31];
        assert!(
            left[2] > 245 && left[0] < 10 && right[0] > 245 && right[2].abs_diff(128) < 6,
            "{left:?} {right:?}"
        );
        drop(result);
        assert!(atlas.get_texture_info(texture_id).is_none());
        Ok(())
    }
    #[test]
    fn isolated_gradient_respects_child_alpha_and_region() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let atlas = renderer.sprite_atlas();
        let atlas = (atlas.as_ref() as &dyn std::any::Any)
            .downcast_ref::<WgpuAtlas>()
            .unwrap();
        let id = atlas.external.borrow_mut().reserve();
        let dimensions = size(DevicePixels(32), DevicePixels(16));
        let bounds = Bounds::new(Point::default(), size(32.0.into(), 16.0.into()));
        let mut child = Scene::default();
        child.insert_primitive(gpui::Quad {
            order: 0,
            bounds: Bounds::new(
                Point::new(8.0.into(), 0.0.into()),
                size(16.0.into(), 16.0.into()),
            ),
            content_mask: ContentMask { bounds },
            border_style: gpui::BorderStyle::Solid,
            background: gpui::white().opacity(0.5).into(),
            border_color: gpui::transparent_black(),
            corner_radii: Default::default(),
            border_widths: Default::default(),
        });
        child.finish();
        let mut scene = Scene::default();
        let stops = [0xff0000, 0xff8000, 0x00ff00, 0x0080ff, 0x0000ff]
            .into_iter()
            .enumerate()
            .map(|(i, c)| linear_color_stop(rgb(c), i as f32 / 4.));
        scene.isolated.push((
            child,
            std::rc::Rc::new(crate::effects::Group {
                id,
                region: [8., 0., 16., 16.],
                corner_radii: [0.; 4],
                opacity: 1.,
                backdrop: vec![],
                blend: Default::default(),
                filters: vec![Filter::Fill(
                    GradientFill::linear(90., stops).color_space(gpui::ColorSpace::Srgb),
                )],
            }),
        ));
        scene.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            bounds,
            content_mask: ContentMask { bounds },
            opacity: 1.,
            grayscale: false.into(),
            corner_radii: Default::default(),
            tile: AtlasTile {
                texture_id: id,
                tile_id: TileId(0),
                padding: 0,
                bounds: Bounds::new(Point::default(), dimensions),
            },
        });
        scene.finish();
        for _ in 0..2 {
            let image = renderer.render_scene_to_image(&scene, dimensions)?;
            let p = image.pixels();
            assert_eq!(p[7][..3], [0, 0, 0]);
            assert!(
                p[8][2].abs_diff(128) < 4 && p[8][1] < 16 && p[23][0].abs_diff(128) < 4,
                "{:?} {:?}",
                p[8],
                p[23]
            );
        }
        Ok(())
    }
    #[test]
    fn backdrop_recaptures_changed_parent_on_replay() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let atlas = renderer.sprite_atlas();
        let atlas = (atlas.as_ref() as &dyn std::any::Any)
            .downcast_ref::<WgpuAtlas>()
            .unwrap();
        let id = atlas.external.borrow_mut().reserve();
        let dimensions = size(DevicePixels(32), DevicePixels(16));
        let bounds = Bounds::new(Point::default(), size(32.0.into(), 16.0.into()));
        let mut scene = Scene::default();
        for (color, expected) in [(gpui::white(), 0), (gpui::black(), 255)] {
            scene.clear();
            scene.insert_primitive(gpui::Quad {
                order: 0,
                bounds,
                content_mask: ContentMask { bounds },
                border_style: gpui::BorderStyle::Solid,
                background: color.into(),
                border_color: gpui::transparent_black(),
                corner_radii: Default::default(),
                border_widths: Default::default(),
            });
            scene.isolated.push((
                Scene::default(),
                std::rc::Rc::new(crate::effects::Group {
                    id,
                    region: [8., 0., 16., 16.],
                    corner_radii: [0.; 4],
                    opacity: 1.,
                    filters: vec![],
                    backdrop: vec![Filter::Invert(1.)],
                    blend: Default::default(),
                }),
            ));
            scene.insert_primitive(PolychromeSprite {
                order: 0,
                pad: 0,
                bounds,
                content_mask: ContentMask { bounds },
                opacity: 1.,
                grayscale: false.into(),
                corner_radii: Default::default(),
                tile: AtlasTile {
                    texture_id: id,
                    tile_id: TileId(0),
                    padding: 0,
                    bounds: Bounds::new(Point::default(), dimensions),
                },
            });
            scene.finish();

            let image = renderer.render_scene_to_image(&scene, dimensions)?;
            assert_eq!(image.pixels()[7][0], 255 - expected);
            assert_eq!(image.pixels()[8][0], expected);
        }
        Ok(())
    }
    #[test]
    fn gradient_geometry_hard_edges_and_seeded_grain() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let atlas = renderer.sprite_atlas();
        let atlas = (atlas.as_ref() as &dyn std::any::Any)
            .downcast_ref::<WgpuAtlas>()
            .unwrap();
        let ctx = WgpuContextHandle::from_atlas(atlas).unwrap();
        let effects = WgpuEffects::new(&ctx);
        let dimensions = size(DevicePixels(32), DevicePixels(32));
        let blank = WgpuRenderTarget::new(&ctx, dimensions);
        let mut render = |filters: &[Filter]| -> anyhow::Result<gpui::BgraImage> {
            let result = effects.apply(&blank, filters, None)?;
            let texture_id = atlas.external.borrow_mut().register(&result.view);
            let bounds = Bounds::new(Point::default(), size(32.0.into(), 32.0.into()));
            let mut scene = Scene::default();
            scene.insert_primitive(PolychromeSprite {
                order: 0,
                pad: 0,
                bounds,
                content_mask: ContentMask { bounds },
                opacity: 1.,
                grayscale: false.into(),
                corner_radii: Default::default(),
                tile: AtlasTile {
                    texture_id,
                    tile_id: TileId(0),
                    padding: 0,
                    bounds: Bounds::new(Point::default(), dimensions),
                },
            });
            scene.finish();
            renderer.render_scene_to_image(&scene, dimensions)
        };
        let stops = [
            linear_color_stop(rgb(0xff0000), 0.5),
            linear_color_stop(rgb(0x0000ff), 0.5),
        ];
        let radial = render(&[Filter::Fill(GradientFill::radial(stops).at(0.25, 0.5))])?;
        assert!(radial.pixels()[16 * 32 + 8][2] > 250 && radial.pixels()[31][0] > 250);
        let pie = render(&[Filter::Fill(GradientFill::conic(0., stops))])?;
        assert!(pie.pixels()[16 * 32 + 24][2] > 250 && pie.pixels()[16 * 32 + 8][0] > 250);
        let filters = [
            Filter::Fill(GradientFill::linear(
                0.,
                [linear_color_stop(rgb(0x808080), 0.)],
            )),
            Filter::Grain {
                amount: 0.8,
                seed: 42,
                cell_size: 4,
            },
        ];
        let first = render(&filters)?;
        let second = render(&filters)?;
        assert_eq!(first.as_bytes(), second.as_bytes());
        assert_eq!(first.pixels()[0], first.pixels()[3]);
        assert_ne!(first.pixels()[0], first.pixels()[4]);
        let shadow = render(&[
            Filter::Fill(GradientFill::linear(
                90.,
                [
                    linear_color_stop(gpui::white(), 0.5),
                    linear_color_stop(gpui::transparent_black(), 0.5),
                ],
            )),
            Filter::DropShadow {
                offset: gpui::point(4., 0.),
                sigma: 0.,
                color: rgb(0xff0000),
            },
            Filter::Invert(1.),
        ])?;
        assert_eq!(shadow.pixels()[17], [255, 255, 0, 255]);
        assert_eq!(shadow.pixels()[24], [0, 0, 0, 255]);
        Ok(())
    }
}
