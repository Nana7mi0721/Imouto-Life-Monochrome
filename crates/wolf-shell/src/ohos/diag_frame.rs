//! Pure SDF diagnostic frame builder for OHOS Phase 2 verification.
//!
//! Draws directly in swapchain pixel coordinates (no game assets, atlas, or font required):
//! - animated checkerboard gradient backdrop (proves active frame loop),
//! - safe-area inset boundary box (verifies `avoidAreaChange` pixel coordinates),
//! - moving heartbeat bar (proves smooth pacing without freeze),
//! - touch crosshair + outer ring at the latest touch point (verifies coordinate & DPI alignment).

use wolf_render::{SdfBatch, SdfPrimitive};

#[derive(Clone, Copy, Debug, Default)]
pub struct SafeAreaPixels {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub dpi: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct TouchMarker {
    pub x: f32,
    pub y: f32,
    pub down: bool,
}

pub fn build_diagnostic_sdf(
    width: u32,
    height: u32,
    frame: u64,
    safe_area: SafeAreaPixels,
    touch: Option<TouchMarker>,
) -> Vec<SdfBatch> {
    let w = width.max(1) as f32;
    let h = height.max(1) as f32;
    let t = (frame as f32) * 0.04;
    let mut prims = Vec::with_capacity(96);

    // 1. Base backdrop.
    prims.push(SdfPrimitive::rounded_rect(
        [0.0, 0.0, w, h],
        0.0,
        [0.08, 0.10, 0.14, 1.0],
        0.0,
        [0.0; 4],
    ));

    // 2. Animated 8x5 checkerboard tiles.
    let cols = 8u32;
    let rows = 5u32;
    let tw = w / cols as f32;
    let th = h / rows as f32;
    for r in 0..rows {
        for c in 0..cols {
            if (r + c) % 2 == 0 {
                let wave = 0.5 + 0.5 * (t + c as f32 * 0.45 + r as f32 * 0.65).sin();
                let color = [
                    0.10 + 0.07 * wave,
                    0.15 + 0.10 * wave,
                    0.22 + 0.14 * (1.0 - wave),
                    1.0,
                ];
                prims.push(SdfPrimitive::rounded_rect(
                    [c as f32 * tw + 2.0, r as f32 * th + 2.0, tw - 4.0, th - 4.0],
                    8.0,
                    color,
                    0.0,
                    [0.0; 4],
                ));
            }
        }
    }

    // 3. Safe-area inset border frame (cyan outline).
    let sl = safe_area.left.clamp(0.0, w * 0.4);
    let st = safe_area.top.clamp(0.0, h * 0.4);
    let sr = safe_area.right.clamp(0.0, w * 0.4);
    let sb = safe_area.bottom.clamp(0.0, h * 0.4);
    let sw = (w - sl - sr).max(20.0);
    let sh = (h - st - sb).max(20.0);
    prims.push(SdfPrimitive::rounded_rect(
        [sl + 4.0, st + 4.0, sw - 8.0, sh - 8.0],
        18.0,
        [0.0, 0.0, 0.0, 0.0],
        4.0,
        [0.25, 0.85, 0.95, 0.90],
    ));

    // 4. Animated heartbeat bar inside the bottom of the safe area.
    let bar_w = (sw * 0.55).max(160.0);
    let bar_h = 18.0;
    let bar_x = sl + (sw - bar_w) * 0.5;
    let bar_y = st + sh - 54.0;
    prims.push(SdfPrimitive::rounded_rect(
        [bar_x, bar_y, bar_w, bar_h],
        9.0,
        [0.04, 0.06, 0.09, 0.72],
        2.0,
        [0.45, 0.75, 0.95, 0.80],
    ));
    let phase = (t * 0.8).rem_euclid(2.0);
    let frac = if phase <= 1.0 { phase } else { 2.0 - phase };
    let knob_w = (bar_w * 0.22).max(28.0);
    let knob_x = bar_x + frac * (bar_w - knob_w);
    prims.push(SdfPrimitive::rounded_rect(
        [knob_x + 2.0, bar_y + 2.0, knob_w - 4.0, bar_h - 4.0],
        7.0,
        [0.25, 0.92, 0.60, 0.95],
        0.0,
        [0.0; 4],
    ));

    // 5. Center reference crosshair.
    let cx = w * 0.5;
    let cy = h * 0.5;
    prims.push(SdfPrimitive::ring(
        [cx, cy],
        34.0,
        2.0,
        [1.0, 1.0, 1.0, 0.35],
    ));
    prims.push(SdfPrimitive::rounded_rect(
        [cx - 48.0, cy - 1.5, 96.0, 3.0],
        1.5,
        [1.0, 1.0, 1.0, 0.30],
        0.0,
        [0.0; 4],
    ));
    prims.push(SdfPrimitive::rounded_rect(
        [cx - 1.5, cy - 48.0, 3.0, 96.0],
        1.5,
        [1.0, 1.0, 1.0, 0.30],
        0.0,
        [0.0; 4],
    ));

    // 6. Active/last touch marker (exact pixel alignment check).
    if let Some(marker) = touch {
        let tx = marker.x.clamp(0.0, w);
        let ty = marker.y.clamp(0.0, h);
        let accent = if marker.down {
            [1.0, 0.42, 0.25, 0.98]
        } else {
            [0.98, 0.82, 0.25, 0.85]
        };
        let outer_r = if marker.down { 58.0 } else { 42.0 };
        prims.push(SdfPrimitive::ring([tx, ty], outer_r, 5.0, accent));
        prims.push(SdfPrimitive::circle([tx, ty], 10.0, [1.0, 1.0, 1.0, 0.95]));
        prims.push(SdfPrimitive::rounded_rect(
            [tx - 78.0, ty - 2.0, 156.0, 4.0],
            2.0,
            accent,
            0.0,
            [0.0; 4],
        ));
        prims.push(SdfPrimitive::rounded_rect(
            [tx - 2.0, ty - 78.0, 4.0, 156.0],
            2.0,
            accent,
            0.0,
            [0.0; 4],
        ));
    }

    vec![SdfBatch::new(prims)]
}
