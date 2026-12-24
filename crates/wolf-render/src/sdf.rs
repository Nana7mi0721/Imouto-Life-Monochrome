//! 2D signed-distance-field (SDF) vector primitives and scissor batches.
//!
//! Used both for in-game logical vector widgets (such as the AP gauge on the
//! `1024x576` canvas) and for native-DPI shell overlay panels drawn on the
//! swapchain after the blit and eye-care filter.

use bytemuck::{Pod, Zeroable};

/// Initial SDF instance buffer capacity.
pub(crate) const INITIAL_SDF_CAPACITY: u32 = 64;

/// One 2D SDF vector primitive in target pixel coordinates.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct SdfPrimitive {
    /// Destination bounding box `[x, y, w, h]` in target pixels (origin top-left).
    pub rect: [f32; 4],
    /// Straight-alpha interior fill RGBA in `0.0..=1.0`.
    pub fill_color: [f32; 4],
    /// Straight-alpha border stroke RGBA in `0.0..=1.0`.
    pub border_color: [f32; 4],
    /// `[corner_radius, border_width, feather_px, shape_kind]`.
    pub params: [f32; 4],
}

impl SdfPrimitive {
    /// Byte size of one SDF primitive instance; matches `array_stride`.
    pub const SIZE: usize = std::mem::size_of::<Self>();

    /// Shape kind tag for a rounded rectangle.
    pub const SHAPE_ROUNDED_RECT: f32 = 0.0;
    /// Shape kind tag for a filled circle (with optional inset border).
    pub const SHAPE_CIRCLE: f32 = 1.0;
    /// Shape kind tag for a hollow stroked ring / touch ripple.
    pub const SHAPE_RING: f32 = 2.0;

    /// A rounded rectangle with optional inset border stroke.
    #[must_use]
    pub const fn rounded_rect(
        rect: [f32; 4],
        corner_radius: f32,
        fill_color: [f32; 4],
        border_width: f32,
        border_color: [f32; 4],
    ) -> Self {
        Self {
            rect,
            fill_color,
            border_color,
            params: [corner_radius, border_width, 1.0, Self::SHAPE_ROUNDED_RECT],
        }
    }

    /// A filled circle centred at `center` with `radius` in target pixels.
    #[must_use]
    pub fn circle(center: [f32; 2], radius: f32, fill_color: [f32; 4]) -> Self {
        let r = radius.max(0.0);
        Self {
            rect: [center[0] - r, center[1] - r, r * 2.0, r * 2.0],
            fill_color,
            border_color: [0.0; 4],
            params: [r, 0.0, 1.0, Self::SHAPE_CIRCLE],
        }
    }

    /// A hollow stroked ring centred at `center` with outer `radius` and `border_width`.
    #[must_use]
    pub fn ring(center: [f32; 2], radius: f32, border_width: f32, border_color: [f32; 4]) -> Self {
        let r = radius.max(0.0);
        Self {
            rect: [center[0] - r, center[1] - r, r * 2.0, r * 2.0],
            fill_color: [0.0; 4],
            border_color,
            params: [r, border_width.max(0.0), 1.0, Self::SHAPE_RING],
        }
    }

    /// Override the anti-aliasing feather width in target pixels.
    #[must_use]
    pub const fn with_feather(mut self, feather_px: f32) -> Self {
        self.params[2] = feather_px;
        self
    }

    /// Set or override the inset border stroke width and colour.
    #[must_use]
    pub const fn with_border(mut self, border_width: f32, border_color: [f32; 4]) -> Self {
        self.params[1] = border_width;
        self.border_color = border_color;
        self
    }
}

/// Vertex layout for the SDF instance buffer: four `vec4<f32>`, stepped per instance.
pub(crate) const SDF_ATTRS: [wgpu::VertexAttribute; 4] =
    wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4];

/// A group of SDF primitives sharing an optional integer scissor clip rectangle.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SdfBatch {
    /// Optional integer scissor rectangle `[x, y, w, h]` in target pixels.
    ///
    /// Clamped to the render target before calling `set_scissor_rect`; an empty
    /// clamped rectangle skips the entire batch.
    pub clip: Option<[u32; 4]>,
    /// Primitives drawn in slice order inside `clip`.
    pub primitives: Vec<SdfPrimitive>,
}

impl SdfBatch {
    /// Create an unclipped batch of SDF primitives.
    #[must_use]
    pub fn new(primitives: Vec<SdfPrimitive>) -> Self {
        Self {
            clip: None,
            primitives,
        }
    }

    /// Create a scissor-clipped batch of SDF primitives.
    #[must_use]
    pub fn clipped(clip: [u32; 4], primitives: Vec<SdfPrimitive>) -> Self {
        Self {
            clip: Some(clip),
            primitives,
        }
    }
}

/// Clamp an integer scissor rectangle `[x, y, w, h]` to `target` `[width, height]`.
///
/// Returns `None` when the intersection is empty so the caller skips the draw
/// rather than issuing an invalid zero-sized or out-of-bounds scissor.
#[must_use]
pub fn clamp_scissor(clip: [u32; 4], target: [u32; 2]) -> Option<[u32; 4]> {
    let [x, y, w, h] = clip;
    let [tw, th] = target;
    if x >= tw || y >= th || w == 0 || h == 0 {
        return None;
    }
    let clamped_w = w.min(tw - x);
    let clamped_h = h.min(th - y);
    if clamped_w == 0 || clamped_h == 0 {
        return None;
    }
    Some([x, y, clamped_w, clamped_h])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitive_is_sixteen_floats() {
        assert_eq!(SdfPrimitive::SIZE, 64);
        assert_eq!(SdfPrimitive::SIZE, SDF_ATTRS.len() * 16);
    }

    #[test]
    fn constructors_populate_expected_fields() {
        let rr = SdfPrimitive::rounded_rect(
            [10.0, 20.0, 100.0, 40.0],
            8.0,
            [0.1, 0.2, 0.3, 0.9],
            2.0,
            [1.0, 1.0, 1.0, 1.0],
        );
        assert_eq!(rr.rect, [10.0, 20.0, 100.0, 40.0]);
        assert_eq!(rr.params, [8.0, 2.0, 1.0, SdfPrimitive::SHAPE_ROUNDED_RECT]);

        let c = SdfPrimitive::circle([50.0, 60.0], 15.0, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(c.rect, [35.0, 45.0, 30.0, 30.0]);
        assert_eq!(c.params, [15.0, 0.0, 1.0, SdfPrimitive::SHAPE_CIRCLE]);

        let r = SdfPrimitive::ring([50.0, 60.0], 20.0, 3.0, [0.0, 1.0, 0.0, 0.8]).with_feather(1.5);
        assert_eq!(r.rect, [30.0, 40.0, 40.0, 40.0]);
        assert_eq!(r.params, [20.0, 3.0, 1.5, SdfPrimitive::SHAPE_RING]);
    }

    #[test]
    fn scissor_clamping_drops_empty_or_out_of_bounds_rects() {
        assert_eq!(
            clamp_scissor([10, 20, 100, 50], [1024, 576]),
            Some([10, 20, 100, 50])
        );
        assert_eq!(
            clamp_scissor([1000, 500, 100, 200], [1024, 576]),
            Some([1000, 500, 24, 76])
        );
        assert_eq!(clamp_scissor([1024, 0, 10, 10], [1024, 576]), None);
        assert_eq!(clamp_scissor([0, 576, 10, 10], [1024, 576]), None);
        assert_eq!(clamp_scissor([10, 10, 0, 10], [1024, 576]), None);
        assert_eq!(clamp_scissor([10, 10, 10, 0], [1024, 576]), None);
        assert_eq!(clamp_scissor([0, 0, 10, 10], [0, 0]), None);
    }
}
