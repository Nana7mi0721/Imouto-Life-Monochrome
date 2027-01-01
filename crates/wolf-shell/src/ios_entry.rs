//! iOS entry point (`wolf_shell_ios_main`), sandbox path resolution, read-only
//! `Data/` zero-copy launch options, initial `System.sav` seeding, and ObjC host
//! callbacks into `mobile_host`.
//!
//! Path helpers and initial-save seeding are pure safe Rust and unit-test on every
//! host. All libobjc / `extern "C"` / pointer FFI is isolated in
//! `#[cfg(target_os = "ios")] mod imp`. `UIApplicationMain` is owned by `winit`
//! (`EventLoop::run_app`), so `main.m` and `wolf_shell_ios_main` never call it.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::cli::LaunchOptions;

/// Bundle subdirectory holding game data (`Payload/*.app/Data`), aligned with
/// `tools/package/ios_inject_data.py`.
pub const IOS_BUNDLE_DATA_DIR_NAME: &str = "Data";

/// Documents subdirectory visible to the iOS Files app for save management.
pub const IOS_DOCUMENTS_SAVE_DIR_NAME: &str = "Save";

/// App name subdirectory under `~/Library/Application Support` for `frontend.cfg`
/// and flight-recorder logs (kept out of the Files app `Documents/` view).
pub const IOS_CONFIG_DIR_NAME: &str = "ImoutoLife";

#[must_use]
pub fn ios_data_dir_from_bundle_resource(resource_path: &Path) -> PathBuf {
    resource_path.join(IOS_BUNDLE_DATA_DIR_NAME)
}

#[must_use]
pub fn ios_save_dir(home: &Path) -> PathBuf {
    home.join("Documents").join(IOS_DOCUMENTS_SAVE_DIR_NAME)
}

#[must_use]
pub fn ios_config_dir(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join(IOS_CONFIG_DIR_NAME)
}

/// Builds iOS `LaunchOptions` reading game data directly from the app bundle
/// (`<resourcePath>/Data`, including `Data/media.pak` without first-launch unpack).
#[must_use]
pub fn build_ios_launch_options(data_root: PathBuf, home: &Path) -> LaunchOptions {
    LaunchOptions {
        data_root: Some(data_root),
        save_dir: Some(ios_save_dir(home)),
        config_dir: Some(ios_config_dir(home)),
        touch_mode: true,
        idle_throttle: None,
        ..LaunchOptions::default()
    }
}

/// Creates `save_dir` and seeds initial `System.sav` from `data_root/Save/System.sav`
/// only when the player does not already have one (`create_new` no-overwrite guard).
///
/// Returns `Ok(true)` when a seed file was written, `Ok(false)` when an existing
/// save was preserved or no bundle seed exists.
pub fn ensure_ios_save_dir_and_seed_system_save(
    data_root: &Path,
    save_dir: &Path,
) -> Result<bool, String> {
    fs::create_dir_all(save_dir)
        .map_err(|err| format!("无法创建存档目录 {}: {err}", save_dir.display()))?;
    let dest = save_dir.join("System.sav");
    if fs::symlink_metadata(&dest).is_ok() {
        return Ok(false);
    }
    let src = data_root.join("Save").join("System.sav");
    if !src.is_file() {
        return Ok(false);
    }

    let bytes = fs::read(&src)
        .map_err(|err| format!("无法读取内置初始 System.sav {}: {err}", src.display()))?;
    match OpenOptions::new().write(true).create_new(true).open(&dest) {
        Ok(mut out) => {
            let write_res = io::Write::write_all(&mut out, &bytes);
            if let Err(err) = write_res {
                drop(out);
                let _ = fs::remove_file(&dest);
                return Err(format!("写入初始 System.sav 失败: {err}"));
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(format!("创建初始 System.sav 失败: {err}")),
    }
}

/// Queues presentation of `UIDocumentPickerViewController` for save import on iOS.
#[cfg(target_os = "ios")]
pub fn present_import_picker() -> Result<(), String> {
    imp::present_import_picker()
}

/// Queues presentation of `UIDocumentPickerViewController` export sheet for the
/// staged zip on iOS.
#[cfg(target_os = "ios")]
pub fn present_export_picker(staged_path: &Path, suggested_name: &str) -> Result<(), String> {
    imp::present_export_picker(staged_path, suggested_name)
}

/// Dismisses any active iOS document picker and invalidates pending callbacks.
#[cfg(target_os = "ios")]
pub fn cancel_picker() {
    imp::cancel_native_picker();
}

#[cfg(any(target_os = "ios", test))]
fn startup_message(error: crate::mobile_host::MobileStartupError) -> String {
    format!(
        "启动失败\n\n{}\n\n请从应用切换器关闭本应用后重新打开。",
        error.message()
    )
}

#[cfg(target_os = "ios")]
pub(crate) use imp::show_startup_error;

#[cfg(target_os = "ios")]
mod imp {
    #![allow(unsafe_code)]

    use super::build_ios_launch_options;
    use crate::mobile_host::{deliver_ios_picker_callback, lock_host_bridge, MobilePickerKind};
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::path::PathBuf;
    use winit::application::ApplicationHandler;
    use winit::event_loop::{ActiveEventLoop, EventLoop};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::{Window, WindowId};

    type Id = *mut c_void;
    type Sel = *mut c_void;

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
    }

    #[link(name = "Foundation", kind = "framework")]
    extern "C" {
        fn NSHomeDirectory() -> Id;
    }

    extern "C" {
        fn wolf_ios_show_startup_error(view: *mut c_void, message: *const c_char);
        fn wolf_ios_present_import_picker(request_id: u64);
        fn wolf_ios_present_export_picker(
            source_path: *const c_char,
            suggested_name: *const c_char,
            request_id: u64,
        );
        fn wolf_ios_cancel_picker();
    }

    struct StartupPage {
        window: Option<Window>,
        message: CString,
    }

    impl ApplicationHandler for StartupPage {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.window.is_some() {
                return;
            }
            let Ok(window) = event_loop.create_window(Window::default_attributes()) else {
                eprintln!("[wolf-shell] iOS startup window unavailable");
                return;
            };
            if let Ok(handle) = window.window_handle() {
                if let RawWindowHandle::UiKit(view) = handle.as_raw() {
                    // SAFETY: resumed runs on the UIKit main thread. The window owns the
                    // UIView and UIKit copies the NUL-terminated message synchronously.
                    unsafe {
                        wolf_ios_show_startup_error(view.ui_view.as_ptr(), self.message.as_ptr());
                    }
                }
            }
            self.window = Some(window);
        }

        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: winit::event::WindowEvent) {
        }
    }

    pub(crate) fn show_startup_error(
        error: crate::mobile_host::MobileStartupError,
        config_dir: Option<&std::path::Path>,
    ) -> Result<(), String> {
        let message = super::startup_message(error);
        if let Some(dir) = config_dir {
            let _ = std::fs::write(dir.join("ios_last_error.txt"), &message);
        }
        let mut page = StartupPage {
            window: None,
            message: CString::new(message).expect("static startup text has no NUL"),
        };
        EventLoop::new()
            .and_then(|events| events.run_app(&mut page))
            .map_err(|err| format!("iOS startup display failed: {err}"))
    }

    fn sel(name: &[u8]) -> Sel {
        // SAFETY: static NUL-terminated selector names.
        unsafe { sel_registerName(name.as_ptr().cast()) }
    }

    fn send_id(recv: Id, op: Sel) -> Id {
        let f: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `recv` implements `op` returning an Objective-C object.
        unsafe { f(recv, op) }
    }

    fn nsstring_utf8_string(obj: Id) -> Option<String> {
        if obj.is_null() {
            return None;
        }
        let f: unsafe extern "C" fn(Id, Sel) -> *const c_char =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `NSString` responds to `UTF8String` with a NUL-terminated UTF-8 buffer.
        let ptr = unsafe { f(obj, sel(b"UTF8String\0")) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: non-null NUL-terminated UTF-8 string returned by NSString.
        Some(
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned(),
        )
    }

    fn bundle_resource_path() -> Option<PathBuf> {
        let cls = unsafe { objc_getClass(c"NSBundle".as_ptr()) };
        if cls.is_null() {
            return None;
        }
        let bundle = send_id(cls, sel(b"mainBundle\0"));
        if bundle.is_null() {
            return None;
        }
        let path_str = send_id(bundle, sel(b"resourcePath\0"));
        nsstring_utf8_string(path_str).map(PathBuf::from)
    }

    fn home_dir() -> PathBuf {
        if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            return PathBuf::from(home);
        }
        let ns_home = unsafe { NSHomeDirectory() };
        if let Some(s) = nsstring_utf8_string(ns_home) {
            if !s.is_empty() {
                return PathBuf::from(s);
            }
        }
        bundle_resource_path()
            .and_then(|p| p.parent().map(|bundle| bundle.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    fn data_root_dir() -> PathBuf {
        if let Some(resource) = bundle_resource_path() {
            return super::ios_data_dir_from_bundle_resource(&resource);
        }
        std::env::current_exe()
            .ok()
            .and_then(|exe| {
                exe.parent()
                    .map(|dir| dir.join(super::IOS_BUNDLE_DATA_DIR_NAME))
            })
            .unwrap_or_else(|| PathBuf::from(super::IOS_BUNDLE_DATA_DIR_NAME))
    }

    pub(super) fn cancel_native_picker() {
        // SAFETY: C symbol defined by `WolfIosFilePicker.mm`, no arguments, non-blocking.
        unsafe { wolf_ios_cancel_picker() };
    }

    pub(super) fn present_import_picker() -> Result<(), String> {
        let armed = {
            let mut bridge = lock_host_bridge();
            bridge.arm_ios_picker(MobilePickerKind::Import)
        };
        let Some((request_id, evicted_stale)) = armed else {
            // A fresh picker is already open; ignore duplicate triggers silently.
            return Ok(());
        };
        if evicted_stale {
            cancel_native_picker();
        }
        // SAFETY: C function implemented by `WolfIosFilePicker.mm`, takes plain uint64.
        unsafe { wolf_ios_present_import_picker(request_id) };
        Ok(())
    }

    pub(super) fn present_export_picker(
        staged_path: &std::path::Path,
        suggested_name: &str,
    ) -> Result<(), String> {
        let src_c = CString::new(staged_path.to_string_lossy().as_bytes())
            .map_err(|_| "导出暂存路径包含非法 NUL 字符".to_owned())?;
        let name_c =
            CString::new(suggested_name).map_err(|_| "导出文件名包含非法 NUL 字符".to_owned())?;

        let armed = {
            let mut bridge = lock_host_bridge();
            bridge.arm_ios_picker(MobilePickerKind::Export)
        };
        let Some((request_id, evicted_stale)) = armed else {
            return Ok(());
        };
        if evicted_stale {
            cancel_native_picker();
        }
        // SAFETY: `src_c` and `name_c` are NUL-terminated and live for the duration of
        // the call; ObjC copies them synchronously before returning.
        unsafe {
            wolf_ios_present_export_picker(src_c.as_ptr(), name_c.as_ptr(), request_id);
        }
        Ok(())
    }

    fn catch_ffi_panic<T, F: FnOnce() -> T>(name: &str, fallback: T, f: F) -> T {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            Ok(value) => value,
            Err(_) => {
                // Write fixed byte slices directly to avoid allocation or formatting panics.
                let mut stderr = std::io::stderr();
                let _ = std::io::Write::write_all(&mut stderr, b"[wolf-shell] panic caught in ");
                let _ = std::io::Write::write_all(&mut stderr, name.as_bytes());
                let _ = std::io::Write::write_all(&mut stderr, b"\n");
                fallback
            }
        }
    }

    #[no_mangle]
    pub extern "C" fn wolf_ios_set_safe_area_insets(left: i32, top: i32, right: i32, bottom: i32) {
        catch_ffi_panic("wolf_ios_set_safe_area_insets", (), || {
            let mut bridge = lock_host_bridge();
            bridge.set_safe_area_insets(crate::mobile_host::SafeAreaInsets {
                left,
                top,
                right,
                bottom,
            });
        });
    }

    #[no_mangle]
    pub extern "C" fn wolf_ios_notify_lifecycle(state: i32) {
        catch_ffi_panic("wolf_ios_notify_lifecycle", (), || {
            let mut bridge = lock_host_bridge();
            bridge.apply_ios_lifecycle(state);
        });
    }

    #[no_mangle]
    pub extern "C" fn wolf_ios_notify_audio_interruption(began: bool, should_resume: bool) {
        catch_ffi_panic("wolf_ios_notify_audio_interruption", (), || {
            let mut bridge = lock_host_bridge();
            bridge.notify_audio_interruption(began, should_resume);
        });
    }

    #[no_mangle]
    pub extern "C" fn wolf_ios_notify_audio_route_lost() {
        catch_ffi_panic("wolf_ios_notify_audio_route_lost", (), || {
            let mut bridge = lock_host_bridge();
            bridge.notify_audio_route_lost();
        });
    }

    #[no_mangle]
    pub extern "C" fn wolf_ios_picker_result(request_id: u64, path: *const c_char, status: i32) {
        catch_ffi_panic("wolf_ios_picker_result", (), || {
            let path_str = if path.is_null() {
                String::new()
            } else {
                // SAFETY: ObjC caller passes a NUL-terminated UTF-8 string (or NULL) that
                // stays alive for the duration of this synchronous call; copied immediately.
                unsafe { CStr::from_ptr(path) }
                    .to_string_lossy()
                    .into_owned()
            };
            deliver_ios_picker_callback(request_id, path_str, status);
        });
    }

    #[no_mangle]
    pub extern "C" fn wolf_shell_ios_main() -> i32 {
        catch_ffi_panic("wolf_shell_ios_main", 1, || {
            crate::lifecycle::install_panic_hook();
            let data_root = data_root_dir();
            let home = home_dir();
            let opts = build_ios_launch_options(data_root.clone(), &home);
            let config_dir = opts
                .config_dir
                .clone()
                .unwrap_or_else(|| super::ios_config_dir(&home));
            let _ = std::fs::create_dir_all(&config_dir);

            match crate::app::run_ios(opts) {
                Ok(()) => 0,
                Err(err) => {
                    eprintln!("[wolf-shell] iOS shell failed: {err}");
                    let _ =
                        std::fs::write(config_dir.join("ios_last_error.txt"), format!("{err}\n"));
                    1
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn startup_page_explains_session_failure_without_exposing_sandbox_or_offering_quit() {
        use crate::mobile_host::MobileStartupError;
        for (raw, expected) in [
            (
                "cannot load game data from /private/sandbox/Data: corrupt",
                "游戏资源",
            ),
            ("boot failed: /private/sandbox/config", "初始化失败"),
        ] {
            let text = startup_message(MobileStartupError::session(raw));
            assert!(text.contains("启动失败") && text.contains(expected));
            assert!(text.contains("应用切换器"));
            assert!(!text.contains('/') && !text.contains("退出"));
        }
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("wolf_ios_entry_{tag}_{}_{}", std::process::id(), n))
    }

    #[test]
    fn ios_sandbox_paths_match_contract() {
        let home = Path::new("/var/mobile/Containers/Data/Application/UUID");
        assert_eq!(
            ios_data_dir_from_bundle_resource(Path::new(
                "/var/containers/Bundle/Application/X/ImoutoLife.app"
            )),
            PathBuf::from("/var/containers/Bundle/Application/X/ImoutoLife.app/Data")
        );
        assert_eq!(ios_save_dir(home), home.join("Documents").join("Save"));
        assert_eq!(
            ios_config_dir(home),
            home.join("Library")
                .join("Application Support")
                .join("ImoutoLife")
        );

        let opts = build_ios_launch_options(PathBuf::from("/bundle/Data"), home);
        assert_eq!(opts.data_root.as_deref(), Some(Path::new("/bundle/Data")));
        assert_eq!(opts.save_dir.as_deref(), Some(ios_save_dir(home).as_path()));
        assert_eq!(
            opts.config_dir.as_deref(),
            Some(ios_config_dir(home).as_path())
        );
        assert!(opts.touch_mode);
        assert_eq!(opts.idle_throttle, None);
        assert!(matches!(opts.entry, crate::cli::EntryMode::Boot));
    }

    #[test]
    fn seed_initial_system_save_never_overwrites_existing_player_save() {
        let root = scratch_dir("seed");
        let data_root = root.join("Data");
        let save_src = data_root.join("Save");
        fs::create_dir_all(&save_src).expect("create data Save");
        fs::write(save_src.join("System.sav"), b"bundle-initial-system-save")
            .expect("write bundle System.sav");

        let save_dir = root.join("Documents").join("Save");
        let seeded =
            ensure_ios_save_dir_and_seed_system_save(&data_root, &save_dir).expect("first seed");
        assert!(seeded);
        assert_eq!(
            fs::read(save_dir.join("System.sav")).expect("read seeded"),
            b"bundle-initial-system-save"
        );

        fs::write(save_dir.join("System.sav"), b"player-modified").expect("modify save");
        let seeded_again = ensure_ios_save_dir_and_seed_system_save(&data_root, &save_dir)
            .expect("second call must succeed without overwrite");
        assert!(!seeded_again);
        assert_eq!(
            fs::read(save_dir.join("System.sav")).expect("read preserved"),
            b"player-modified"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn seed_missing_bundle_system_save_is_noop() {
        let root = scratch_dir("seed_missing");
        let data_root = root.join("Data");
        let save_dir = root.join("Save");
        fs::create_dir_all(&data_root).expect("create data root");
        assert!(
            !ensure_ios_save_dir_and_seed_system_save(&data_root, &save_dir)
                .expect("missing seed tolerated")
        );
        assert!(save_dir.is_dir());
        assert!(!save_dir.join("System.sav").exists());
        let _ = fs::remove_dir_all(&root);
    }
}
