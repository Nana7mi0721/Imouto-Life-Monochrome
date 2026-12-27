//! Linux and Steam Deck desktop platform specialization.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::config::CONFIG_FILENAME;
use crate::frame_pacing::RefreshPlatform;
use crate::platform::{desktop, PlatformServices, APP_CONFIG_DIR_NAME, LEGACY_GODOT_APP_NAME};

/// Ordered Linux system CJK font paths in descending priority.
pub const CJK_FONT_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
];

/// Read-only Linux system font directory prefix eligible for read-only `mmap`.
pub const READONLY_FONT_PREFIXES: &[&str] = &["/usr/share/fonts/"];

/// Resolves the XDG config directory (`$XDG_CONFIG_HOME/ImoutoLifeMonochrome` or
/// `$HOME/.config/ImoutoLifeMonochrome`).
#[must_use]
pub fn config_dir_from_env(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join(APP_CONFIG_DIR_NAME));
    }
    let home = home.filter(|v| !v.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join(APP_CONFIG_DIR_NAME),
    )
}

/// Resolves the legacy Godot `frontend.cfg` path under `$XDG_DATA_HOME` or `~/.local/share`.
#[must_use]
pub fn legacy_godot_config_from_env(
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    let base = xdg_data_home
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|v| !v.is_empty())
                .map(|h| Path::new(h).join(".local").join("share"))
        })?;
    Some(
        base.join("godot")
            .join("app_userdata")
            .join(LEGACY_GODOT_APP_NAME)
            .join(CONFIG_FILENAME),
    )
}

/// Returns the first existing Linux CJK font from [`CJK_FONT_CANDIDATES`].
#[must_use]
pub fn discover_system_font() -> Option<PathBuf> {
    CJK_FONT_CANDIDATES
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

/// Linux / Steam Deck implementation of [`PlatformServices`].
pub struct LinuxPlatform;

impl PlatformServices for LinuxPlatform {
    const NAME: &'static str = "linux";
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

    fn config_dir() -> Option<PathBuf> {
        let xdg = std::env::var_os("XDG_CONFIG_HOME");
        let home = std::env::var_os("HOME");
        config_dir_from_env(xdg.as_deref(), home.as_deref())
    }

    fn legacy_godot_config() -> Option<PathBuf> {
        let xdg = std::env::var_os("XDG_DATA_HOME");
        let home = std::env::var_os("HOME");
        let candidate = legacy_godot_config_from_env(xdg.as_deref(), home.as_deref())?;
        candidate.is_file().then_some(candidate)
    }

    fn cjk_font_candidates() -> &'static [&'static str] {
        CJK_FONT_CANDIDATES
    }

    fn readonly_font_prefixes() -> &'static [&'static str] {
        READONLY_FONT_PREFIXES
    }

    fn discover_system_font() -> Option<PathBuf> {
        discover_system_font()
    }

    fn process_rss_bytes() -> Option<u64> {
        #[cfg(target_os = "linux")]
        {
            let contents = std::fs::read_to_string("/proc/self/status").ok()?;
            crate::perf_stats::parse_proc_status_vm_rss_bytes(&contents)
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }

    fn should_block_gpu_work(
        lifecycle_paused: bool,
        bridge_suspended: bool,
        bridge_activity_paused: bool,
    ) -> bool {
        desktop::should_block_gpu_work(lifecycle_paused, bridge_suspended, bridge_activity_paused)
    }
}
