//! Windows desktop platform specialization.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::config::legacy_godot_config_in_appdata;
use crate::font_loader;
use crate::frame_pacing::RefreshPlatform;
use crate::platform::{desktop, PlatformServices, APP_CONFIG_DIR_NAME};

/// Read-only Windows system font prefix (lowercase normalized with forward slashes).
pub const READONLY_FONT_PREFIXES: &[&str] = &["c:/windows/fonts/"];

#[cfg(target_os = "windows")]
pub(crate) fn monitor_work_area(
    monitor: &winit::monitor::MonitorHandle,
) -> Option<crate::window_polish::MonitorBounds> {
    use winit::platform::windows::MonitorHandleExtWindows;

    #[repr(C)]
    #[derive(Default)]
    struct MonitorInfo {
        size: u32,
        monitor: [i32; 4],
        work: [i32; 4],
        flags: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
    }

    let mut info = MonitorInfo {
        size: std::mem::size_of::<MonitorInfo>() as u32,
        ..MonitorInfo::default()
    };
    // SAFETY: winit owns the HMONITOR. MONITORINFO uses two RECTs of four
    // 32-bit LONGs; Windows writes only during this call, bounded by cbSize.
    #[allow(unsafe_code)]
    let ok = unsafe { GetMonitorInfoW(monitor.hmonitor(), &mut info) };
    let [x, y, right, bottom] = info.work;
    (ok != 0 && right > x && bottom > y).then(|| crate::window_polish::MonitorBounds {
        x,
        y,
        width: right.abs_diff(x),
        height: bottom.abs_diff(y),
    })
}

/// Resolves the Windows config directory from an optional `APPDATA` value.
#[must_use]
pub fn config_dir_from_appdata(appdata: Option<&OsStr>) -> Option<PathBuf> {
    let base = appdata.filter(|v| !v.is_empty())?;
    Some(PathBuf::from(base).join(APP_CONFIG_DIR_NAME))
}

/// Resolves the legacy Godot `frontend.cfg` path from an optional `APPDATA` value.
#[must_use]
pub fn legacy_godot_config_from_appdata(appdata: Option<&OsStr>) -> Option<PathBuf> {
    let base = appdata.filter(|v| !v.is_empty())?;
    Some(legacy_godot_config_in_appdata(Path::new(base)))
}

/// Windows implementation of [`PlatformServices`].
pub struct WindowsPlatform;

impl PlatformServices for WindowsPlatform {
    const NAME: &'static str = "windows";
    const PATH_LAYOUT: super::paths::PathLayout = super::paths::PathLayout::Windows;
    const IS_MOBILE: bool = desktop::IS_MOBILE;
    const REFRESH_PLATFORM: RefreshPlatform = desktop::REFRESH_PLATFORM;

    fn supports_window_icon() -> bool {
        desktop::SUPPORTS_WINDOW_ICON
    }

    fn persists_window_rect() -> bool {
        desktop::PERSISTS_WINDOW_RECT
    }

    fn uses_native_desktop_dialog() -> bool {
        desktop::USES_NATIVE_DESKTOP_DIALOG
    }

    fn uses_case_insensitive_paths() -> bool {
        true
    }

    fn config_dir() -> Option<PathBuf> {
        let appdata = std::env::var_os("APPDATA");
        config_dir_from_appdata(appdata.as_deref())
    }

    fn legacy_godot_config() -> Option<PathBuf> {
        let appdata = std::env::var_os("APPDATA");
        let candidate = legacy_godot_config_from_appdata(appdata.as_deref())?;
        candidate.is_file().then_some(candidate)
    }

    fn cjk_font_candidates() -> &'static [&'static str] {
        font_loader::WINDOWS_FONT_CANDIDATES
    }

    fn symbol_font_candidates() -> &'static [&'static str] {
        font_loader::WINDOWS_SYMBOL_FALLBACK_CANDIDATES
    }

    fn readonly_font_prefixes() -> &'static [&'static str] {
        READONLY_FONT_PREFIXES
    }

    fn discover_system_font() -> Option<PathBuf> {
        let dirs = font_loader::windows_system_font_dirs();
        font_loader::discover_windows_font_in(&dirs)
    }

    fn process_rss_bytes() -> Option<u64> {
        #[cfg(target_os = "windows")]
        {
            crate::perf_stats::win32_rss::working_set_bytes()
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    }

    fn supports_desktop_high_res_timer() -> bool {
        true
    }

    fn should_block_gpu_work(
        lifecycle_paused: bool,
        bridge_suspended: bool,
        bridge_activity_paused: bool,
    ) -> bool {
        desktop::should_block_gpu_work(lifecycle_paused, bridge_suspended, bridge_activity_paused)
    }
}
