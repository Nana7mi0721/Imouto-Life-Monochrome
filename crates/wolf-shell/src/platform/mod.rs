//! Compile-time monomorphized platform abstraction layer for `wolf-shell`.
//!
//! Each target OS module is compiled unconditionally for cross-platform type checking
//! and unit testing of pure helpers (config path resolution, font candidate tables,
//! lifecycle gating). Exactly one `#[cfg(...)]` switch in this module binds
//! [`CurrentPlatform`] to the active OS implementation with zero dynamic dispatch
//! and zero `unsafe` code.

pub mod android;
pub mod desktop;
pub mod harmony;
pub mod ios;
pub mod linux;
pub mod macos;
pub mod mobile;
pub mod paths;
pub mod windows;

use std::path::PathBuf;

use crate::frame_pacing::RefreshPlatform;
use paths::{PathEnvironment, PathLayout, RuntimePaths};

/// Canonical directory name used under per-user OS config roots.
pub const APP_CONFIG_DIR_NAME: &str = "ImoutoLifeMonochrome";

/// Legacy Godot `app_userdata` directory name used during one-time config migration.
pub const LEGACY_GODOT_APP_NAME: &str = "妹！生活 ～单色～";

/// Compile-time platform capability, path, font, telemetry, and lifecycle contract.
pub trait PlatformServices {
    /// Short lowercase identifier for diagnostics and tests.
    const NAME: &'static str;

    const PATH_LAYOUT: PathLayout = PathLayout::Xdg;

    fn runtime_paths(opts: &crate::cli::LaunchOptions) -> Result<RuntimePaths, String> {
        PathEnvironment::current()?.resolve(Self::PATH_LAYOUT, opts)
    }

    /// Whether this target belongs to a mobile host (`Android` or `iOS`).
    const IS_MOBILE: bool;

    /// Refresh-rate and pacing policy family for this target.
    const REFRESH_PLATFORM: RefreshPlatform;

    /// Returns the host [`RefreshPlatform`].
    #[must_use]
    fn refresh_platform() -> RefreshPlatform {
        Self::REFRESH_PLATFORM
    }

    /// Whether the host supports setting a desktop titlebar/window icon at runtime.
    #[must_use]
    fn supports_window_icon() -> bool;

    /// Whether desktop window position and dimensions are persisted across launches.
    #[must_use]
    fn persists_window_rect() -> bool;

    /// Whether the in-game title screen exposes a Quit button.
    #[must_use]
    fn supports_title_quit() -> bool {
        !matches!(Self::REFRESH_PLATFORM, RefreshPlatform::Ios)
    }

    /// Whether save import/export uses a synchronous native desktop file dialog.
    #[must_use]
    fn uses_native_desktop_dialog() -> bool;

    /// Whether filesystem paths compare case-insensitively on this platform.
    #[must_use]
    fn uses_case_insensitive_paths() -> bool {
        false
    }

    /// Resolves the platform-standard per-user directory for `frontend.cfg` and logs,
    /// or `None` when the host manages its own sandboxed save/config directory (e.g. iOS).
    #[must_use]
    fn config_dir() -> Option<PathBuf>;

    /// Probes for a legacy Godot `frontend.cfg` eligible for one-time migration.
    #[must_use]
    fn legacy_godot_config() -> Option<PathBuf>;

    /// Ordered system CJK font candidates (full paths on POSIX/mobile, filenames on Windows).
    #[must_use]
    fn cjk_font_candidates() -> &'static [&'static str];

    /// Ordered system symbol fallback font candidates (e.g. geometric UI glyphs).
    #[must_use]
    fn symbol_font_candidates() -> &'static [&'static str] {
        &[]
    }

    /// Read-only OS-managed system font directory prefixes eligible for read-only `mmap`.
    #[must_use]
    fn readonly_font_prefixes() -> &'static [&'static str];

    /// Discovers the highest-priority OS system CJK font available at runtime.
    #[must_use]
    fn discover_system_font() -> Option<PathBuf>;

    /// Queries the current process resident memory / physical footprint in bytes.
    #[must_use]
    fn process_rss_bytes() -> Option<u64>;

    /// Whether the platform uses a desktop high-resolution OS timer guard (e.g. `winmm`).
    #[must_use]
    fn supports_desktop_high_res_timer() -> bool {
        false
    }

    /// Hook invoked when the resolved target presentation FPS changes.
    fn on_target_fps_changed(_fps: u32) {}

    /// Returns `true` when GPU/surface mutations must be blocked for lifecycle reasons.
    #[must_use]
    fn should_block_gpu_work(
        lifecycle_paused: bool,
        _bridge_suspended: bool,
        _bridge_activity_paused: bool,
    ) -> bool {
        lifecycle_paused
    }
}

/// Active platform implementation selected at compile time via a single `cfg` switch.
pub struct CurrentPlatform;

#[cfg(target_os = "windows")]
type ActivePlatform = windows::WindowsPlatform;
#[cfg(target_os = "macos")]
type ActivePlatform = macos::MacosPlatform;
#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
type ActivePlatform = linux::LinuxPlatform;
#[cfg(all(target_os = "linux", target_env = "ohos"))]
type ActivePlatform = harmony::HarmonyPlatform;
#[cfg(target_os = "android")]
type ActivePlatform = android::AndroidPlatform;
#[cfg(target_os = "ios")]
type ActivePlatform = ios::IosPlatform;
#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "android",
    target_os = "ios"
)))]
type ActivePlatform = desktop::GenericDesktopPlatform;

impl PlatformServices for CurrentPlatform {
    const NAME: &'static str = <ActivePlatform as PlatformServices>::NAME;
    const PATH_LAYOUT: PathLayout = ActivePlatform::PATH_LAYOUT;
    const IS_MOBILE: bool = <ActivePlatform as PlatformServices>::IS_MOBILE;
    const REFRESH_PLATFORM: RefreshPlatform =
        <ActivePlatform as PlatformServices>::REFRESH_PLATFORM;

    fn runtime_paths(opts: &crate::cli::LaunchOptions) -> Result<RuntimePaths, String> {
        <ActivePlatform as PlatformServices>::runtime_paths(opts)
    }

    fn supports_window_icon() -> bool {
        <ActivePlatform as PlatformServices>::supports_window_icon()
    }

    fn persists_window_rect() -> bool {
        <ActivePlatform as PlatformServices>::persists_window_rect()
    }

    fn supports_title_quit() -> bool {
        <ActivePlatform as PlatformServices>::supports_title_quit()
    }

    fn uses_native_desktop_dialog() -> bool {
        <ActivePlatform as PlatformServices>::uses_native_desktop_dialog()
    }

    fn uses_case_insensitive_paths() -> bool {
        <ActivePlatform as PlatformServices>::uses_case_insensitive_paths()
    }

    fn config_dir() -> Option<PathBuf> {
        <ActivePlatform as PlatformServices>::config_dir()
    }

    fn legacy_godot_config() -> Option<PathBuf> {
        <ActivePlatform as PlatformServices>::legacy_godot_config()
    }

    fn cjk_font_candidates() -> &'static [&'static str] {
        <ActivePlatform as PlatformServices>::cjk_font_candidates()
    }

    fn symbol_font_candidates() -> &'static [&'static str] {
        <ActivePlatform as PlatformServices>::symbol_font_candidates()
    }

    fn readonly_font_prefixes() -> &'static [&'static str] {
        <ActivePlatform as PlatformServices>::readonly_font_prefixes()
    }

    fn discover_system_font() -> Option<PathBuf> {
        <ActivePlatform as PlatformServices>::discover_system_font()
    }

    fn process_rss_bytes() -> Option<u64> {
        <ActivePlatform as PlatformServices>::process_rss_bytes()
    }

    fn supports_desktop_high_res_timer() -> bool {
        <ActivePlatform as PlatformServices>::supports_desktop_high_res_timer()
    }

    fn on_target_fps_changed(fps: u32) {
        <ActivePlatform as PlatformServices>::on_target_fps_changed(fps);
    }

    fn should_block_gpu_work(
        lifecycle_paused: bool,
        bridge_suspended: bool,
        bridge_activity_paused: bool,
    ) -> bool {
        <ActivePlatform as PlatformServices>::should_block_gpu_work(
            lifecycle_paused,
            bridge_suspended,
            bridge_activity_paused,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::PathBuf;

    use super::*;
    use crate::config::CONFIG_FILENAME;

    #[test]
    fn current_platform_invariants_are_consistent() {
        assert!(!CurrentPlatform::NAME.is_empty());
        assert_eq!(
            CurrentPlatform::refresh_platform(),
            CurrentPlatform::REFRESH_PLATFORM
        );
        assert_eq!(
            CurrentPlatform::uses_native_desktop_dialog(),
            !CurrentPlatform::IS_MOBILE
        );
        assert_eq!(
            CurrentPlatform::supports_window_icon(),
            !CurrentPlatform::IS_MOBILE
        );
        assert_eq!(
            CurrentPlatform::persists_window_rect(),
            !CurrentPlatform::IS_MOBILE
        );
        assert!(!CurrentPlatform::cjk_font_candidates().is_empty());
        assert!(!CurrentPlatform::readonly_font_prefixes().is_empty());

        #[cfg(target_os = "windows")]
        {
            assert_eq!(CurrentPlatform::NAME, "windows");
            const { assert!(!CurrentPlatform::IS_MOBILE) };
            assert_eq!(CurrentPlatform::REFRESH_PLATFORM, RefreshPlatform::Desktop);
            assert!(CurrentPlatform::supports_desktop_high_res_timer());
            assert!(CurrentPlatform::uses_case_insensitive_paths());
            assert!(CurrentPlatform::supports_title_quit());
        }
        #[cfg(target_os = "macos")]
        {
            assert_eq!(CurrentPlatform::NAME, "macos");
            const { assert!(!CurrentPlatform::IS_MOBILE) };
            assert_eq!(CurrentPlatform::REFRESH_PLATFORM, RefreshPlatform::Desktop);
            assert!(!CurrentPlatform::supports_desktop_high_res_timer());
            assert!(CurrentPlatform::supports_title_quit());
        }
        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        {
            assert_eq!(CurrentPlatform::NAME, "linux");
            const { assert!(!CurrentPlatform::IS_MOBILE) };
            assert_eq!(CurrentPlatform::REFRESH_PLATFORM, RefreshPlatform::Desktop);
            assert!(!CurrentPlatform::supports_desktop_high_res_timer());
            assert!(CurrentPlatform::supports_title_quit());
        }
        #[cfg(all(target_os = "linux", target_env = "ohos"))]
        {
            assert_eq!(CurrentPlatform::NAME, "harmony");
            const { assert!(CurrentPlatform::IS_MOBILE) };
            assert_eq!(CurrentPlatform::REFRESH_PLATFORM, RefreshPlatform::Harmony);
            assert!(!CurrentPlatform::uses_native_desktop_dialog());
            assert!(!CurrentPlatform::supports_window_icon());
            assert!(!CurrentPlatform::persists_window_rect());
        }
        #[cfg(target_os = "android")]
        {
            assert_eq!(CurrentPlatform::NAME, "android");
            const { assert!(CurrentPlatform::IS_MOBILE) };
            assert_eq!(CurrentPlatform::REFRESH_PLATFORM, RefreshPlatform::Android);
            assert!(CurrentPlatform::supports_title_quit());
        }
        #[cfg(target_os = "ios")]
        {
            assert_eq!(CurrentPlatform::NAME, "ios");
            const { assert!(CurrentPlatform::IS_MOBILE) };
            assert_eq!(CurrentPlatform::REFRESH_PLATFORM, RefreshPlatform::Ios);
            assert!(!CurrentPlatform::supports_title_quit());
            assert_eq!(CurrentPlatform::config_dir(), None);
        }
    }

    #[test]
    fn linux_xdg_config_and_legacy_godot_paths_resolve_cleanly() {
        assert_eq!(
            linux::config_dir_from_env(Some(OsStr::new("/xdg/cfg")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/xdg/cfg").join(APP_CONFIG_DIR_NAME))
        );
        // Empty XDG_CONFIG_HOME falls back to $HOME/.config.
        assert_eq!(
            linux::config_dir_from_env(Some(OsStr::new("")), Some(OsStr::new("/home/u"))),
            Some(
                PathBuf::from("/home/u")
                    .join(".config")
                    .join(APP_CONFIG_DIR_NAME)
            )
        );
        assert_eq!(
            linux::config_dir_from_env(None, Some(OsStr::new("/home/u"))),
            Some(
                PathBuf::from("/home/u")
                    .join(".config")
                    .join(APP_CONFIG_DIR_NAME)
            )
        );
        assert_eq!(linux::config_dir_from_env(None, None), None);
        assert_eq!(
            linux::config_dir_from_env(Some(OsStr::new("")), Some(OsStr::new(""))),
            None
        );

        assert_eq!(
            linux::legacy_godot_config_from_env(
                Some(OsStr::new("/xdg/data")),
                Some(OsStr::new("/home/u"))
            ),
            Some(
                PathBuf::from("/xdg/data")
                    .join("godot")
                    .join("app_userdata")
                    .join(LEGACY_GODOT_APP_NAME)
                    .join(CONFIG_FILENAME)
            )
        );
        assert_eq!(
            linux::legacy_godot_config_from_env(None, Some(OsStr::new("/home/u"))),
            Some(
                PathBuf::from("/home/u")
                    .join(".local")
                    .join("share")
                    .join("godot")
                    .join("app_userdata")
                    .join(LEGACY_GODOT_APP_NAME)
                    .join(CONFIG_FILENAME)
            )
        );
        assert_eq!(linux::legacy_godot_config_from_env(None, None), None);
    }

    #[test]
    fn macos_config_and_legacy_godot_paths_resolve_cleanly() {
        assert_eq!(
            macos::config_dir_from_home(Some(OsStr::new("/Users/player"))),
            Some(
                PathBuf::from("/Users/player")
                    .join("Library")
                    .join("Application Support")
                    .join(APP_CONFIG_DIR_NAME)
            )
        );
        assert_eq!(macos::config_dir_from_home(Some(OsStr::new(""))), None);
        assert_eq!(macos::config_dir_from_home(None), None);

        assert_eq!(
            macos::legacy_godot_config_from_home(Some(OsStr::new("/Users/player"))),
            Some(
                PathBuf::from("/Users/player")
                    .join("Library")
                    .join("Application Support")
                    .join("Godot")
                    .join("app_userdata")
                    .join(LEGACY_GODOT_APP_NAME)
                    .join(CONFIG_FILENAME)
            )
        );
        assert_eq!(macos::legacy_godot_config_from_home(None), None);
    }

    #[test]
    fn windows_config_and_legacy_godot_paths_resolve_cleanly() {
        assert_eq!(
            windows::config_dir_from_appdata(Some(OsStr::new("C:\\Users\\p\\AppData\\Roaming"))),
            Some(PathBuf::from("C:\\Users\\p\\AppData\\Roaming").join(APP_CONFIG_DIR_NAME))
        );
        assert_eq!(windows::config_dir_from_appdata(Some(OsStr::new(""))), None);
        assert_eq!(windows::config_dir_from_appdata(None), None);

        assert_eq!(
            windows::legacy_godot_config_from_appdata(Some(OsStr::new("mock_appdata"))),
            Some(
                PathBuf::from("mock_appdata")
                    .join("Godot")
                    .join("app_userdata")
                    .join(LEGACY_GODOT_APP_NAME)
                    .join(CONFIG_FILENAME)
            )
        );
    }

    #[test]
    fn font_candidate_tables_cover_linux_macos_and_mobile() {
        assert!(!linux::CJK_FONT_CANDIDATES.is_empty());
        assert!(linux::CJK_FONT_CANDIDATES
            .iter()
            .all(|p| p.starts_with("/usr/share/fonts/")));
        assert!(linux::CJK_FONT_CANDIDATES
            .iter()
            .any(|p| p.contains("NotoSansCJK")));
        assert!(linux::READONLY_FONT_PREFIXES.contains(&"/usr/share/fonts/"));

        assert!(!macos::CJK_FONT_CANDIDATES.is_empty());
        assert!(macos::CJK_FONT_CANDIDATES
            .iter()
            .any(|p| p.contains("PingFang")));
        assert!(macos::READONLY_FONT_PREFIXES.contains(&"/System/Library/Fonts/"));
        assert!(macos::READONLY_FONT_PREFIXES.contains(&"/Library/Fonts/"));

        assert!(!android::AndroidPlatform::cjk_font_candidates().is_empty());
        assert!(!ios::IosPlatform::cjk_font_candidates().is_empty());
        assert!(harmony::HarmonyPlatform::cjk_font_candidates()
            .iter()
            .any(|path| path.contains("HarmonyOS")));
        assert!(ios::IosPlatform::should_block_gpu_work(false, true, false));
        assert!(ios::IosPlatform::should_block_gpu_work(false, false, true));
        assert!(ios::IosPlatform::should_block_gpu_work(true, false, false));
        assert!(!ios::IosPlatform::should_block_gpu_work(
            false, false, false
        ));
        assert!(!desktop::should_block_gpu_work(false, true, true));
        assert!(desktop::should_block_gpu_work(true, false, false));
    }
}
