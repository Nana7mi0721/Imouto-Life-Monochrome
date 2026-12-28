//! Android platform specialization.

use std::path::PathBuf;

use crate::font_loader;
use crate::frame_pacing::RefreshPlatform;
use crate::platform::{linux, mobile, PlatformServices};

/// Read-only Android system font directory prefixes eligible for read-only `mmap`.
pub const READONLY_FONT_PREFIXES: &[&str] =
    &["/system/fonts/", "/system/product/fonts/", "/vendor/fonts/"];

/// Android implementation of [`PlatformServices`].
pub struct AndroidPlatform;

impl PlatformServices for AndroidPlatform {
    const NAME: &'static str = "android";
    const PATH_LAYOUT: super::paths::PathLayout = super::paths::PathLayout::Android;
    const IS_MOBILE: bool = mobile::IS_MOBILE;
    const REFRESH_PLATFORM: RefreshPlatform = RefreshPlatform::Android;

    fn supports_window_icon() -> bool {
        mobile::SUPPORTS_WINDOW_ICON
    }

    fn persists_window_rect() -> bool {
        mobile::PERSISTS_WINDOW_RECT
    }

    fn uses_native_desktop_dialog() -> bool {
        mobile::USES_NATIVE_DESKTOP_DIALOG
    }

    fn config_dir() -> Option<PathBuf> {
        let xdg = std::env::var_os("XDG_CONFIG_HOME");
        let home = std::env::var_os("HOME");
        linux::config_dir_from_env(xdg.as_deref(), home.as_deref())
    }

    fn legacy_godot_config() -> Option<PathBuf> {
        None
    }

    fn cjk_font_candidates() -> &'static [&'static str] {
        font_loader::ANDROID_CJK_CANDIDATES
    }

    fn readonly_font_prefixes() -> &'static [&'static str] {
        READONLY_FONT_PREFIXES
    }

    fn discover_system_font() -> Option<PathBuf> {
        font_loader::discover_android_cjk_fallback()
    }

    fn process_rss_bytes() -> Option<u64> {
        #[cfg(target_os = "android")]
        {
            let contents = std::fs::read_to_string("/proc/self/status").ok()?;
            crate::perf_stats::parse_proc_status_vm_rss_bytes(&contents)
        }
        #[cfg(not(target_os = "android"))]
        {
            None
        }
    }

    fn on_target_fps_changed(fps: u32) {
        #[cfg(target_os = "android")]
        {
            crate::android_entry::record_android_target_fps_request(fps);
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = fps;
        }
    }
}
