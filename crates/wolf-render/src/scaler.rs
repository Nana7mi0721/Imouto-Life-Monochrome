//! Upscaling from the 1024x576 logical frame to the window.
//!
//! The default is an integer nearest-neighbour scale. A second pair of modes fits the
//! frame to the window with a fractional factor (nearest or linear), which is what makes
//! a 1920x1080 window use the whole panel instead of a 1x image surrounded by bars.
//!
//! Why integer is the default (docs/ARCHITECTURE.md §3.4): every pixel of a WOLF screen is authored
//! at a fixed size, and the `150` Picture command stores absolute coordinates written
//! against a 1024-wide screen. Scaling by 1.5 or 2.25 leaves some source pixels 1 screen
//! pixel wide and their neighbours 2, so any scrolling background shimmers with a visible
//! seam that walks across the screen. Restricting the factor to an integer keeps every
//! source pixel a perfect square block; the cost is black bars, which we fill on purpose.
//!
//! The remaining choice is *who* scales: letting Windows/the driver stretch the window
//! (or a swapchain `scaling: Stretch`) goes through the compositor's bilinear filter and
//! breaks the pixel grid, and winit 0.30 hands us *physical* pixels whose relation to the
//! logical 1024x576 canvas depends on per-monitor DPI. So we never hand the blit to the OS:
//! the scale factor is computed here, on the CPU, in physical pixels.

/// Width of the logical game canvas, in pixels.
pub const LOGICAL_W: u32 = 1024;
/// Height of the logical game canvas, in pixels.
pub const LOGICAL_H: u32 = 576;

/// How the logical 1024x576 frame is fitted into the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScaleMode {
    /// Largest whole-number factor, centred, with black bars (the retail-pixel default).
    #[default]
    Integer,
    /// Fill the window with a fractional factor using nearest-neighbour sampling.
    FitNearest,
    /// Fill the window with a fractional factor using linear sampling (smoother).
    FitLinear,
}

impl ScaleMode {
    /// Parses the value accepted by `wolf-cli play --scale`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "integer" | "int" | "pixel" => Some(Self::Integer),
            "fit" | "fit-nearest" | "nearest" => Some(Self::FitNearest),
            "fit-linear" | "linear" | "smooth" => Some(Self::FitLinear),
            _ => None,
        }
    }

    /// Short label used by the window title and diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Integer => "integer",
            Self::FitNearest => "fit-nearest",
            Self::FitLinear => "fit-linear",
        }
    }

    /// Next mode in the F9 cycle.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Integer => Self::FitNearest,
            Self::FitNearest => Self::FitLinear,
            Self::FitLinear => Self::Integer,
        }
    }

    /// True for either fractional mode.
    #[must_use]
    pub const fn is_fit(self) -> bool {
        !matches!(self, Self::Integer)
    }
}

/// The integer scale factor and the centred placement it implies.
///
/// All values are in *physical* window pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scaler {
    /// Integer magnification, always `>= 1`.
    pub scale: u32,
    /// Top-left corner of the scaled image, relative to the window's top-left.
    ///
    /// Negative when the window is smaller than 1024x576 on one axis: the image then
    /// overflows and the GPU clips the overhang, which is what we want (the alternative,
    /// squashing to fit, would break the pixel grid).
    pub offset: [i32; 2],
    /// Size of the scaled image in physical pixels, i.e. `(1024, 576) * scale`.
    pub used: [u32; 2],
}

/// `(1024, 576) * scale` fitted into `win`, centred, with the largest integer factor.
///
/// `scale = max(1, min(win_w / 1024, win_h / 576))`.
#[must_use]
pub fn integer_scale(win_w: u32, win_h: u32) -> Scaler {
    let by_w = win_w / LOGICAL_W;
    let by_h = win_h / LOGICAL_H;
    let scale = by_w.min(by_h).max(1);
    let used = [
        LOGICAL_W.saturating_mul(scale),
        LOGICAL_H.saturating_mul(scale),
    ];
    let offset_x = (i64::from(win_w) - i64::from(used[0])) / 2;
    let offset_y = (i64::from(win_h) - i64::from(used[1])) / 2;
    let offset = [
        offset_x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        offset_y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    ];
    Scaler {
        scale,
        offset,
        used,
    }
}

/// A fractional fit of the logical frame into the window.
///
/// Unlike Scaler the factor may be less than one when the window is smaller than the
/// logical canvas, so the whole frame stays visible. Values are physical pixels and are
/// deliberately floats: rounding used to whole pixels here would move the edge and make
/// a linear blit sample half a texel off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitScaler {
    /// Fractional magnification, strictly positive.
    pub scale: f32,
    /// Top-left corner of the scaled image, in physical pixels (may be fractional).
    pub offset: [f32; 2],
    /// Size of the scaled image in physical pixels.
    pub used: [f32; 2],
}

/// Fits 1024x576 into win with a fractional factor, centred.
///
/// scale = min(win_w / 1024, win_h / 576). Unlike integer_scale this does not clamp
/// to 1, so a small window shows the whole frame instead of clipping it.
#[must_use]
pub fn fit_scale(win_w: u32, win_h: u32) -> FitScaler {
    let w = win_w.max(1) as f32;
    let h = win_h.max(1) as f32;
    let scale = (w / LOGICAL_W as f32).min(h / LOGICAL_H as f32);
    let used = [LOGICAL_W as f32 * scale, LOGICAL_H as f32 * scale];
    FitScaler {
        scale,
        offset: [(w - used[0]) * 0.5, (h - used[1]) * 0.5],
        used,
    }
}

impl FitScaler {
    /// The scaled image as a clip-space quad, exactly like Scaler::ndc_quad.
    #[must_use]
    pub fn ndc_quad(&self, win_w: u32, win_h: u32) -> (glam::Vec2, glam::Vec2) {
        let w = win_w.max(1) as f32;
        let h = win_h.max(1) as f32;
        let cx = self.offset[0] + self.used[0] * 0.5;
        let cy = self.offset[1] + self.used[1] * 0.5;
        let centre = glam::vec2(cx / w * 2.0 - 1.0, 1.0 - cy / h * 2.0);
        let half = glam::vec2(self.used[0] * 0.5 / w * 2.0, self.used[1] * 0.5 / h * 2.0);
        (centre, half)
    }

    /// Maps a physical window point onto the logical 1024x576 grid.
    #[must_use]
    pub fn game_point(&self, x: f64, y: f64) -> [i32; 2] {
        let scale = f64::from(self.scale.max(f32::EPSILON));
        [
            ((x - f64::from(self.offset[0])) / scale).floor() as i32,
            ((y - f64::from(self.offset[1])) / scale).floor() as i32,
        ]
    }
}

impl Scaler {
    /// Maps a physical window point onto the logical 1024x576 grid.
    #[must_use]
    pub fn game_point(&self, x: f64, y: f64) -> [i32; 2] {
        let scale = f64::from(self.scale.max(1));
        [
            ((x - f64::from(self.offset[0])) / scale).floor() as i32,
            ((y - f64::from(self.offset[1])) / scale).floor() as i32,
        ]
    }
}

impl Scaler {
    /// Computes the scaler for a physical window size.
    #[must_use]
    pub fn new(win_w: u32, win_h: u32) -> Self {
        integer_scale(win_w, win_h)
    }

    /// The scaled image as a clip-space quad: `(centre, half_extent)`, both in NDC.
    ///
    /// Returning NDC rather than pixels means the blit vertex shader performs no arithmetic
    /// at all — it interpolates a corner over this quad — so the mapping is defined in one
    /// place (here) and covered by the unit tests below.
    ///
    /// NDC has +Y up while window pixels have +Y down, so the Y offset is negated.
    #[must_use]
    pub fn ndc_quad(&self, win_w: u32, win_h: u32) -> (glam::Vec2, glam::Vec2) {
        let w = win_w.max(1) as f32;
        let h = win_h.max(1) as f32;
        let cx = self.offset[0] as f32 + self.used[0] as f32 * 0.5;
        let cy = self.offset[1] as f32 + self.used[1] as f32 * 0.5;
        let centre = glam::vec2(cx / w * 2.0 - 1.0, 1.0 - cy / h * 2.0);
        let half = glam::vec2(
            self.used[0] as f32 * 0.5 / w * 2.0,
            self.used[1] as f32 * 0.5 / h * 2.0,
        );
        (centre, half)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One table row: window size, then the scaler values we expect from it.
    type Case = (u32, u32, u32, [i32; 2], [u32; 2]);

    /// `(window w, window h, expected scale, expected offset, expected used size)`.
    const CASES: &[Case] = &[
        // Exact 1:1 -> no bars at all.
        (1024, 576, 1, [0, 0], [1024, 576]),
        // 1080p is 1.875x, which is not an integer: we refuse to stretch and centre 1x
        // inside the window instead, leaving symmetric bars.
        (1920, 1080, 1, [448, 252], [1024, 576]),
        // Exact 2.5x -> 2x with bars.
        (2560, 1440, 2, [256, 144], [2048, 1152]),
        // Narrower and shorter-than-2x windows: min() still yields 1, and the width
        // offset goes negative so the overhang is clipped evenly on both sides.
        (1000, 700, 1, [-12, 62], [1024, 576]),
        // Exact 3.75x -> 3x.
        (3840, 2160, 3, [384, 216], [3072, 1728]),
    ];

    #[test]
    fn scale_and_centring_match_the_contract() {
        for &(w, h, scale, offset, used) in CASES {
            let s = integer_scale(w, h);
            assert_eq!(s.scale, scale, "scale for {w}x{h}");
            assert_eq!(s.offset, offset, "offset for {w}x{h}");
            assert_eq!(s.used, used, "used for {w}x{h}");
        }
    }

    #[test]
    fn scale_is_never_zero_and_the_image_always_fits_or_overflows_evenly() {
        for w in [1, 512, 1024, 1025, 2047, 2560, 3000] {
            for h in [1, 300, 576, 577, 1151, 1440, 2000] {
                let s = integer_scale(w, h);
                assert!(s.scale >= 1, "{w}x{h}");
                // Offsets differ from an exact centring by at most one pixel (integer div).
                let dx = w as i32 - s.used[0] as i32 - 2 * s.offset[0];
                let dy = h as i32 - s.used[1] as i32 - 2 * s.offset[1];
                assert!((-1..=1).contains(&dx), "x remainder {dx} at {w}x{h}");
                assert!((-1..=1).contains(&dy), "y remainder {dy} at {w}x{h}");
            }
        }
    }

    #[test]
    fn ndc_quad_is_the_unit_square_at_one_to_one() {
        let s = integer_scale(1024, 576);
        let (centre, half) = s.ndc_quad(1024, 576);
        assert_eq!(centre, glam::Vec2::ZERO);
        assert_eq!(half, glam::Vec2::ONE);
    }

    #[test]
    fn ndc_quad_stays_inside_the_viewport_when_letterboxed() {
        let s = integer_scale(1920, 1080);
        let (centre, half) = s.ndc_quad(1920, 1080);
        // 1024 / 1920 in NDC half-width, 576 / 1080 in NDC half-height.
        assert!((half.x - 1024.0 / 1920.0).abs() < 1e-6, "{half:?}");
        assert!((half.y - 576.0 / 1080.0).abs() < 1e-6, "{half:?}");
        // Horizontally centred (448 px left bar == right bar), so x centre is 0.
        assert!(centre.x.abs() < 1e-6, "{centre:?}");
        assert!(centre.y.abs() < 1e-6, "{centre:?}");
    }

    #[test]
    fn fit_scale_uses_the_whole_16_by_9_window() {
        for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160)] {
            let fit = fit_scale(w, h);
            assert!((fit.used[0] - w as f32).abs() < 1e-3, "{w}x{h}: {fit:?}");
            assert!((fit.used[1] - h as f32).abs() < 1e-3, "{w}x{h}: {fit:?}");
            assert!(fit.offset[0].abs() < 1e-3 && fit.offset[1].abs() < 1e-3);
        }
        assert!((fit_scale(1920, 1080).scale - 1.875).abs() < 1e-6);
        assert!((fit_scale(2560, 1440).scale - 2.5).abs() < 1e-6);
        assert!((fit_scale(3840, 2160).scale - 3.75).abs() < 1e-6);
    }

    #[test]
    fn fit_scale_shrinks_a_small_window_instead_of_clipping_it() {
        let fit = fit_scale(1000, 700);
        assert!((fit.scale - 1000.0 / 1024.0).abs() < 1e-6, "{fit:?}");
        assert!((fit.used[0] - 1000.0).abs() < 1e-3);
        assert!((fit.used[1] - 562.5).abs() < 1e-3);
        assert!((fit.offset[0]).abs() < 1e-3);
        assert!((fit.offset[1] - 68.75).abs() < 1e-3);
    }

    #[test]
    fn fit_ndc_quad_covers_the_screen_and_keeps_the_aspect_ratio() {
        let fit = fit_scale(1920, 1080);
        let (centre, half) = fit.ndc_quad(1920, 1080);
        assert!(centre.length() < 1e-6, "{centre:?}");
        assert!((half.x - 1.0).abs() < 1e-6 && (half.y - 1.0).abs() < 1e-6);
        let fit = fit_scale(1000, 700);
        let (centre, half) = fit.ndc_quad(1000, 700);
        assert!(centre.x.abs() < 1e-6);
        assert!((half.x - 1.0).abs() < 1e-6);
        assert!((half.y - 562.5 / 700.0).abs() < 1e-6, "{half:?}");
    }

    #[test]
    fn the_window_to_game_mapping_is_the_inverse_of_the_blit() {
        let int = integer_scale(1920, 1080);
        assert_eq!(int.game_point(448.0, 252.0), [0, 0]);
        assert_eq!(int.game_point(448.0 + 1024.0, 252.0 + 576.0), [1024, 576]);
        let fit = fit_scale(1920, 1080);
        assert_eq!(fit.game_point(0.0, 0.0), [0, 0]);
        assert_eq!(fit.game_point(960.0, 540.0), [512, 288]);
        let small = fit_scale(1000, 700);
        assert_eq!(small.game_point(0.0, 68.75), [0, 0]);
        assert_eq!(small.game_point(500.0, 68.75 + 281.25), [512, 288]);
    }

    #[test]
    fn scale_mode_parses_and_cycles() {
        assert_eq!(ScaleMode::parse("integer"), Some(ScaleMode::Integer));
        assert_eq!(ScaleMode::parse("fit-nearest"), Some(ScaleMode::FitNearest));
        assert_eq!(ScaleMode::parse("linear"), Some(ScaleMode::FitLinear));
        assert_eq!(ScaleMode::parse("wat"), None);
        assert_eq!(ScaleMode::Integer.next(), ScaleMode::FitNearest);
        assert_eq!(ScaleMode::FitNearest.next(), ScaleMode::FitLinear);
        assert_eq!(ScaleMode::FitLinear.next(), ScaleMode::Integer);
        assert!(!ScaleMode::Integer.is_fit() && ScaleMode::FitLinear.is_fit());
    }

    #[test]
    fn integer_scale_handles_large_u32_dimensions_without_overflow() {
        let wide = integer_scale(u32::MAX, LOGICAL_H);
        assert_eq!(wide.scale, 1);
        assert_eq!(wide.used, [LOGICAL_W, LOGICAL_H]);
        assert_eq!(wide.offset[0], ((i64::from(u32::MAX) - 1024) / 2) as i32);
        assert_eq!(wide.offset[1], 0);

        let max = integer_scale(u32::MAX, u32::MAX);
        assert_eq!(max.scale, u32::MAX / LOGICAL_W);
        assert_eq!(max.used, [max.scale * LOGICAL_W, max.scale * LOGICAL_H]);
        assert!(max.offset[0] >= 0 && max.offset[1] >= 0);

        let tiny_h = integer_scale(u32::MAX, 1);
        assert_eq!(tiny_h.scale, 1);
        assert!(tiny_h.offset[0] > 0);
        assert_eq!(tiny_h.offset[1], -287);
    }
}
