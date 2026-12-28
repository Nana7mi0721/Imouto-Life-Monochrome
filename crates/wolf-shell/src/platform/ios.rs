//! iOS platform specialization.

use std::path::PathBuf;

use crate::font_loader;
use crate::frame_pacing::RefreshPlatform;
use crate::platform::{mobile, PlatformServices};

/// Read-only iOS system font directory prefix eligible for read-only `mmap`.
pub const READONLY_FONT_PREFIXES: &[&str] = &["/System/Library/Fonts/"];

/// iOS implementation of [`PlatformServices`].
pub struct IosPlatform;

impl PlatformServices for IosPlatform {
    const NAME: &'static str = "ios";
    const PATH_LAYOUT: super::paths::PathLayout = super::paths::PathLayout::Ios;
    const IS_MOBILE: bool = mobile::IS_MOBILE;
    const REFRESH_PLATFORM: RefreshPlatform = RefreshPlatform::Ios;

    fn supports_window_icon() -> bool {
        mobile::SUPPORTS_WINDOW_ICON
    }

    fn persists_window_rect() -> bool {
        mobile::PERSISTS_WINDOW_RECT
    }

    fn supports_title_quit() -> bool {
        false
    }

    fn uses_native_desktop_dialog() -> bool {
        mobile::USES_NATIVE_DESKTOP_DIALOG
    }

    fn config_dir() -> Option<PathBuf> {
        // The host supplies a sandbox configuration directory outside Documents.
        None
    }

    fn legacy_godot_config() -> Option<PathBuf> {
        None
    }

    fn cjk_font_candidates() -> &'static [&'static str] {
        font_loader::IOS_CJK_CANDIDATES
    }

    fn readonly_font_prefixes() -> &'static [&'static str] {
        READONLY_FONT_PREFIXES
    }

    fn discover_system_font() -> Option<PathBuf> {
        font_loader::discover_ios_cjk_fallback()
    }

    fn process_rss_bytes() -> Option<u64> {
        #[cfg(target_os = "ios")]
        {
            crate::perf_stats::apple_rss::phys_footprint_bytes()
        }
        #[cfg(not(target_os = "ios"))]
        {
            None
        }
    }

    fn on_target_fps_changed(fps: u32) {
        #[cfg(target_os = "ios")]
        {
            crate::ios_display::apply_ios_target_fps(fps);
        }
        #[cfg(not(target_os = "ios"))]
        {
            let _ = fps;
        }
    }

    fn should_block_gpu_work(
        lifecycle_paused: bool,
        bridge_suspended: bool,
        bridge_activity_paused: bool,
    ) -> bool {
        lifecycle_paused || bridge_suspended || bridge_activity_paused
    }
}
