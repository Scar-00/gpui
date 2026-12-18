use super::*;
use std::sync::Weak;

#[derive(Clone)]
pub struct WgpuContextHandle(WgpuContext);
impl WgpuContextHandle {
    pub fn from_window(window: &gpui::Window) -> Option<Self> {
        let atlas = (window.sprite_atlas() as &dyn std::any::Any).downcast_ref::<WgpuAtlas>()?;
        atlas.context.borrow().clone().map(Self)
    }
    pub fn device(&self) -> &wgpu::Device {
        &self.0.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.0.queue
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
pub(super) struct ExternalTextures {
    pub(super) views: FxHashMap<AtlasTextureId, Weak<wgpu::TextureView>>,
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
        let id = AtlasTextureId {
            index: (1u32 << 31)
                .checked_add(self.next)
                .expect("external texture ids exhausted"),
            kind: AtlasTextureKind::Polychrome,
        };
        self.next += 1;
        self.views.insert(id, Arc::downgrade(view));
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
pub struct WgpuRenderTarget {
    texture: Arc<wgpu::Texture>,
    view: Arc<wgpu::TextureView>,
    device: Arc<wgpu::Device>,
    size: gpui::Size<gpui::DevicePixels>,
    format: wgpu::TextureFormat,
}

impl WgpuRenderTarget {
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
