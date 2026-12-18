use super::{WgpuContextHandle, WgpuRenderTarget};
use gpui::{ColorSpace, LinearColorStop, Point, point};
use wgpu::util::DeviceExt;
/// A full-precision gradient with dynamically stored stops, rendered by wgpu.
#[derive(Clone, Debug, PartialEq)]
pub struct GradientFill {
    /// Gradient geometry.
    pub kind: GradientFillKind,
    /// Start angle in degrees; zero points up, increasing clockwise.
    pub angle: f32,
    /// Center in fractions of the painted bounds.
    pub center: Point<f32>,
    /// Color interpolation space.
    pub color_space: ColorSpace,
    /// Ordered, full-precision color stops. Positions are fixed up at render time.
    pub stops: Vec<LinearColorStop>,
}

/// Geometry for a [`GradientFill`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientFillKind {
    /// A straight gradient line.
    Linear,
    /// An ellipse reaching the farthest corner.
    Radial,
    /// A clockwise sweep around the center.
    Conic,
}

impl GradientFill {
    /// A linear gradient. Empty input paints transparency; one stop paints a flat color.
    pub fn linear(angle: f32, stops: impl IntoIterator<Item = LinearColorStop>) -> Self {
        Self {
            kind: GradientFillKind::Linear,
            angle,
            center: point(0.5, 0.5),
            color_space: ColorSpace::Oklab,
            stops: stops.into_iter().collect(),
        }
    }
    /// An elliptical gradient.
    pub fn radial(stops: impl IntoIterator<Item = LinearColorStop>) -> Self {
        Self {
            kind: GradientFillKind::Radial,
            ..Self::linear(0.0, stops)
        }
    }
    /// A clockwise sweep, starting at `angle` degrees.
    pub fn conic(angle: f32, stops: impl IntoIterator<Item = LinearColorStop>) -> Self {
        Self {
            kind: GradientFillKind::Conic,
            ..Self::linear(angle, stops)
        }
    }
    /// Set the relative center of a radial or conic gradient.
    pub fn at(mut self, x: f32, y: f32) -> Self {
        self.center = point(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
        self
    }
    /// Choose the interpolation space.
    pub fn color_space(mut self, space: ColorSpace) -> Self {
        self.color_space = space;
        self
    }
}

/// How an isolated content group blends with the content behind it (wgpu only).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(u32)]
pub enum BlendMode {
    /// Standard source-over compositing.
    #[default]
    Normal = 0,
    /// Darkens by multiplying channels.
    Multiply = 1,
    /// Lightens with the inverse product.
    Screen = 2,
    /// Multiply on dark backdrops, screen on light backdrops.
    Overlay = 3,
    /// Absolute channel difference.
    Difference = 4,
}

/// Operations are applied in slice order. Distances are in device pixels.
#[derive(Clone, Debug)]
pub enum Filter {
    Fill(GradientFill),
    Mask(GradientFill),
    Grain {
        amount: f32,
        seed: u32,
        cell_size: u32,
    },
    Blur(f32),
    DropShadow {
        offset: Point<f32>,
        sigma: f32,
        color: gpui::Rgba,
    },
    /// Scales color channels: `0` is black, `1` leaves the content unchanged and larger values
    /// brighten it. Maps to CSS `brightness(<number>)`.
    Brightness(f32),
    /// Scales the distance of each channel from mid-gray: `0` is solid gray, `1` leaves the
    /// content unchanged. Maps to CSS `contrast(<number>)`.
    Contrast(f32),
    /// Converts to grayscale: `0` leaves the content unchanged, `1` is fully gray. Maps to CSS
    /// `grayscale(<number>)`.
    Grayscale(f32),
    /// Rotates hues around the color wheel by the given angle, in degrees. Maps to CSS
    /// `hue-rotate(<deg>)`.
    HueRotate(f32),
    /// Inverts colors: `0` leaves the content unchanged, `1` is fully inverted. Maps to CSS
    /// `invert(<number>)`.
    Invert(f32),
    /// Multiplies alpha: `1` leaves the content unchanged, `0` is fully transparent. Maps to CSS
    /// `opacity(<number>)`.
    Opacity(f32),
    /// Scales saturation: `0` is fully desaturated, `1` leaves the content unchanged and larger
    /// values over-saturate it. Maps to CSS `saturate(<number>)`.
    Saturate(f32),
    /// Converts to sepia: `0` leaves the content unchanged, `1` is fully sepia. Maps to CSS
    /// `sepia(<number>)`.
    Sepia(f32),
}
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
        self.run(source, filters, backdrop, None)
    }

    pub(crate) fn run(
        &self,
        source: &WgpuRenderTarget,
        filters: &[Filter],
        backdrop: Option<(&WgpuRenderTarget, BlendMode)>,
        region: Option<[f32; 4]>,
    ) -> anyhow::Result<WgpuRenderTarget> {
        let device = self.context.device();
        let size = source.size();
        for input in std::iter::once(source).chain(backdrop.map(|(target, _)| target)) {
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
        if let Some((dst, mode)) = backdrop {
            params[1][0] = mode as u32 as f32;
            params[1][1] = if region.is_some() { 1. } else { 0. };
            current = draw(&current, dst, &params);
        }
        self.context.queue().submit([encoder.finish()]);
        Ok(current)
    }
}

use gpui::{
    AnyElement, App, AtlasTextureId, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Window,
};

pub(crate) struct Group {
    pub id: AtlasTextureId,
    pub region: [f32; 4],
    pub filters: Vec<Filter>,
    pub backdrop: Vec<Filter>,
    pub blend: BlendMode,
}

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
