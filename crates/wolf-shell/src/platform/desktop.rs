//! Shared desktop platform capabilities and fallback implementation.

use std::path::PathBuf;

use crate::frame_pacing::RefreshPlatform;
use crate::platform::{linux, PlatformServices};

/// Desktop platforms support runtime window icons.
pub const SUPPORTS_WINDOW_ICON: bool = true;

/// Desktop platforms persist non-minimized/non-maximized window geometry.
pub const PERSISTS_WINDOW_RECT: bool = true;

/// Desktop platforms use native file dialogs for save import/export.
pub const USES_NATIVE_DESKTOP_DIALOG: bool = true;

/// Desktop platforms are not mobile hosts.
pub const IS_MOBILE: bool = false;

/// Desktop refresh-rate policy family.
pub const REFRESH_PLATFORM: RefreshPlatform = RefreshPlatform::Desktop;

/// Desktop GPU-work gate only blocks when the shell itself paused rendering.
#[must_use]
pub const fn should_block_gpu_work(
    lifecycle_paused: bool,
    _bridge_suspended: bool,
    _bridge_activity_paused: bool,
) -> bool {
    lifecycle_paused
}

/// Fallback desktop implementation for non-Windows/macOS/Linux desktop targets.
pub struct GenericDesktopPlatform;

impl PlatformServices for GenericDesktopPlatform {
    const NAME: &'static str = "desktop";
    const IS_MOBILE: bool = IS_MOBILE;
    const REFRESH_PLATFORM: RefreshPlatform = REFRESH_PLATFORM;

    fn supports_window_icon() -> bool {
        SUPPORTS_WINDOW_ICON
    }

    fn persists_window_rect() -> bool {
        PERSISTS_WINDOW_RECT
    }

    fn uses_native_desktop_dialog() -> bool {
        USES_NATIVE_DESKTOP_DIALOG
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
        linux::CJK_FONT_CANDIDATES
    }

    fn readonly_font_prefixes() -> &'static [&'static str] {
        linux::READONLY_FONT_PREFIXES
    }

    fn discover_system_font() -> Option<PathBuf> {
        linux::discover_system_font()
    }

    fn process_rss_bytes() -> Option<u64> {
        None
    }

    fn should_block_gpu_work(
        lifecycle_paused: bool,
        bridge_suspended: bool,
        bridge_activity_paused: bool,
    ) -> bool {
        should_block_gpu_work(lifecycle_paused, bridge_suspended, bridge_activity_paused)
    }
}
