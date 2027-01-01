//! HarmonyOS NEXT platform specialization for the OHOS Rust target.
//!
//! `aarch64-unknown-linux-ohos` reports `target_os = "linux"`, but its host
//! services are not desktop Linux services. Keep the platform identity and
//! mobile-safe capabilities explicit until a native Harmony host is available.

use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::font_loader;
use crate::frame_pacing::RefreshPlatform;
use crate::platform::paths::{PathEnvironment, PathLayout, RuntimePaths};
use crate::platform::{mobile, PlatformServices};

/// Explicit native host sandbox directories registered by the HarmonyOS entry point.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarmonySandbox {
    pub files_dir: PathBuf,
    pub cache_dir: PathBuf,
}

static SANDBOX: OnceLock<Mutex<Option<HarmonySandbox>>> = OnceLock::new();

fn sandbox_slot() -> &'static Mutex<Option<HarmonySandbox>> {
    SANDBOX.get_or_init(|| Mutex::new(None))
}

/// Validates that a sandbox path is non-empty, absolute, and free of `.` / `..` segments.
pub(crate) fn is_clean_sandbox_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

/// Registers the explicit HarmonyOS application sandbox directories.
///
/// Rejects empty, relative, or `.` / `..`-containing paths.
pub fn register_sandbox(files_dir: PathBuf, cache_dir: PathBuf) -> Result<(), String> {
    if !is_clean_sandbox_path(&files_dir) {
        return Err("HarmonyOS 沙箱 files_dir 必须是无相对跳转的绝对路径。".to_owned());
    }
    if !is_clean_sandbox_path(&cache_dir) {
        return Err("HarmonyOS 沙箱 cache_dir 必须是无相对跳转的绝对路径。".to_owned());
    }
    let mut guard = sandbox_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(HarmonySandbox {
        files_dir,
        cache_dir,
    });
    Ok(())
}

/// Returns the currently registered HarmonyOS sandbox directories, if any.
#[must_use]
pub fn registered_sandbox() -> Option<HarmonySandbox> {
    sandbox_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Ordered HarmonyOS NEXT system CJK font candidates, prioritizing HarmonyOS Sans
/// before falling back to generic CJK system faces.
pub const HARMONY_CJK_CANDIDATES: &[&str] = &[
    "/system/fonts/HarmonyOS_Sans_SC_Regular.ttf",
    "/system/fonts/HarmonyOS_Sans_SC.ttf",
    "/system/fonts/HarmonyOS_Sans_SC_Medium.ttf",
    "/system/fonts/HarmonyOS_Sans_SC_Bold.ttf",
    "/system/fonts/HarmonyOS_Sans_TC_Regular.ttf",
    "/system/fonts/NotoSansSC-Regular.otf",
    "/system/fonts/NotoSansSC-Regular.ttf",
    "/system/fonts/NotoSansCJK-Bold.ttc",
    "/system/fonts/NotoSansCJK-Regular.ttc",
    "/system/fonts/SysFont-Regular.ttf",
    "/system/fonts/NotoSansJP-Regular.otf",
    "/system/fonts/DroidSansFallback.ttf",
];

/// Read-only system font prefixes used by HarmonyOS and its Linux-compatible runtime.
pub const READONLY_FONT_PREFIXES: &[&str] =
    &["/system/fonts/", "/system/product/fonts/", "/vendor/fonts/"];

/// HarmonyOS implementation selected for `target_env = "ohos"`.
pub struct HarmonyPlatform;

impl PlatformServices for HarmonyPlatform {
    const NAME: &'static str = "harmony";
    const PATH_LAYOUT: PathLayout = PathLayout::Harmony;
    const IS_MOBILE: bool = mobile::IS_MOBILE;
    const REFRESH_PLATFORM: RefreshPlatform = RefreshPlatform::Harmony;

    fn runtime_paths(opts: &crate::cli::LaunchOptions) -> Result<RuntimePaths, String> {
        PathEnvironment {
            harmony_sandbox: registered_sandbox(),
            ..PathEnvironment::default()
        }
        .resolve(Self::PATH_LAYOUT, opts)
    }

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
        HARMONY_CJK_CANDIDATES
    }

    fn readonly_font_prefixes() -> &'static [&'static str] {
        READONLY_FONT_PREFIXES
    }

    fn discover_system_font() -> Option<PathBuf> {
        let candidates: Vec<PathBuf> = HARMONY_CJK_CANDIDATES.iter().map(PathBuf::from).collect();
        // `discover_ios_cjk_fallback_in` is a pure cross-platform candidate probe with no OS gate.
        font_loader::discover_ios_cjk_fallback_in(&candidates)
            .or_else(font_loader::discover_android_cjk_fallback)
    }

    fn on_target_fps_changed(fps: u32) {
        #[cfg(all(target_os = "linux", target_env = "ohos"))]
        {
            crate::ohos::on_target_fps_changed(fps);
        }
        #[cfg(not(all(target_os = "linux", target_env = "ohos")))]
        {
            let _ = fps;
        }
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

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "wolf_shell_harmony_{label}_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn explicit_sandbox_paths_resolve_without_desktop_env() {
        use crate::platform::paths::SaveLocation;

        let root = TempDir::new("explicit_sandbox");
        let files_dir = root.0.join("files");
        let cache_dir = root.0.join("cache");
        let data_root = files_dir.join("data");
        let save_dir = files_dir.join("Save");
        let config_dir = files_dir.join("config");
        std::fs::create_dir_all(data_root.join("BasicData")).expect("create BasicData");
        std::fs::write(data_root.join("BasicData/CommonEvent.dat"), b"fixture")
            .expect("write CommonEvent.dat");
        std::fs::create_dir_all(&save_dir).expect("create Save");
        std::fs::create_dir_all(&config_dir).expect("create config");
        std::fs::create_dir_all(&cache_dir).expect("create cache");

        let opts = LaunchOptions {
            data_root: Some(data_root.clone()),
            save_dir: Some(save_dir.clone()),
            config_dir: Some(config_dir.clone()),
            ..LaunchOptions::default()
        };
        let env = PathEnvironment {
            harmony_sandbox: Some(HarmonySandbox {
                files_dir: files_dir.clone(),
                cache_dir: cache_dir.clone(),
            }),
            home: Some(PathBuf::from("synthetic-home")),
            xdg_data: Some(PathBuf::from("synthetic-xdg-data")),
            xdg_config: Some(PathBuf::from("synthetic-xdg-config")),
            xdg_cache: Some(PathBuf::from("synthetic-xdg-cache")),
            ..PathEnvironment::default()
        };

        let resolved = env
            .resolve(HarmonyPlatform::PATH_LAYOUT, &opts)
            .expect("harmony sandbox paths must resolve");
        assert_eq!(resolved.data_root, data_root);
        assert_eq!(resolved.save_dir, save_dir);
        assert_eq!(resolved.save_location, SaveLocation::Sandbox);
        assert_eq!(resolved.config_dir, config_dir);
        assert_eq!(resolved.log_dir, config_dir);
        assert_eq!(resolved.cache_dir, cache_dir);
        assert_eq!(resolved.temp_dir, cache_dir.join("tmp"));
        assert_eq!(resolved.legacy_config, None);
    }

    #[test]
    fn harmony_rejects_paths_outside_sandbox_or_with_parent_traversal() {
        let root = TempDir::new("reject_sandbox");
        let files_dir = root.0.join("files");
        let cache_dir = root.0.join("cache");
        let data_root = files_dir.join("data");
        let save_dir = files_dir.join("Save");
        let config_dir = files_dir.join("config");
        std::fs::create_dir_all(data_root.join("BasicData")).expect("create BasicData");
        std::fs::write(data_root.join("BasicData/CommonEvent.dat"), b"fixture")
            .expect("write CommonEvent.dat");
        std::fs::create_dir_all(&save_dir).expect("create Save");
        std::fs::create_dir_all(&config_dir).expect("create config");
        std::fs::create_dir_all(&cache_dir).expect("create cache");

        let sandbox = HarmonySandbox {
            files_dir: files_dir.clone(),
            cache_dir: cache_dir.clone(),
        };
        let env_with_sandbox = PathEnvironment {
            harmony_sandbox: Some(sandbox),
            ..PathEnvironment::default()
        };

        let assert_rejected = |env: &PathEnvironment, opts: &LaunchOptions| {
            let err = env.resolve(HarmonyPlatform::PATH_LAYOUT, opts).unwrap_err();
            assert_eq!(err, "HarmonyOS 原生宿主与应用沙箱尚未接入，当前无法启动。");
            assert!(!err.contains("synthetic-"));
        };

        // Outside files_dir.
        assert_rejected(
            &env_with_sandbox,
            &LaunchOptions {
                data_root: Some(data_root.clone()),
                save_dir: Some(root.0.join("synthetic-outside-save")),
                config_dir: Some(config_dir.clone()),
                ..LaunchOptions::default()
            },
        );
        // Parent traversal (`..`) inside save_dir.
        assert_rejected(
            &env_with_sandbox,
            &LaunchOptions {
                data_root: Some(data_root.clone()),
                save_dir: Some(files_dir.join("synthetic-sub/../Save")),
                config_dir: Some(config_dir.clone()),
                ..LaunchOptions::default()
            },
        );
        // Missing explicit config_dir.
        assert_rejected(
            &env_with_sandbox,
            &LaunchOptions {
                data_root: Some(data_root.clone()),
                save_dir: Some(save_dir.clone()),
                config_dir: None,
                ..LaunchOptions::default()
            },
        );
        // Missing harmony_sandbox.
        assert_rejected(
            &PathEnvironment::default(),
            &LaunchOptions {
                data_root: Some(data_root.clone()),
                save_dir: Some(save_dir.clone()),
                config_dir: Some(config_dir.clone()),
                ..LaunchOptions::default()
            },
        );
        // Sibling prefix collision (`files_evil` must not match `files`).
        assert_rejected(
            &env_with_sandbox,
            &LaunchOptions {
                data_root: Some(data_root),
                save_dir: Some(root.0.join("files_synthetic_evil/Save")),
                config_dir: Some(config_dir),
                ..LaunchOptions::default()
            },
        );

        // register_sandbox validation.
        assert!(register_sandbox(PathBuf::new(), cache_dir.clone()).is_err());
        assert!(register_sandbox(PathBuf::from("relative/files"), cache_dir.clone()).is_err());
        assert!(register_sandbox(files_dir.join("../escape"), cache_dir.clone()).is_err());
        assert!(register_sandbox(files_dir.clone(), PathBuf::from("relative/cache")).is_err());
        assert!(register_sandbox(files_dir.clone(), cache_dir.join("../escape")).is_err());
    }

    #[test]
    fn register_sandbox_round_trips_through_harmony_platform_runtime_paths() {
        let root = TempDir::new("register_roundtrip");
        let files_dir = root.0.join("files");
        let cache_dir = root.0.join("cache");
        let data_root = files_dir.join("data");
        let save_dir = files_dir.join("Save");
        let config_dir = files_dir.join("config");
        std::fs::create_dir_all(data_root.join("BasicData")).expect("create BasicData");
        std::fs::write(data_root.join("BasicData/CommonEvent.dat"), b"fixture")
            .expect("write CommonEvent.dat");
        std::fs::create_dir_all(&save_dir).expect("create Save");
        std::fs::create_dir_all(&config_dir).expect("create config");
        std::fs::create_dir_all(&cache_dir).expect("create cache");

        struct ResetSandbox;
        impl Drop for ResetSandbox {
            fn drop(&mut self) {
                let mut guard = sandbox_slot()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *guard = None;
            }
        }
        let _reset = ResetSandbox;

        register_sandbox(files_dir.clone(), cache_dir.clone()).expect("register sandbox");
        assert_eq!(
            registered_sandbox(),
            Some(HarmonySandbox {
                files_dir: files_dir.clone(),
                cache_dir: cache_dir.clone(),
            })
        );

        let opts = LaunchOptions {
            data_root: Some(data_root.clone()),
            save_dir: Some(save_dir.clone()),
            config_dir: Some(config_dir.clone()),
            ..LaunchOptions::default()
        };
        let resolved = HarmonyPlatform::runtime_paths(&opts).expect("runtime_paths must resolve");
        assert_eq!(resolved.data_root, data_root);
        assert_eq!(resolved.save_dir, save_dir);
        assert_eq!(resolved.config_dir, config_dir);
        assert_eq!(resolved.cache_dir, cache_dir);
        assert_eq!(resolved.temp_dir, cache_dir.join("tmp"));
        assert_eq!(resolved.legacy_config, None);
    }

    #[test]
    fn harmony_uses_dedicated_refresh_platform_and_cjk_candidates() {
        assert_eq!(HarmonyPlatform::REFRESH_PLATFORM, RefreshPlatform::Harmony);
        let candidates = HarmonyPlatform::cjk_font_candidates();
        assert_eq!(candidates, HARMONY_CJK_CANDIDATES);
        assert_ne!(candidates, font_loader::ANDROID_CJK_CANDIDATES);
        assert!(candidates[0].contains("HarmonyOS_Sans_SC_Regular"));
        assert!(candidates.iter().all(|p| p.starts_with("/system/fonts/")));
    }
}
