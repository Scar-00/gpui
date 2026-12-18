use super::{WgpuContextHandle, WgpuRenderTarget};
pub(crate) use gpui::EffectGroup as Group;
pub use gpui::{BlendMode, Filter, GradientFill, GradientFillKind};
use wgpu::util::DeviceExt;
#[derive(Clone, Copy)]
pub struct ColorMatrix(pub [[f32; 5]; 4]);

impl ColorMatrix {
    /// The matrix that leaves colors unchanged.
    pub const IDENTITY: Self = Self([
        [1.0, 0.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0, 0.0],
    ]);

    /// Combines the color adjustments of a filter chain, in order, or returns `None` when the
    /// chain has none.
    pub fn for_filters(filters: &[Filter]) -> Option<Self> {
        filters
            .iter()
            .filter_map(Self::for_filter)
            .reduce(|combined, next| combined.then(next))
    }

    /// The matrix for a single filter, as defined by the CSS Filter Effects specification.
    fn for_filter(filter: &Filter) -> Option<Self> {
        let matrix = match *filter {
            Filter::Blur(_)
            | Filter::DropShadow { .. }
            | Filter::Noise {
                grain_size: _,
                seed: _,
            }
            | Filter::Grain { .. }
            | Filter::Mask(_)
            | Filter::Fill(_) => return None,
            Filter::Brightness(amount) => Self::scale_and_offset(amount.max(0.0), 0.0),
            Filter::Contrast(amount) => {
                let amount = amount.max(0.0);
                Self::scale_and_offset(amount, 0.5 - 0.5 * amount)
            }
            Filter::Invert(amount) => {
                let amount = amount.clamp(0.0, 1.0);
                Self::scale_and_offset(1.0 - 2.0 * amount, amount)
            }
            Filter::Opacity(amount) => {
                let mut matrix = Self::IDENTITY;
                matrix.0[3][3] = amount.clamp(0.0, 1.0);
                matrix
            }
            Filter::Grayscale(amount) => {
                let rest = 1.0 - amount.clamp(0.0, 1.0);
                Self::rgb([
                    [
                        0.2126 + 0.7874 * rest,
                        0.7152 - 0.7152 * rest,
                        0.0722 - 0.0722 * rest,
                    ],
                    [
                        0.2126 - 0.2126 * rest,
                        0.7152 + 0.2848 * rest,
                        0.0722 - 0.0722 * rest,
                    ],
                    [
                        0.2126 - 0.2126 * rest,
                        0.7152 - 0.7152 * rest,
                        0.0722 + 0.9278 * rest,
                    ],
                ])
            }
            Filter::Sepia(amount) => {
                let rest = 1.0 - amount.clamp(0.0, 1.0);
                Self::rgb([
                    [
                        0.393 + 0.607 * rest,
                        0.769 - 0.769 * rest,
                        0.189 - 0.189 * rest,
                    ],
                    [
                        0.349 - 0.349 * rest,
                        0.686 + 0.314 * rest,
                        0.168 - 0.168 * rest,
                    ],
                    [
                        0.272 - 0.272 * rest,
                        0.534 - 0.534 * rest,
                        0.131 + 0.869 * rest,
                    ],
                ])
            }
            Filter::Saturate(amount) => {
                let amount = amount.max(0.0);
                Self::rgb([
                    [
                        0.213 + 0.787 * amount,
                        0.715 - 0.715 * amount,
                        0.072 - 0.072 * amount,
                    ],
                    [
                        0.213 - 0.213 * amount,
                        0.715 + 0.285 * amount,
                        0.072 - 0.072 * amount,
                    ],
                    [
                        0.213 - 0.213 * amount,
                        0.715 - 0.715 * amount,
                        0.072 + 0.928 * amount,
                    ],
                ])
            }
            Filter::HueRotate(degrees) => {
                let (sin, cos) = degrees.to_radians().sin_cos();
                Self::rgb([
                    [
                        0.213 + cos * 0.787 - sin * 0.213,
                        0.715 - cos * 0.715 - sin * 0.715,
                        0.072 - cos * 0.072 + sin * 0.928,
                    ],
                    [
                        0.213 - cos * 0.213 + sin * 0.143,
                        0.715 + cos * 0.285 + sin * 0.140,
                        0.072 - cos * 0.072 - sin * 0.283,
                    ],
                    [
                        0.213 - cos * 0.213 - sin * 0.787,
                        0.715 - cos * 0.715 + sin * 0.715,
                        0.072 + cos * 0.928 + sin * 0.072,
                    ],
                ])
            }
        };
        Some(matrix)
    }

    /// Scales the color channels by `scale` and adds `offset`, leaving alpha unchanged.
    fn scale_and_offset(scale: f32, offset: f32) -> Self {
        Self([
            [scale, 0.0, 0.0, 0.0, offset],
            [0.0, scale, 0.0, 0.0, offset],
            [0.0, 0.0, scale, 0.0, offset],
            [0.0, 0.0, 0.0, 1.0, 0.0],
        ])
    }

    /// Mixes the color channels with `rgb`, leaving alpha unchanged.
    fn rgb(rgb: [[f32; 3]; 3]) -> Self {
        let mut matrix = Self::IDENTITY;
        for (row, coefficients) in matrix.0.iter_mut().zip(rgb) {
            row[..3].copy_from_slice(&coefficients);
        }
        matrix
    }

    /// The matrix that applies `self` and then `next`.
    pub fn then(self, next: Self) -> Self {
        let mut combined = [[0.0; 5]; 4];
        for (row, next_row) in combined.iter_mut().zip(next.0) {
            for (column, value) in row.iter_mut().enumerate() {
                let carried: f32 = (0..4)
                    .map(|index| next_row[index] * self.0[index][column])
                    .sum();
                *value = if column == 4 {
                    carried + next_row[4]
                } else {
                    carried
                };
            }
        }
        Self(combined)
    }
}

/// How the last pass of [`WgpuEffects::run`] combines the filtered source with a backdrop.
#[derive(Clone, Copy)]
pub(crate) enum Composite {
    /// Composite over the whole backdrop.
    Full,
    /// Composite over the backdrop inside the region, rounded by device-pixel radii (top left,
    /// top right, bottom right, bottom left) and faded by opacity. Elsewhere keep the source.
    Clip {
        corner_radii: [f32; 4],
        opacity: f32,
    },
    /// Blend colors with the backdrop but keep the source alpha, so drawing the result
    /// source-over the same backdrop completes CSS `mix-blend-mode` compositing.
    Blend,
}

/// Reuse this pipeline across frames on the same device. Textures use straight alpha.
pub struct WgpuEffects {
    context: WgpuContextHandle,
    pipeline: wgpu::RenderPipeline,
}

impl WgpuEffects {
    pub fn new(context: &WgpuContextHandle) -> Self {
        let device = context.device();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("GPUI effects"),
            source: wgpu::ShaderSource::Wgsl(include_str!("effects.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("GPUI effects"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                targets: &[Some(context.texture_format().into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            context: context.clone(),
            pipeline,
        }
    }

    /// Apply filters in order and optionally composite over a same-sized backdrop.
    pub fn apply(
        &self,
        source: &WgpuRenderTarget,
        filters: &[Filter],
        backdrop: Option<(&WgpuRenderTarget, BlendMode)>,
    ) -> anyhow::Result<WgpuRenderTarget> {
        self.run(
            source,
            filters,
            backdrop.map(|(target, mode)| (target, mode, Composite::Full)),
            None,
        )
    }

    pub(crate) fn run(
        &self,
        source: &WgpuRenderTarget,
        filters: &[Filter],
        backdrop: Option<(&WgpuRenderTarget, BlendMode, Composite)>,
        region: Option<[f32; 4]>,
    ) -> anyhow::Result<WgpuRenderTarget> {
        let device = self.context.device();
        let size = source.size();
        for input in std::iter::once(source).chain(backdrop.map(|(target, _, _)| target)) {
            anyhow::ensure!(
                input.device.as_ref() == device
                    && input.size() == size
                    && (region.is_some() || input.format() == self.context.texture_format()),
                "incompatible effect input"
            );
        }
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut draw =
            |src: &WgpuRenderTarget, dst: &WgpuRenderTarget, params: &[[f32; 4]; 520]| {
                let target = WgpuRenderTarget::new(&self.context, size);
                let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("effect parameters"),
                    contents: bytemuck::cast_slice(params),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &self.pipeline.get_bind_group_layout(0),
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(src.view()),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(dst.view()),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: buffer.as_entire_binding(),
                        },
                    ],
                });
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target.view(),
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &bindings, &[]);
                pass.draw(0..3, 0..1);
                drop(pass);
                target
            };
        let mut current = source.clone();
        let mut params = [[0.0; 4]; 520];
        params[0] = region.unwrap_or([0., 0., size.width.0 as f32, size.height.0 as f32]);
        if region.is_some() {
            params[1][0] = 12.;
            current = draw(&current, &current, &params);
        }
        for filter in filters {
            match filter {
                Filter::Fill(g) | Filter::Mask(g) => {
                    anyhow::ensure!(g.stops.len() <= 256, "at most 256 gradient stops");
                    let kind = match g.kind {
                        GradientFillKind::Linear => 1.,
                        GradientFillKind::Radial => 2.,
                        GradientFillKind::Conic => 3.,
                    };
                    params[1] = [
                        if matches!(filter, Filter::Fill(_)) {
                            if region.is_some() { 13. } else { 5. }
                        } else {
                            6.
                        },
                        0.,
                        g.angle,
                        kind,
                    ];
                    params[2] = [
                        g.center.x,
                        g.center.y,
                        g.stops.len() as f32,
                        g.color_space as u32 as f32,
                    ];
                    let mut position = 0f32;
                    for (i, stop) in g.stops.iter().enumerate() {
                        position = position.max(stop.percentage).min(1.);
                        let c = stop.color;
                        params[8 + 2 * i] = [c.h, c.s, c.l, c.a];
                        params[9 + 2 * i][0] = position;
                    }
                }
                Filter::Noise { grain_size, seed } => {
                    params[1] = [14., 0., f32::from_bits(*seed), grain_size.max(0.25)]
                }
                Filter::Grain {
                    amount,
                    seed,
                    cell_size,
                } => {
                    params[1] = [
                        8.,
                        *amount,
                        f32::from_bits(*seed),
                        (*cell_size).max(1) as f32,
                    ]
                }
                Filter::Blur(sigma) | Filter::DropShadow { sigma, .. } => {
                    anyhow::ensure!(sigma.is_finite() && *sigma <= 128., "invalid blur radius");
                    let mut blurred = current.clone();
                    if *sigma > 0. {
                        for mode in [9., 10.] {
                            params[1] = [mode, *sigma, 0., 0.];
                            blurred = draw(&blurred, &blurred, &params);
                        }
                    }
                    current = if let Filter::DropShadow { offset, color, .. } = filter {
                        params[1] = [11., 0., offset.x, offset.y];
                        params[7] = [color.r, color.g, color.b, color.a];
                        draw(&current, &blurred, &params)
                    } else {
                        blurred
                    };
                    continue;
                }
                Filter::Brightness(_)
                | Filter::Contrast(_)
                | Filter::Grayscale(_)
                | Filter::HueRotate(_)
                | Filter::Invert(_)
                | Filter::Opacity(_)
                | Filter::Saturate(_)
                | Filter::Sepia(_) => {
                    params[1][0] = 7.;
                    let matrix = ColorMatrix::for_filter(filter).expect("color adjustment");
                    for (i, row) in matrix.0.iter().enumerate() {
                        params[3 + i].copy_from_slice(&row[..4]);
                        params[7][i] = row[4];
                    }
                }
            }
            current = draw(&current, &current, &params);
        }
        if let Some((dst, mode, composite)) = backdrop {
            params[1][0] = mode as u32 as f32;
            params[1][1] = match composite {
                Composite::Full => 0.,
                Composite::Clip {
                    corner_radii,
                    opacity,
                } => {
                    params[2] = corner_radii;
                    params[1][2] = opacity;
                    1.
                }
                Composite::Blend => 2.,
            };
            current = draw(&current, dst, &params);
        }
        self.context.queue().submit([encoder.finish()]);
        Ok(current)
    }
}

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, Window,
};

/// Isolate the child and apply filters in paint order. Other renderers draw the child unchanged.
pub fn filtered(child: impl IntoElement, filters: impl IntoIterator<Item = Filter>) -> Filtered {
    Filtered {
        child: child.into_any_element(),
        backdrop: vec![],
        filters: filters.into_iter().collect(),
    }
}
/// Filter the already painted scene behind a child on wgpu.
pub fn backdrop_filtered(
    child: impl IntoElement,
    filters: impl IntoIterator<Item = Filter>,
) -> Filtered {
    Filtered {
        child: child.into_any_element(),
        filters: vec![],
        backdrop: filters.into_iter().collect(),
    }
}
pub struct Filtered {
    backdrop: Vec<Filter>,
    child: AnyElement,
    filters: Vec<Filter>,
}
impl Element for Filtered {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(atlas) =
            (window.sprite_atlas() as &dyn std::any::Any).downcast_ref::<crate::WgpuAtlas>()
        else {
            return self.child.paint(window, cx);
        };
        if self.filters.is_empty() && self.backdrop.is_empty() {
            return self.child.paint(window, cx);
        }
        let id = atlas.external.borrow_mut().reserve();
        let scale = window.scale_factor();
        let b = bounds.scale(scale);
        let region = [b.origin.x.0, b.origin.y.0, b.size.width.0, b.size.height.0];
        let group = Group {
            id,
            region,
            corner_radii: [0.; 4],
            opacity: window.effect_opacity(),
            backdrop: std::mem::take(&mut self.backdrop),
            blend: BlendMode::Normal,
            filters: std::mem::take(&mut self.filters),
        };
        let size = window.viewport_size();
        window.paint_isolated(
            std::rc::Rc::new(group),
            gpui::AtlasTile {
                texture_id: id,
                tile_id: gpui::TileId(0),
                padding: 0,
                bounds: Bounds::new(Default::default(), size.to_device_pixels(scale)),
            },
            |window| self.child.paint(window, cx),
        );
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use gpui::{
        AnyElement, Entity, HeadlessAppContext, StyleRefinement, div, linear_color_stop,
        linear_gradient, noise, point, prelude::*, px, rgb, rgba, size,
    };
    use std::{rc::Rc, sync::Arc};

    fn headless() -> HeadlessAppContext {
        HeadlessAppContext::with_platform(
            Arc::new(crate::CosmicTextSystem::new_without_system_fonts(
                "sans-serif",
            )),
            Arc::new(()),
            || Ok(Some(Box::new(crate::WgpuHeadlessRenderer::new()?))),
        )
    }

    fn draw<V: Render>(
        cx: &mut HeadlessAppContext,
        handle: gpui::WindowHandle<V>,
    ) -> anyhow::Result<gpui::BgraImage> {
        cx.update_window(handle.into(), |_, window, cx| window.draw(cx).clear(cx))?;
        cx.capture_screenshot(handle.into())
    }

    /// Paints `case(true)` (fluent styles) or `case(false)` (`filtered`) at (8, 8) over a
    /// two-tone background, so backdrop filters have content to sample.
    struct Case {
        fluent: bool,
        case: Rc<dyn Fn(bool) -> AnyElement>,
    }
    impl Render for Case {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .relative()
                .size_full()
                .bg(rgb(0x2050c0))
                .child(div().absolute().size_full().w(px(14.)).bg(rgb(0xf0a020)))
                .child(
                    div()
                        .absolute()
                        .left(px(8.))
                        .top(px(8.))
                        .child((self.case)(self.fluent)),
                )
        }
    }

    #[test]
    fn fluent_styles_match_filtered() -> anyhow::Result<()> {
        let square = || div().size(px(16.)).bg(rgba(0x80402080)).rounded(px(3.));
        let gradient = GradientFill::linear(
            90.,
            [
                linear_color_stop(gpui::red(), 0.),
                linear_color_stop(gpui::blue(), 1.),
            ],
        );
        let mask = linear_gradient(
            90.,
            linear_color_stop(gpui::transparent_white(), 0.),
            linear_color_stop(gpui::white(), 1.),
        );
        let shadow = gpui::hsla(0., 0., 0., 0.6);
        // The headless window has a scale factor of 2, and styled blur radii are twice the
        // standard deviation, so `px(n)` blurs by `n` device pixels.
        let cases: Vec<(&str, Rc<dyn Fn(bool) -> AnyElement>)> = vec![
            (
                "invert",
                Rc::new(move |fluent| match fluent {
                    true => square().invert(1.).into_any_element(),
                    false => filtered(square(), [Filter::Invert(1.)]).into_any_element(),
                }),
            ),
            (
                "blur",
                Rc::new(move |fluent| match fluent {
                    true => square().blur(px(3.)).into_any_element(),
                    false => filtered(square(), [Filter::Blur(3.)]).into_any_element(),
                }),
            ),
            (
                "drop shadow",
                Rc::new(move |fluent| match fluent {
                    true => square()
                        .drop_shadow(point(px(2.), px(1.)), px(4.), shadow)
                        .into_any_element(),
                    false => filtered(
                        square(),
                        [Filter::DropShadow {
                            offset: point(4., 2.),
                            sigma: 4.,
                            color: shadow.into(),
                        }],
                    )
                    .into_any_element(),
                }),
            ),
            (
                "color chain",
                Rc::new(move |fluent| match fluent {
                    true => square()
                        .hue_rotate(90.)
                        .saturate(1.5)
                        .brightness(0.8)
                        .sepia(0.3)
                        .contrast(1.2)
                        .filter_grayscale(0.2)
                        .into_any_element(),
                    false => filtered(
                        square(),
                        [
                            Filter::HueRotate(90.),
                            Filter::Saturate(1.5),
                            Filter::Brightness(0.8),
                            Filter::Sepia(0.3),
                            Filter::Contrast(1.2),
                            Filter::Grayscale(0.2),
                        ],
                    )
                    .into_any_element(),
                }),
            ),
            (
                "replaced chain",
                Rc::new(move |fluent| match fluent {
                    true => square()
                        .invert(1.)
                        .filter(vec![Filter::Opacity(0.5), Filter::Blur(1.)])
                        .into_any_element(),
                    false => filtered(square(), [Filter::Opacity(0.5), Filter::Blur(2.)])
                        .into_any_element(),
                }),
            ),
            (
                "mask",
                Rc::new(move |fluent| match fluent {
                    true => square().mask_image(mask).into_any_element(),
                    false => filtered(square(), [Filter::Mask(mask.into())]).into_any_element(),
                }),
            ),
            (
                "grain",
                Rc::new(move |fluent| match fluent {
                    true => square().grain(0.4, 7, 2).into_any_element(),
                    false => filtered(
                        square(),
                        [Filter::Grain {
                            amount: 0.4,
                            seed: 7,
                            cell_size: 2,
                        }],
                    )
                    .into_any_element(),
                }),
            ),
            (
                "gradient fill",
                Rc::new(move |fluent| match fluent {
                    true => div()
                        .size(px(16.))
                        .rounded(px(3.))
                        .bg(gradient.clone())
                        .into_any_element(),
                    false => filtered(
                        div().size(px(16.)).rounded(px(3.)).bg(gpui::white()),
                        [Filter::Fill(gradient.clone())],
                    )
                    .into_any_element(),
                }),
            ),
            (
                "noise fill",
                Rc::new(move |fluent| match fluent {
                    true => div()
                        .size(px(16.))
                        .bg(noise(gpui::white(), 2., 9))
                        .into_any_element(),
                    false => filtered(
                        div().size(px(16.)).bg(gpui::white()),
                        [Filter::Noise {
                            grain_size: 2.,
                            seed: 9,
                        }],
                    )
                    .into_any_element(),
                }),
            ),
            (
                "backdrop",
                Rc::new(move |fluent| match fluent {
                    true => div()
                        .size(px(16.))
                        .bg(rgba(0xffffff30))
                        .backdrop_blur(px(3.))
                        .backdrop_saturate(1.5)
                        .into_any_element(),
                    false => backdrop_filtered(
                        div().size(px(16.)).bg(rgba(0xffffff30)),
                        [Filter::Blur(3.), Filter::Saturate(1.5)],
                    )
                    .into_any_element(),
                }),
            ),
        ];
        let mut cx = headless();
        let first = cases[0].1.clone();
        let handle = cx.open_window(size(px(32.), px(32.)), |_, cx| {
            cx.new(|_| Case {
                fluent: true,
                case: first,
            })
        })?;
        let plain = {
            handle.update(&mut cx, |view, _, cx| {
                view.case = Rc::new(|_| div().into_any_element());
                cx.notify();
            })?;
            draw(&mut cx, handle)?
        };
        for (name, case) in cases {
            let mut images = Vec::new();
            for fluent in [true, false] {
                handle.update(&mut cx, |view, _, cx| {
                    view.fluent = fluent;
                    view.case = case.clone();
                    cx.notify();
                })?;
                images.push(draw(&mut cx, handle)?);
            }
            assert!(
                images[0].pixels() == images[1].pixels(),
                "{name}: fluent output differs from filtered"
            );
            assert!(
                images[0].pixels() != plain.pixels(),
                "{name}: nothing was painted"
            );
        }
        Ok(())
    }

    struct Blend(gpui::Rgba);
    impl Render for Blend {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().bg(rgb(0xff8000)).child(
                div()
                    .size(px(8.))
                    .bg(self.0)
                    .drop_shadow(point(px(4.), px(0.)), px(0.), gpui::white())
                    .mix_blend_mode(BlendMode::Multiply),
            )
        }
    }

    #[test]
    fn mix_blend_mode_composites_once_over_the_backdrop() -> anyhow::Result<()> {
        let mut cx = headless();
        let handle = cx.open_window(size(px(16.), px(8.)), |_, cx| {
            cx.new(|_| Blend(rgba(0x80402080)))
        })?;
        let image = draw(&mut cx, handle)?;
        let pixel = |x: usize| image.pixels()[x];
        let near = |actual: [u8; 4], expected: [u8; 4]| {
            actual
                .iter()
                .zip(expected)
                .all(|(actual, expected)| actual.abs_diff(expected) <= 3)
        };
        // Half of the multiplied color (0.5, 0.125, 0) over the backdrop (1, 0.5, 0), in BGRA.
        // Half of the multiplied color (0.5, 0.125, 0) over the backdrop (1, 0.5, 0), in BGRA.
        assert!(near(pixel(4), [0, 80, 191, 255]), "{:?}", pixel(4));
        // The element over its half-transparent white shadow, multiplied, at 75% coverage.
        assert!(near(pixel(12), [0, 80, 191, 255]), "{:?}", pixel(12));
        // Multiplying by white keeps the backdrop, also outside the element bounds, where a
        // plain composite would lighten it.
        assert!(near(pixel(20), [0, 128, 255, 255]), "{:?}", pixel(20));
        // Uncovered pixels keep the backdrop without doubling translucent paint.
        assert_eq!(pixel(30), [0, 128, 255, 255]);
        Ok(())
    }

    struct Glass(usize);
    impl Render for Glass {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0 += 1;
            div().size_full().rounded(px(6.)).backdrop_invert(1.)
        }
    }
    struct Page {
        glass: Entity<Glass>,
        color: gpui::Hsla,
    }
    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().bg(self.color).child(
                self.glass
                    .clone()
                    .cached(StyleRefinement::default().size(px(16.))),
            )
        }
    }

    #[test]
    fn cached_backdrop_recaptures_changed_paint_inside_rounded_bounds() -> anyhow::Result<()> {
        let mut cx = headless();
        let glass = cx.new(|_| Glass(0));
        let handle = cx.open_window(size(px(24.), px(16.)), |_, cx| {
            cx.new(|_| Page {
                glass: glass.clone(),
                color: gpui::white(),
            })
        })?;
        // Device pixels at scale 2: 48 wide, the glass covers x < 32.
        let at = |image: &gpui::BgraImage, x: usize, y: usize| image.pixels()[y * 48 + x][0];
        for (color, page, inverted) in [(gpui::white(), 255, 0), (gpui::black(), 0, 255)] {
            handle.update(&mut cx, |page, _, cx| {
                page.color = color;
                cx.notify();
            })?;
            let image = draw(&mut cx, handle)?;
            assert_eq!(at(&image, 16, 16), inverted, "center");
            assert_eq!(at(&image, 16, 0), inverted, "top edge");
            assert_eq!(at(&image, 0, 0), page, "rounded corner");
            assert_eq!(at(&image, 40, 16), page, "outside");
        }
        cx.update(|cx| assert_eq!(glass.read(cx).0, 1, "glass was rendered again"));
        Ok(())
    }

    struct Faded;
    impl Render for Faded {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .bg(gpui::white())
                .child(div().size(px(8.)).opacity(0.5).backdrop_invert(1.))
        }
    }

    #[test]
    fn opacity_fades_the_backdrop_replacement() -> anyhow::Result<()> {
        let mut cx = headless();
        let handle = cx.open_window(size(px(16.), px(8.)), |_, cx| cx.new(|_| Faded))?;
        let image = draw(&mut cx, handle)?;
        let inside = image.pixels()[4][0];
        assert!(inside.abs_diff(128) <= 2, "{inside}");
        assert_eq!(image.pixels()[24][0], 255);
        Ok(())
    }
}
