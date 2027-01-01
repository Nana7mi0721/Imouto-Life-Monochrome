//! macOS desktop platform specialization.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[cfg(not(target_env = "ohos"))]
use winit::keyboard::{Key, ModifiersState};

use crate::config::legacy_godot_config_in_appdata;
use crate::frame_pacing::RefreshPlatform;
use crate::platform::{desktop, PlatformServices, APP_CONFIG_DIR_NAME};
#[cfg(not(target_env = "ohos"))]
use crate::ui_state::OverlayState;

#[cfg(not(target_env = "ohos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopCommand {
    OpenSettings,
    Hide,
    Minimize,
    Close,
    ToggleFullscreen,
    Quit,
    Consume,
}

// Commands follow the active layout. Even a blocked command must be consumed
// before the game can capture a remapped confirm key.
#[cfg(not(target_env = "ohos"))]
#[must_use]
pub fn command_for_press(
    key: &Key,
    modifiers: ModifiersState,
    repeat: bool,
    overlay: &OverlayState,
) -> Option<DesktopCommand> {
    if modifiers == ModifiersState::SUPER {
        return match key.as_ref() {
            Key::Character(",")
                if repeat || overlay.modal.is_some() || overlay.quick_settings.open =>
            {
                Some(DesktopCommand::Consume)
            }
            Key::Character(",") => Some(DesktopCommand::OpenSettings),
            Key::Character("h" | "H") if repeat => Some(DesktopCommand::Consume),
            Key::Character("h" | "H") => Some(DesktopCommand::Hide),
            Key::Character("m" | "M") if repeat => Some(DesktopCommand::Consume),
            Key::Character("m" | "M") => Some(DesktopCommand::Minimize),
            Key::Character("w" | "W") if repeat => Some(DesktopCommand::Consume),
            Key::Character("w" | "W") => Some(DesktopCommand::Close),
            Key::Character("q" | "Q") if repeat => Some(DesktopCommand::Consume),
            Key::Character("q" | "Q") => Some(DesktopCommand::Quit),
            _ => None,
        };
    }
    if modifiers == (ModifiersState::SUPER | ModifiersState::CONTROL) {
        return match key.as_ref() {
            Key::Character("f" | "F") if repeat => Some(DesktopCommand::Consume),
            Key::Character("f" | "F") => Some(DesktopCommand::ToggleFullscreen),
            _ => None,
        };
    }
    None
}

/// Ordered macOS system CJK font paths in descending priority.
pub const CJK_FONT_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/PingFang.ttc",
    "/System/Library/Fonts/STHeiti Medium.ttc",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    "/Library/Fonts/Arial Unicode.ttf",
];

/// Read-only macOS system font directory prefixes eligible for read-only `mmap`.
pub const READONLY_FONT_PREFIXES: &[&str] = &["/System/Library/Fonts/", "/Library/Fonts/"];

/// Resolves `~/Library/Application Support/ImoutoLifeMonochrome` from `HOME`.
#[must_use]
pub fn config_dir_from_home(home: Option<&OsStr>) -> Option<PathBuf> {
    let base = home.filter(|v| !v.is_empty())?;
    Some(
        PathBuf::from(base)
            .join("Library")
            .join("Application Support")
            .join(APP_CONFIG_DIR_NAME),
    )
}

/// Resolves the legacy Godot `frontend.cfg` path under `~/Library/Application Support`.
#[must_use]
pub fn legacy_godot_config_from_home(home: Option<&OsStr>) -> Option<PathBuf> {
    let base = home.filter(|v| !v.is_empty())?;
    Some(legacy_godot_config_in_appdata(
        &Path::new(base).join("Library").join("Application Support"),
    ))
}

/// Returns the first existing macOS CJK font from [`CJK_FONT_CANDIDATES`].
#[must_use]
pub fn discover_system_font() -> Option<PathBuf> {
    CJK_FONT_CANDIDATES
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

/// macOS implementation of [`PlatformServices`].
pub struct MacosPlatform;

impl PlatformServices for MacosPlatform {
    const NAME: &'static str = "macos";
    const PATH_LAYOUT: super::paths::PathLayout = super::paths::PathLayout::Macos;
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
        let home = std::env::var_os("HOME");
        config_dir_from_home(home.as_deref())
    }

    fn legacy_godot_config() -> Option<PathBuf> {
        let home = std::env::var_os("HOME");
        let candidate = legacy_godot_config_from_home(home.as_deref())?;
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
        #[cfg(target_os = "macos")]
        {
            crate::perf_stats::apple_rss::phys_footprint_bytes()
        }
        #[cfg(not(target_os = "macos"))]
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

#[cfg(all(test, not(target_env = "ohos")))]
mod tests {
    use super::*;

    #[test]
    fn command_for_press_handles_standard_macos_window_shortcuts() {
        let overlay = OverlayState::new();
        let cmd = ModifiersState::SUPER;
        let cmd_ctrl = ModifiersState::SUPER | ModifiersState::CONTROL;

        for (ch, expected) in [
            ("h", DesktopCommand::Hide),
            ("H", DesktopCommand::Hide),
            ("m", DesktopCommand::Minimize),
            ("M", DesktopCommand::Minimize),
            ("w", DesktopCommand::Close),
            ("W", DesktopCommand::Close),
        ] {
            let key = Key::Character(ch.into());
            assert_eq!(
                command_for_press(&key, cmd, false, &overlay),
                Some(expected)
            );
            assert_eq!(
                command_for_press(&key, cmd, true, &overlay),
                Some(DesktopCommand::Consume)
            );
            assert_eq!(command_for_press(&key, cmd_ctrl, false, &overlay), None);
        }

        for ch in ["f", "F"] {
            let key = Key::Character(ch.into());
            assert_eq!(
                command_for_press(&key, cmd_ctrl, false, &overlay),
                Some(DesktopCommand::ToggleFullscreen)
            );
            assert_eq!(
                command_for_press(&key, cmd_ctrl, true, &overlay),
                Some(DesktopCommand::Consume)
            );
            assert_eq!(command_for_press(&key, cmd, false, &overlay), None);
            assert_eq!(
                command_for_press(&key, cmd_ctrl | ModifiersState::SHIFT, false, &overlay),
                None
            );
        }
    }
}
