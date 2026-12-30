//! HarmonyOS NEXT platform specialization for the OHOS Rust target.
//!
//! `aarch64-unknown-linux-ohos` reports `target_os = "linux"`, but its host
//! services are not desktop Linux services. Keep the platform identity and
//! mobile-safe capabilities explicit until a native Harmony host is available.

use std::path::PathBuf;

use crate::font_loader;
use crate::frame_pacing::RefreshPlatform;
use crate::platform::paths::PathLayout;
use crate::platform::{mobile, PlatformServices};

/// Read-only system font prefixes used by HarmonyOS and its Linux-compatible runtime.
pub const READONLY_FONT_PREFIXES: &[&str] =
    &["/system/fonts/", "/system/product/fonts/", "/vendor/fonts/"];

/// HarmonyOS implementation selected for `target_env = "ohos"`.
pub struct HarmonyPlatform;

impl PlatformServices for HarmonyPlatform {
    const NAME: &'static str = "harmony";
    const PATH_LAYOUT: PathLayout = PathLayout::Harmony;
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
        None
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
        let contents = std::fs::read_to_string("/proc/self/status").ok()?;
        crate::perf_stats::parse_proc_status_vm_rss_bytes(&contents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::LaunchOptions;
    use crate::platform::paths::PathEnvironment;

    #[test]
    fn native_sandbox_is_required_before_any_runtime_path_can_resolve() {
        assert_eq!(HarmonyPlatform::config_dir(), None);
        assert_eq!(HarmonyPlatform::legacy_godot_config(), None);
        let opts = LaunchOptions {
            data_root: Some(PathBuf::from("synthetic-data")),
            save_dir: Some(PathBuf::from("synthetic-save")),
            config_dir: Some(PathBuf::from("synthetic-config")),
            ..LaunchOptions::default()
        };
        let env = PathEnvironment {
            home: Some(PathBuf::from("synthetic-home")),
            xdg_data: Some(PathBuf::from("synthetic-xdg-data")),
            xdg_config: Some(PathBuf::from("synthetic-xdg-config")),
            ..PathEnvironment::default()
        };
        let error = env
            .resolve(HarmonyPlatform::PATH_LAYOUT, &opts)
            .unwrap_err();
        assert!(error.contains("HarmonyOS"));
        assert!(!error.contains("synthetic-"));
        const { assert!(HarmonyPlatform::IS_MOBILE) };
        assert!(!HarmonyPlatform::uses_native_desktop_dialog());
        assert!(!HarmonyPlatform::persists_window_rect());
    }
}
