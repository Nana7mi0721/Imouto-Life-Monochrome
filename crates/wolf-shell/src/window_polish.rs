//! Embedded DPI-aware window icons and multi-monitor geometry clamping.
//!
//! Keeps desktop window icon loading self-contained inside the `wolf-shell` binary
//! (no runtime dependency on loose external icon files) and guards restored
//! [`WindowRect`] coordinates against disconnected or rearranged monitors.

use winit::window::Icon;
use wolf_render::{LOGICAL_H, LOGICAL_W};

use crate::config::WindowRect;

/// Embedded 16×16 PNG titlebar icon (100% DPI).
const ICON_TITLEBAR_16_PNG: &[u8] = include_bytes!("../assets/icons/icon_titlebar_16.png");

/// Embedded 20×20 PNG titlebar icon (125% DPI).
const ICON_TITLEBAR_20_PNG: &[u8] = include_bytes!("../assets/icons/icon_titlebar_20.png");

/// Embedded 24×24 PNG titlebar icon (150% DPI).
const ICON_TITLEBAR_24_PNG: &[u8] = include_bytes!("../assets/icons/icon_titlebar_24.png");

/// Embedded 32×32 PNG titlebar icon (200% DPI).
const ICON_TITLEBAR_32_PNG: &[u8] = include_bytes!("../assets/icons/icon_titlebar_32.png");

/// Embedded 40×40 PNG titlebar icon (250% DPI).
const ICON_TITLEBAR_40_PNG: &[u8] = include_bytes!("../assets/icons/icon_titlebar_40.png");

/// Embedded 48×48 PNG titlebar icon (300% DPI).
const ICON_TITLEBAR_48_PNG: &[u8] = include_bytes!("../assets/icons/icon_titlebar_48.png");

/// Embedded 48×48 monochrome PNG taskbar / Alt-Tab icon matching `icon_windows.png` / `icon_windows.ico`.
const ICON_TASKBAR_48_PNG: &[u8] = include_bytes!("../assets/icons/icon_taskbar_48.png");

/// Minimum restored window width accepted by [`clamp_window_rect_to_monitors`].
pub const MIN_RESTORE_WIDTH: u32 = 320;

/// Minimum restored window height accepted by [`clamp_window_rect_to_monitors`].
pub const MIN_RESTORE_HEIGHT: u32 = 180;

/// Height of the top titlebar grab strip checked for monitor visibility.
const TITLEBAR_STRIP_HEIGHT: i64 = 40;

/// Minimum horizontal pixels of the titlebar strip that must remain visible on a monitor.
const MIN_VISIBLE_TITLEBAR_WIDTH: i64 = 80;

/// Minimum vertical pixels of the titlebar strip that must remain visible on a monitor.
const MIN_VISIBLE_TITLEBAR_HEIGHT: i64 = 16;

/// Physical pixel rectangle describing a single connected display monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorBounds {
    /// Monitor top-left X coordinate in virtual desktop pixels (may be negative).
    pub x: i32,
    /// Monitor top-left Y coordinate in virtual desktop pixels (may be negative).
    pub y: i32,
    /// Monitor width in physical pixels.
    pub width: u32,
    /// Monitor height in physical pixels.
    pub height: u32,
}

pub(crate) fn usable_bounds(monitor: &winit::monitor::MonitorHandle) -> MonitorBounds {
    #[cfg(target_os = "windows")]
    if let Some(work) = crate::platform::windows::monitor_work_area(monitor) {
        return work;
    }
    let pos = monitor.position();
    let size = monitor.size();
    MonitorBounds {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayStep {
    Fullscreen,
    Windowed(WindowRect),
}

pub(crate) fn next_display_step(
    fullscreen: bool,
    inner: winit::dpi::PhysicalSize<u32>,
    work: MonitorBounds,
) -> DisplayStep {
    // Arbitrarily resized windows advance to the next whole game-sized step.
    let scale = if fullscreen {
        1
    } else {
        (inner.width / LOGICAL_W)
            .min(inner.height / LOGICAL_H)
            .max(1)
            + 1
    };
    // Preserve room for the window frame and caption in physical pixels.
    if !fullscreen
        && (scale > work.width.saturating_sub(32) / LOGICAL_W
            || scale > work.height.saturating_sub(80) / LOGICAL_H)
    {
        return DisplayStep::Fullscreen;
    }
    let width = scale * LOGICAL_W;
    let height = scale * LOGICAL_H;
    DisplayStep::Windowed(WindowRect {
        x: work
            .x
            .saturating_add_unsigned(work.width.saturating_sub(width) / 2),
        y: work
            .y
            .saturating_add_unsigned(work.height.saturating_sub(height) / 2),
        width,
        height,
    })
}

/// Selects the crispest embedded titlebar PNG bytes for a given display scale factor.
///
/// Maps standard Windows DPI steps (`1.0`, `1.25`, `1.5`, `2.0`, `2.5`, `3.0`) to
/// `16`, `20`, `24`, `32`, `40`, and `48` pixel assets respectively.
#[must_use]
pub fn titlebar_icon_png_bytes(scale_factor: f64) -> &'static [u8] {
    if scale_factor >= 2.75 {
        ICON_TITLEBAR_48_PNG
    } else if scale_factor >= 2.25 {
        ICON_TITLEBAR_40_PNG
    } else if scale_factor >= 1.75 {
        ICON_TITLEBAR_32_PNG
    } else if scale_factor >= 1.375 {
        ICON_TITLEBAR_24_PNG
    } else if scale_factor >= 1.125 {
        ICON_TITLEBAR_20_PNG
    } else {
        ICON_TITLEBAR_16_PNG
    }
}

/// Returns the embedded 48×48 monochrome PNG bytes intended for taskbar and Alt-Tab icons.
///
/// Uses the monochrome imouto 48×48 artwork matching `icon_windows.png` / `icon_windows.ico`,
/// distinct from the colored titlebar head crop used for `ICON_SMALL`.
#[must_use]
pub const fn taskbar_icon_png_bytes() -> &'static [u8] {
    ICON_TASKBAR_48_PNG
}

/// Decodes embedded PNG bytes into a [`winit::window::Icon`].
fn decode_embedded_png_icon(png_bytes: &[u8]) -> Option<Icon> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png).ok()?;
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    Icon::from_rgba(rgba.into_raw(), width, height).ok()
}

/// Loads the embedded DPI-matched titlebar icon (`16`/`20`/`24`/`32`/`40`/`48` px).
#[must_use]
pub fn load_embedded_titlebar_icon(scale_factor: f64) -> Option<Icon> {
    decode_embedded_png_icon(titlebar_icon_png_bytes(scale_factor))
}

/// Loads the embedded 48×48 taskbar / Alt-Tab icon.
#[must_use]
pub fn load_embedded_taskbar_icon() -> Option<Icon> {
    decode_embedded_png_icon(taskbar_icon_png_bytes())
}

/// Returns the embedded PNG bytes suited for single-icon window platforms
/// (`32×32` at `1.0x`–`1.5x`, `40×40` at `2.25x`, `48×48` at `2.75x+`).
#[must_use]
pub fn window_icon_png_bytes(scale_factor: f64) -> &'static [u8] {
    if scale_factor >= 2.75 {
        ICON_TITLEBAR_48_PNG
    } else if scale_factor >= 2.25 {
        ICON_TITLEBAR_40_PNG
    } else {
        ICON_TITLEBAR_32_PNG
    }
}

/// Loads an embedded window icon suited for `WindowAttributes::with_window_icon`.
///
/// Uses at least the 32×32 asset at `1.0x`–`1.5x` scales so both titlebar and
/// Alt-Tab/taskbar surfaces stay sharp when a single icon handle is supplied
/// (Linux/X11/macOS), stepping up to 40×40 and 48×48 at higher DPI scales.
#[must_use]
pub fn load_embedded_window_icon(scale_factor: f64) -> Option<Icon> {
    decode_embedded_png_icon(window_icon_png_bytes(scale_factor))
}

/// Loads the appropriate primary window icon for the current target platform.
///
/// On Windows, pairs with [`load_embedded_taskbar_icon`] (`with_taskbar_icon`) and
/// returns the DPI-matched titlebar icon (`16..=48` px). On non-Windows single-icon
/// platforms, returns [`load_embedded_window_icon`] (`>= 32` px) so 100% DPI never
/// degrades Alt-Tab or dock icons to `16×16`.
#[must_use]
pub fn load_embedded_platform_window_icon(scale_factor: f64) -> Option<Icon> {
    #[cfg(target_os = "windows")]
    {
        load_embedded_titlebar_icon(scale_factor)
    }
    #[cfg(not(target_os = "windows"))]
    {
        load_embedded_window_icon(scale_factor)
    }
}

/// Clamps a persisted [`WindowRect`] against currently connected [`MonitorBounds`].
///
/// Returns `None` if `saved` is smaller than `320×180` (degenerate/minimized sentinel).
/// Returns `Some(saved)` unmodified if `monitors` contains no valid non-empty bounds.
///
/// When the resized window's top titlebar strip (top 40 px) overlaps a connected monitor
/// by at least 80 px horizontally and 16 px vertically, its position is preserved and
/// only oversized dimensions are clamped to that monitor. Otherwise, the window is
/// moved onto the nearest monitor and clamped to fit completely inside it.
#[must_use]
pub fn clamp_window_rect_to_monitors(
    saved: WindowRect,
    monitors: &[MonitorBounds],
) -> Option<WindowRect> {
    if saved.width < MIN_RESTORE_WIDTH || saved.height < MIN_RESTORE_HEIGHT {
        return None;
    }

    let valid_monitors: Vec<MonitorBounds> = monitors
        .iter()
        .copied()
        .filter(|m| m.width > 0 && m.height > 0)
        .collect();
    if valid_monitors.is_empty() {
        return Some(saved);
    }

    let strip_x0 = i64::from(saved.x);
    let strip_y0 = i64::from(saved.y);

    // Pick the monitor with the widest visible titlebar overlap, if any qualifies.
    let mut best_visible: Option<(i64, MonitorBounds)> = None;
    for monitor in &valid_monitors {
        let mx0 = i64::from(monitor.x);
        let mx1 = mx0 + i64::from(monitor.width);
        let my0 = i64::from(monitor.y);
        let my1 = my0 + i64::from(monitor.height);

        // Shrinking a window anchored on a disconnected left display can hide its entire titlebar.
        let strip_x1 = strip_x0 + i64::from(saved.width.min(monitor.width));
        let strip_y1 =
            strip_y0 + i64::from(saved.height.min(monitor.height)).min(TITLEBAR_STRIP_HEIGHT);
        let overlap_x = (strip_x1.min(mx1) - strip_x0.max(mx0)).max(0);
        let overlap_y = (strip_y1.min(my1) - strip_y0.max(my0)).max(0);
        if overlap_x >= MIN_VISIBLE_TITLEBAR_WIDTH && overlap_y >= MIN_VISIBLE_TITLEBAR_HEIGHT {
            let replace = match best_visible {
                None => true,
                Some((best_ox, _)) => overlap_x > best_ox,
            };
            if replace {
                best_visible = Some((overlap_x, *monitor));
            }
        }
    }

    if let Some((_, monitor)) = best_visible {
        let clamped_w = saved.width.min(monitor.width);
        let clamped_h = saved.height.min(monitor.height);
        return Some(WindowRect {
            x: saved.x,
            y: saved.y,
            width: clamped_w,
            height: clamped_h,
        });
    }

    // No monitor shows a grabbable titlebar strip: relocate onto the nearest monitor.
    let saved_cx = i128::from(saved.x) * 2 + i128::from(saved.width);
    let saved_cy = i128::from(saved.y) * 2 + i128::from(saved.height);

    let nearest = valid_monitors
        .iter()
        .copied()
        .min_by_key(|monitor| {
            let mon_cx = i128::from(monitor.x) * 2 + i128::from(monitor.width);
            let mon_cy = i128::from(monitor.y) * 2 + i128::from(monitor.height);
            let dx = saved_cx - mon_cx;
            let dy = saved_cy - mon_cy;
            dx * dx + dy * dy
        })
        .unwrap_or(valid_monitors[0]);

    let width = saved.width.min(nearest.width);
    let height = saved.height.min(nearest.height);

    let min_x = i64::from(nearest.x);
    let max_x = min_x + i64::from(nearest.width - width);
    let min_y = i64::from(nearest.y);
    let max_y = min_y + i64::from(nearest.height - height);

    let x = i64::from(saved.x).clamp(min_x, max_x) as i32;
    let y = i64::from(saved.y).clamp(min_y, max_y) as i32;

    Some(WindowRect {
        x,
        y,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalSize;

    #[test]
    fn display_cycle_uses_every_fitting_window_then_fullscreen_then_native() {
        for (width, height, last) in [(1920, 1080, 1), (2560, 1440, 2), (3840, 2160, 3)] {
            let work = MonitorBounds {
                x: 0,
                y: 0,
                width,
                height,
            };
            let mut size = crate::app::window_size_for(Some(PhysicalSize::new(width, height)));
            assert_eq!(size, PhysicalSize::new(1024, 576));
            for scale in 2..=last {
                let DisplayStep::Windowed(rect) = next_display_step(false, size, work) else {
                    panic!("{width}: missed window scale {scale}");
                };
                size = PhysicalSize::new(rect.width, rect.height);
                assert_eq!(size, PhysicalSize::new(scale * 1024, scale * 576));
            }
            assert_eq!(
                next_display_step(false, size, work),
                DisplayStep::Fullscreen
            );
            let fullscreen = PhysicalSize::new(width, height);
            assert_eq!(
                next_display_step(true, fullscreen, work),
                DisplayStep::Windowed(WindowRect {
                    x: ((width - 1024) / 2) as i32,
                    y: ((height - 576) / 2) as i32,
                    width: 1024,
                    height: 576,
                })
            );
        }
    }

    #[test]
    fn display_cycle_reserves_frame_space_and_centers_on_the_current_work_area() {
        let work = MonitorBounds {
            x: -2200,
            y: -200,
            width: 2080,
            height: 1232,
        };
        let size = PhysicalSize::new(1536, 864);
        assert_eq!(
            next_display_step(false, size, work),
            DisplayStep::Windowed(WindowRect {
                x: -2184,
                y: -160,
                width: 2048,
                height: 1152,
            })
        );
        for smaller in [
            MonitorBounds {
                width: 2079,
                ..work
            },
            MonitorBounds {
                height: 1231,
                ..work
            },
        ] {
            assert_eq!(
                next_display_step(false, size, smaller),
                DisplayStep::Fullscreen
            );
        }
    }

    fn decode_dimensions(png_bytes: &[u8]) -> (u32, u32) {
        let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
            .expect("embedded PNG icon must decode");
        let rgba = img.into_rgba8();
        let (w, h) = rgba.dimensions();
        assert_eq!(rgba.as_raw().len(), (w as usize) * (h as usize) * 4);
        (w, h)
    }

    #[test]
    fn titlebar_icon_bytes_match_all_six_dpi_buckets() {
        let cases = [
            (0.5, 16),
            (1.0, 16),
            (1.124, 16),
            (1.125, 20),
            (1.25, 20),
            (1.375, 24),
            (1.5, 24),
            (1.75, 32),
            (2.0, 32),
            (2.25, 40),
            (2.5, 40),
            (2.75, 48),
            (3.0, 48),
            (4.0, 48),
            (f64::NAN, 16),
        ];
        for (scale, expected_px) in cases {
            let bytes = titlebar_icon_png_bytes(scale);
            assert_eq!(
                decode_dimensions(bytes),
                (expected_px, expected_px),
                "unexpected icon dimensions for scale {scale}"
            );
            assert!(
                load_embedded_titlebar_icon(scale).is_some(),
                "load_embedded_titlebar_icon failed for scale {scale}"
            );
        }
    }

    #[test]
    fn embedded_window_and_taskbar_icons_decode_cleanly() {
        assert_eq!(decode_dimensions(taskbar_icon_png_bytes()), (48, 48));
        assert!(load_embedded_taskbar_icon().is_some());
        for (scale, expected_px) in [
            (1.0, 32),
            (1.25, 32),
            (1.5, 32),
            (2.0, 32),
            (2.25, 40),
            (2.5, 40),
            (2.75, 48),
            (3.0, 48),
        ] {
            assert_eq!(
                decode_dimensions(window_icon_png_bytes(scale)),
                (expected_px, expected_px),
                "window icon must stay >= 32px for scale {scale}"
            );
            assert!(
                load_embedded_window_icon(scale).is_some(),
                "load_embedded_window_icon failed for scale {scale}"
            );
            assert!(
                load_embedded_platform_window_icon(scale).is_some(),
                "load_embedded_platform_window_icon failed for scale {scale}"
            );
        }
    }

    #[test]
    fn taskbar_icon_is_monochrome_and_distinct_from_colored_titlebar_icon() {
        let taskbar_bytes = taskbar_icon_png_bytes();
        assert_ne!(taskbar_bytes, ICON_TITLEBAR_48_PNG);

        let taskbar_rgba =
            image::load_from_memory_with_format(taskbar_bytes, image::ImageFormat::Png)
                .expect("taskbar PNG icon must decode")
                .into_rgba8();
        assert_eq!(taskbar_rgba.dimensions(), (48, 48));

        let mut visible_pixels = 0usize;
        for pixel in taskbar_rgba.pixels() {
            let [r, g, b, a] = pixel.0;
            if a > 0 {
                visible_pixels += 1;
                let max_rgb = r.max(g).max(b);
                let min_rgb = r.min(g).min(b);
                assert!(
                    max_rgb - min_rgb <= 8,
                    "taskbar icon pixel ({r}, {g}, {b}, {a}) exceeds monochrome tolerance"
                );
            }
        }
        assert!(
            visible_pixels > 0,
            "taskbar icon must contain visible non-transparent pixels"
        );

        let titlebar_48_bytes = titlebar_icon_png_bytes(3.0);
        assert_eq!(titlebar_48_bytes, ICON_TITLEBAR_48_PNG);

        let titlebar_rgba =
            image::load_from_memory_with_format(titlebar_48_bytes, image::ImageFormat::Png)
                .expect("titlebar 48x48 PNG icon must decode")
                .into_rgba8();
        let has_colored_pixel = titlebar_rgba.pixels().any(|pixel| {
            let [r, g, b, a] = pixel.0;
            a > 0 && r.max(g).max(b) - r.min(g).min(b) > 8
        });
        assert!(
            has_colored_pixel,
            "titlebar 48x48 icon should retain colored artwork"
        );
    }

    #[test]
    fn clamp_preserves_normal_rect_on_primary_secondary_and_negative_x_monitors() {
        let primary = MonitorBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let left_secondary = MonitorBounds {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let right_secondary = MonitorBounds {
            x: 1920,
            y: 0,
            width: 2560,
            height: 1440,
        };
        let monitors = [primary, left_secondary, right_secondary];

        let on_primary = WindowRect {
            x: 120,
            y: 80,
            width: 1024,
            height: 576,
        };
        assert_eq!(
            clamp_window_rect_to_monitors(on_primary, &monitors),
            Some(on_primary)
        );

        // Windows 10/11 DWM invisible outer resize frame frequently reports x = -7 at left edge.
        let dwm_left_edge = WindowRect {
            x: -7,
            y: 0,
            width: 1024,
            height: 576,
        };
        assert_eq!(
            clamp_window_rect_to_monitors(dwm_left_edge, &[primary]),
            Some(dwm_left_edge)
        );

        let on_left = WindowRect {
            x: -1600,
            y: 100,
            width: 1024,
            height: 576,
        };
        assert_eq!(
            clamp_window_rect_to_monitors(on_left, &monitors),
            Some(on_left)
        );

        let on_right = WindowRect {
            x: 2100,
            y: 200,
            width: 1024,
            height: 576,
        };
        assert_eq!(
            clamp_window_rect_to_monitors(on_right, &monitors),
            Some(on_right)
        );
    }

    #[test]
    fn clamp_recovers_window_from_disconnected_monitors() {
        let primary = MonitorBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };

        // Previously on a disconnected right monitor.
        let off_right = WindowRect {
            x: 2200,
            y: 120,
            width: 1024,
            height: 576,
        };
        assert_eq!(
            clamp_window_rect_to_monitors(off_right, &[primary]),
            Some(WindowRect {
                x: 1920 - 1024,
                y: 120,
                width: 1024,
                height: 576,
            })
        );

        // Previously on a disconnected left monitor (negative X).
        let off_left = WindowRect {
            x: -1500,
            y: -400,
            width: 1024,
            height: 576,
        };
        assert_eq!(
            clamp_window_rect_to_monitors(off_left, &[primary]),
            Some(WindowRect {
                x: 0,
                y: 0,
                width: 1024,
                height: 576,
            })
        );

        // Picks the nearest remaining monitor when multiple displays remain.
        let right = MonitorBounds {
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let far_right = WindowRect {
            x: 4200,
            y: 150,
            width: 1024,
            height: 576,
        };
        assert_eq!(
            clamp_window_rect_to_monitors(far_right, &[primary, right]),
            Some(WindowRect {
                x: 1920 + 1920 - 1024,
                y: 150,
                width: 1024,
                height: 576,
            })
        );
    }

    #[test]
    fn clamp_shrinks_oversized_window_to_monitor_bounds() {
        let laptop = MonitorBounds {
            x: 0,
            y: 0,
            width: 1366,
            height: 768,
        };

        // Titlebar intersects cleanly, but window is larger than the laptop screen.
        let oversized_visible = WindowRect {
            x: 100,
            y: 50,
            width: 2048,
            height: 1152,
        };
        assert_eq!(
            clamp_window_rect_to_monitors(oversized_visible, &[laptop]),
            Some(WindowRect {
                x: 100,
                y: 50,
                width: 1366,
                height: 768,
            })
        );

        // Both off-screen and oversized -> clamped to full laptop screen at origin.
        let oversized_offscreen = WindowRect {
            x: 3000,
            y: 2000,
            width: 2560,
            height: 1440,
        };
        assert_eq!(
            clamp_window_rect_to_monitors(oversized_offscreen, &[laptop]),
            Some(WindowRect {
                x: 0,
                y: 0,
                width: 1366,
                height: 768,
            })
        );
    }

    #[test]
    fn clamp_rejects_degenerate_rects_and_handles_empty_monitors() {
        let primary = MonitorBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };

        for bad in [
            WindowRect {
                x: 0,
                y: 0,
                width: 0,
                height: 576,
            },
            WindowRect {
                x: 0,
                y: 0,
                width: 319,
                height: 576,
            },
            WindowRect {
                x: 0,
                y: 0,
                width: 1024,
                height: 179,
            },
            WindowRect {
                x: -32000,
                y: -32000,
                width: 160,
                height: 28,
            },
        ] {
            assert_eq!(clamp_window_rect_to_monitors(bad, &[primary]), None);
            assert_eq!(clamp_window_rect_to_monitors(bad, &[]), None);
        }

        let valid = WindowRect {
            x: 50,
            y: 60,
            width: 1024,
            height: 576,
        };
        assert_eq!(clamp_window_rect_to_monitors(valid, &[]), Some(valid));
    }
}
