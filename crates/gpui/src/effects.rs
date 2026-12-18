use crate::{AtlasTextureId, ColorSpace, LinearColorStop, Point, point};
/// A full-precision gradient with dynamically stored stops, rendered by wgpu.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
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
#[derive(
    Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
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
    /// Replace the color stops.
    pub fn with_stops(mut self, stops: impl IntoIterator<Item = LinearColorStop>) -> Self {
        self.stops = stops.into_iter().collect();
        self
    }
}

/// An elliptical gradient reaching the farthest corner, like CSS `radial-gradient(<from>, <to>)`.
/// Move its center with [`GradientFill::at`]. Painted by wgpu only.
pub fn radial_gradient(
    from: impl Into<LinearColorStop>,
    to: impl Into<LinearColorStop>,
) -> GradientFill {
    GradientFill::radial([from.into(), to.into()])
}

/// A clockwise sweep starting at `angle` degrees (`0.0` is up), like CSS
/// `conic-gradient(from <angle>, <from>, <to>)`. Painted by wgpu only.
pub fn conic_gradient(
    angle: f32,
    from: impl Into<LinearColorStop>,
    to: impl Into<LinearColorStop>,
) -> GradientFill {
    GradientFill::conic(angle, [from.into(), to.into()])
}

/// Styled blur and drop-shadow radii are standard deviations of twice this size, as in the
/// older GPUI CE fork.
pub(crate) const RADIUS_TO_STANDARD_DEVIATION: f32 = 0.5;

/// How an isolated content group blends with the content behind it (wgpu only).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(u32)]
#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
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

/// Operations are applied in slice order. `Blur` and `DropShadow` take standard deviations.
/// Distances are device pixels in `filtered(...)` and logical pixels in styles, except grain
/// and noise cells, which are always device pixels.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum Filter {
    Fill(GradientFill),
    Noise {
        grain_size: f32,
        seed: u32,
    },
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
        color: crate::Rgba,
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
/// CSS-style filters, backdrop filters, masks and blending for any [`crate::Styled`] element.
/// Lengths are logical pixels unless noted. Native renderers paint the subtree unchanged.
pub trait StyledEffects: crate::Styled {
    /// Blur this subtree, like CSS `filter: blur(<radius>)`. Appends to the filter chain.
    /// The standard deviation is half the radius, as in the older GPUI CE fork (wgpu only).
    fn blur(mut self, value: impl Into<crate::Pixels>) -> Self {
        self.style()
            .filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Blur(
                f32::from(value.into()) * RADIUS_TO_STANDARD_DEVIATION,
            ));
        self
    }
    /// Append a brightness operation to the filter chain.
    fn brightness(mut self, value: f32) -> Self {
        self.style()
            .filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Brightness(value));
        self
    }
    /// Append a contrast operation to the filter chain.
    fn contrast(mut self, value: f32) -> Self {
        self.style()
            .filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Contrast(value));
        self
    }
    /// Append a grayscale operation to the filter chain.
    fn filter_grayscale(mut self, value: f32) -> Self {
        self.style()
            .filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Grayscale(value));
        self
    }
    /// Append a hue rotation, in degrees, to the filter chain.
    fn hue_rotate(mut self, value: f32) -> Self {
        self.style()
            .filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::HueRotate(value));
        self
    }
    /// Append an invert operation to the filter chain.
    fn invert(mut self, value: f32) -> Self {
        self.style()
            .filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Invert(value));
        self
    }
    /// Append a saturate operation to the filter chain.
    fn saturate(mut self, value: f32) -> Self {
        self.style()
            .filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Saturate(value));
        self
    }
    /// Append a sepia operation to the filter chain.
    fn sepia(mut self, value: f32) -> Self {
        self.style()
            .filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Sepia(value));
        self
    }
    /// Replace the filter chain.
    fn filter(mut self, filters: impl Into<Vec<crate::Filter>>) -> Self {
        self.style().filter = Some(filters.into());
        self
    }
    /// Blur earlier paint behind this element, like CSS `backdrop-filter: blur(<radius>)`.
    /// Appends to the backdrop chain. The standard deviation is half the radius (wgpu only).
    fn backdrop_blur(mut self, value: impl Into<crate::Pixels>) -> Self {
        self.style()
            .backdrop_filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Blur(
                f32::from(value.into()) * RADIUS_TO_STANDARD_DEVIATION,
            ));
        self
    }
    /// Append a brightness operation to the backdrop filter chain.
    fn backdrop_brightness(mut self, value: f32) -> Self {
        self.style()
            .backdrop_filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Brightness(value));
        self
    }
    /// Append a contrast operation to the backdrop filter chain.
    fn backdrop_contrast(mut self, value: f32) -> Self {
        self.style()
            .backdrop_filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Contrast(value));
        self
    }
    /// Append a grayscale operation to the backdrop filter chain.
    fn backdrop_grayscale(mut self, value: f32) -> Self {
        self.style()
            .backdrop_filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Grayscale(value));
        self
    }
    /// Append a hue rotation, in degrees, to the backdrop filter chain.
    fn backdrop_hue_rotate(mut self, value: f32) -> Self {
        self.style()
            .backdrop_filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::HueRotate(value));
        self
    }
    /// Append an invert operation to the backdrop filter chain.
    fn backdrop_invert(mut self, value: f32) -> Self {
        self.style()
            .backdrop_filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Invert(value));
        self
    }
    /// Append an opacity operation to the backdrop filter chain.
    fn backdrop_opacity(mut self, value: f32) -> Self {
        self.style()
            .backdrop_filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Opacity(value));
        self
    }
    /// Append a saturate operation to the backdrop filter chain.
    fn backdrop_saturate(mut self, value: f32) -> Self {
        self.style()
            .backdrop_filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Saturate(value));
        self
    }
    /// Append a sepia operation to the backdrop filter chain.
    fn backdrop_sepia(mut self, value: f32) -> Self {
        self.style()
            .backdrop_filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Sepia(value));
        self
    }
    /// Replace the backdrop filter chain.
    fn backdrop_filter(mut self, filters: impl Into<Vec<crate::Filter>>) -> Self {
        self.style().backdrop_filter = Some(filters.into());
        self
    }

    /// Blend the subtree with earlier paint.
    fn mix_blend_mode(mut self, mode: crate::BlendMode) -> Self {
        self.style().mix_blend_mode = Some(mode);
        self
    }
    /// Mask this subtree by a gradient's alpha, in element-relative coordinates (wgpu only).
    fn mask_image(mut self, mask: impl Into<crate::GradientFill>) -> Self {
        self.style()
            .filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Mask(mask.into()));
        self
    }
    /// Append seeded grain. `cell_size` is in device pixels (wgpu only).
    fn grain(mut self, amount: f32, seed: u32, cell_size: u32) -> Self {
        self.style()
            .filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::Grain {
                amount,
                seed,
                cell_size,
            });
        self
    }
    /// Shadow the alpha of this subtree, like CSS `filter: drop-shadow(...)`. The standard
    /// deviation is half `blur_radius` (wgpu only).
    fn drop_shadow(
        mut self,
        offset: crate::Point<crate::Pixels>,
        blur_radius: impl Into<crate::Pixels>,
        color: impl Into<crate::Hsla>,
    ) -> Self {
        self.style()
            .filter
            .get_or_insert_with(Vec::new)
            .push(crate::Filter::DropShadow {
                offset: offset.map(f32::from),
                sigma: f32::from(blur_radius.into()) * RADIUS_TO_STANDARD_DEVIATION,
                color: color.into().into(),
            });
        self
    }
}

impl<T: crate::Styled> StyledEffects for T {}

#[doc(hidden)]
pub struct EffectGroup {
    pub id: AtlasTextureId,
    /// Element bounds in device pixels: x, y, width, height.
    pub region: [f32; 4],
    /// Backdrop clip radii in device pixels: top left, top right, bottom right, bottom left.
    pub corner_radii: [f32; 4],
    /// Inherited opacity, which fades the backdrop replacement like the element's own paint.
    pub opacity: f32,
    pub filters: Vec<Filter>,
    pub backdrop: Vec<Filter>,
    pub blend: BlendMode,
}

impl From<GradientFill> for crate::Fill {
    fn from(value: GradientFill) -> Self {
        Self::Gradient(value)
    }
}
impl From<crate::Background> for GradientFill {
    fn from(value: crate::Background) -> Self {
        use crate::color::BackgroundTag;
        match value.tag {
            BackgroundTag::LinearGradient => {
                Self::linear(value.gradient_angle_or_pattern_height, value.colors)
                    .color_space(value.color_space)
            }
            BackgroundTag::Solid | BackgroundTag::Checkerboard | BackgroundTag::PatternSlash => {
                Self::linear(0., [crate::linear_color_stop(value.solid, 0.)])
            }
        }
    }
}

/// Seeded grain with a variable alpha up to the supplied color opacity.
pub fn noise(color: impl Into<crate::Hsla>, grain_size: f32, seed: u32) -> crate::Fill {
    crate::Fill::Noise {
        color: color.into(),
        grain_size,
        seed,
    }
}

impl crate::Window {
    /// The opacity inherited by elements painted now. Effect groups bake it into their
    /// descriptor; cached views already include it in their reuse key.
    #[doc(hidden)]
    pub fn effect_opacity(&self) -> f32 {
        self.element_opacity()
    }

    pub(crate) fn paint_effect(
        &mut self,
        id: AtlasTextureId,
        bounds: crate::Bounds<crate::Pixels>,
        corner_radii: crate::Corners<crate::Pixels>,
        mut filters: Vec<Filter>,
        mut backdrop: Vec<Filter>,
        blend: BlendMode,
        paint: impl FnOnce(&mut Self),
    ) {
        let scale = self.scale_factor();
        for filter in filters.iter_mut().chain(&mut backdrop) {
            match filter {
                Filter::Blur(radius) => *radius *= scale,
                Filter::DropShadow {
                    offset,
                    sigma,
                    color: _,
                } => {
                    *offset = *offset * scale;
                    *sigma *= scale;
                }
                Filter::Brightness(_)
                | Filter::Contrast(_)
                | Filter::Grayscale(_)
                | Filter::HueRotate(_)
                | Filter::Invert(_)
                | Filter::Opacity(_)
                | Filter::Saturate(_)
                | Filter::Sepia(_)
                | Filter::Fill(_)
                | Filter::Mask(_)
                | Filter::Noise {
                    grain_size: _,
                    seed: _,
                }
                | Filter::Grain {
                    amount: _,
                    seed: _,
                    cell_size: _,
                } => {}
            }
        }
        let b = bounds.scale(scale);
        let crate::Corners {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        } = corner_radii.scale(scale);
        self.paint_isolated(
            std::rc::Rc::new(EffectGroup {
                id,
                region: [b.origin.x.0, b.origin.y.0, b.size.width.0, b.size.height.0],
                corner_radii: [top_left.0, top_right.0, bottom_right.0, bottom_left.0],
                opacity: self.element_opacity(),
                filters,
                backdrop,
                blend,
            }),
            crate::AtlasTile {
                texture_id: id,
                tile_id: crate::TileId(0),
                padding: 0,
                bounds: crate::Bounds::new(
                    Default::default(),
                    self.viewport_size().to_device_pixels(scale),
                ),
            },
            paint,
        );
    }
}
