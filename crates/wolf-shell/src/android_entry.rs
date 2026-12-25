//! Android `cdylib` entrypoint (`android_main`), `MainActivity` JNI callback bridge,
//! APK asset staging source, and zero-copy `media.pak` descriptor helper.
//!
//! Split into two layers so pure bridge, launch-option, and manifest parsing logic
//! compiles and unit-tests on every desktop host with zero `unsafe`, while Android-only
//! `GameActivity` / `AAssetManager` / JNI symbols live behind `#[cfg(target_os = "android")]`.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use crate::android_staging::{
    is_save_rel_path, validate_staging_rel_path, AndroidUserPaths, StagingEntry,
};
use crate::cli::LaunchOptions;

/// APK asset directory prefix holding non-media game data and optional `media.pak`.
pub const APK_DATA_PREFIX: &str = "Data";

/// APK asset path for the optional newline-separated staging manifest.
pub const STAGING_MANIFEST_ASSET_PATH: &str = "Data/staging_manifest.txt";

/// APK asset path for an optional build-generated staging stamp file.
pub const STAGING_STAMP_ASSET_PATH: &str = "Data/.staging_stamp";

/// Preferred APK asset path for uncompressed `media.pak`.
pub const APK_MEDIA_PAK_ASSET_PATH: &str = "Data/media.pak";

/// Fallback top-level APK asset path for uncompressed `media.pak`.
pub const APK_MEDIA_PAK_ALT_ASSET_PATH: &str = "media.pak";

/// Fallback staging stamp when `Data/.staging_stamp` is not bundled in the APK.
pub const DEFAULT_STAGING_STAMP: &str = env!("CARGO_PKG_VERSION");

/// Core non-media game files probed when `Data/staging_manifest.txt` is absent.
pub const FALLBACK_CORE_ASSET_PATHS: &[&str] = &[
    "BasicData/Game.dat",
    "BasicData/CommonEvent.dat",
    "BasicData/TileSetData.dat",
    "BasicData/DataBase.dat",
    "BasicData/CDataBase.dat",
    "BasicData/SysDatabase.dat",
    "BasicData/SysDataBaseBasic.dat",
    "BasicData/MapTree.dat",
    "BasicData/MapTreeOpenStatus.dat",
    "MapData/TitleMap.mps",
    "MapData/Map002.mps",
    "MapData/Map003.mps",
    "MapData/Map024.mps",
    "MapData/Map031.mps",
    "Lolita.ttf",
    "Save/System.sav",
];

/// Display cutout and system-bar insets in physical pixels reported by Android `MainActivity`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SafeAreaInsets {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Result payload delivered by `MainActivity.nativeOnSafImportResult`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafImportResult {
    pub display_name: String,
    pub payload: Option<Vec<u8>>,
    pub error: Option<String>,
}

/// Result payload delivered by `MainActivity.nativeOnSafExportResult`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafExportResult {
    pub success: bool,
    pub error: Option<String>,
}

/// Synchronized state bridged between Android Kotlin `MainActivity` JNI callbacks
/// and the Rust `wolf-shell` event loop.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AndroidHostBridge {
    safe_area_insets: SafeAreaInsets,
    audio_focus_paused: bool,
    audio_focus_ducked: bool,
    pending_import_uri: Option<String>,
    pending_export_uri: Option<String>,
    pending_saf_import: Option<SafImportResult>,
    pending_saf_export: Option<SafExportResult>,
}

impl AndroidHostBridge {
    /// Updates the current physical-pixel safe-area insets.
    pub fn set_safe_area_insets(&mut self, insets: SafeAreaInsets) {
        self.safe_area_insets = insets;
    }

    /// Returns the latest physical-pixel safe-area insets.
    #[must_use]
    pub const fn safe_area_insets(&self) -> SafeAreaInsets {
        self.safe_area_insets
    }

    /// Updates whether Android audio focus or `ACTION_AUDIO_BECOMING_NOISY` paused playback.
    pub fn set_audio_focus_paused(&mut self, paused: bool) {
        self.audio_focus_paused = paused;
        if paused {
            self.audio_focus_ducked = false;
        }
    }

    /// Returns `true` when Android audio focus currently requires playback to pause.
    #[must_use]
    pub const fn is_audio_focus_paused(&self) -> bool {
        self.audio_focus_paused
    }

    /// Updates both pause and transient-duck flags from `MainActivity.nativeOnAudioFocusChanged`.
    pub fn set_audio_focus(&mut self, paused: bool, ducked: bool) {
        self.audio_focus_paused = paused;
        self.audio_focus_ducked = ducked;
    }

    /// Returns `true` when Android audio focus requests transient volume ducking.
    #[must_use]
    pub const fn is_audio_focus_ducked(&self) -> bool {
        self.audio_focus_ducked
    }

    /// Queues a picked SAF import URI (replacing any unconsumed previous URI).
    pub fn push_import_uri(&mut self, uri: impl Into<String>) {
        self.pending_import_uri = Some(uri.into());
    }

    /// Consumes the pending SAF import URI, if any.
    #[must_use]
    pub fn take_import_uri(&mut self) -> Option<String> {
        self.pending_import_uri.take()
    }

    /// Queues a picked SAF export URI (replacing any unconsumed previous URI).
    pub fn push_export_uri(&mut self, uri: impl Into<String>) {
        self.pending_export_uri = Some(uri.into());
    }

    /// Consumes the pending SAF export URI, if any.
    #[must_use]
    pub fn take_export_uri(&mut self) -> Option<String> {
        self.pending_export_uri.take()
    }

    /// Queues a SAF import result delivered by `MainActivity.nativeOnSafImportResult`.
    pub fn push_saf_import(&mut self, result: SafImportResult) {
        self.pending_saf_import = Some(result);
    }

    /// Consumes the pending SAF import result, if any.
    #[must_use]
    pub fn take_saf_import(&mut self) -> Option<SafImportResult> {
        self.pending_saf_import.take()
    }

    /// Queues a SAF export result delivered by `MainActivity.nativeOnSafExportResult`.
    pub fn push_saf_export(&mut self, result: SafExportResult) {
        self.pending_saf_export = Some(result);
    }

    /// Consumes the pending SAF export result, if any.
    #[must_use]
    pub fn take_saf_export(&mut self) -> Option<SafExportResult> {
        self.pending_saf_export.take()
    }
}

static HOST_BRIDGE: OnceLock<Mutex<AndroidHostBridge>> = OnceLock::new();

/// Returns the process-wide [`AndroidHostBridge`] singleton shared across JNI callbacks
/// and the native main loop.
#[must_use]
pub fn host_bridge() -> &'static Mutex<AndroidHostBridge> {
    HOST_BRIDGE.get_or_init(|| Mutex::new(AndroidHostBridge::default()))
}

/// Builds [`LaunchOptions`] wired to Android private storage (`Context.getFilesDir()`).
///
/// Leaves `idle_throttle = None` so [`crate::cli::resolve_idle_throttle`] applies the
/// mobile default (`true` when `touch_mode = true`) while still honoring `frontend.cfg`
/// and `WOLF_IDLE_THROTTLE`.
#[must_use]
pub fn android_launch_options(paths: &AndroidUserPaths) -> LaunchOptions {
    LaunchOptions {
        data_root: Some(paths.data_dir.clone()),
        save_dir: Some(paths.save_dir.clone()),
        config_dir: Some(paths.files_dir.clone()),
        touch_mode: true,
        idle_throttle: None,
        ..LaunchOptions::default()
    }
}

/// Parses a newline-separated Android staging manifest (`Data/staging_manifest.txt`).
///
/// - Strips an optional leading UTF-8 BOM and handles both LF and CRLF line endings.
/// - Ignores blank lines and `#` comments.
/// - Accepts either `<rel_path>` or `<rel_path>\t<size_bytes>`.
/// - Rejects invalid or traversal paths via [`validate_staging_rel_path`].
/// - Deduplicates repeated entries while preserving manifest order.
/// - Marks any `Save/*` entry with `preserve_if_exists = true` so upgrades over `v0.1.5`
///   never overwrite player saves.
#[must_use]
pub fn parse_staging_manifest_text(text: &str) -> Vec<StagingEntry> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut seen = HashSet::new();
    let mut entries = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (rel_path, size_bytes) = match line.split_once('\t') {
            Some((path_part, size_part)) => {
                let p = path_part.trim();
                let s = size_part.trim().parse::<u64>().unwrap_or(0);
                (p, s)
            }
            None => (line, 0),
        };
        if validate_staging_rel_path(rel_path).is_err() {
            continue;
        }
        if !seen.insert(rel_path.to_owned()) {
            continue;
        }
        entries.push(StagingEntry {
            rel_path: rel_path.to_owned(),
            size_bytes,
            preserve_if_exists: is_save_rel_path(rel_path),
        });
    }

    entries
}

/// Android-specific `GameActivity` entrypoint, `AAssetManager` staging source,
/// zero-copy `media.pak` loader, and `MainActivity` JNI exports.
#[cfg(target_os = "android")]
pub mod platform {
    use std::ffi::CString;
    use std::fs::File;
    use std::io::Read;
    use std::sync::{Arc, PoisonError};

    use android_activity::AndroidApp;
    use jni::errors::LogErrorAndDefault;
    use jni::objects::{JByteArray, JObject, JString};
    use jni::refs::Reference;
    use jni::sys::{jboolean, jint, jobject};
    use jni::{jni_sig, jni_str, EnvUnowned, JValue, JavaVM};

    use crate::android_staging::{
        is_save_rel_path, validate_staging_rel_path, AndroidUserPaths, OffsetReadPackSource,
        StagingAssetSource, StagingEntry, StagingPlan,
    };

    use super::{
        android_launch_options, host_bridge, parse_staging_manifest_text, SafExportResult,
        SafImportResult, SafeAreaInsets, APK_DATA_PREFIX, APK_MEDIA_PAK_ALT_ASSET_PATH,
        APK_MEDIA_PAK_ASSET_PATH, DEFAULT_STAGING_STAMP, FALLBACK_CORE_ASSET_PATHS,
        STAGING_MANIFEST_ASSET_PATH, STAGING_STAMP_ASSET_PATH,
    };

    /// [`StagingAssetSource`] backed by Android's `AAssetManager` via [`AndroidApp`].
    #[derive(Clone, Debug)]
    pub struct ApkAssetSource {
        app: AndroidApp,
    }

    impl ApkAssetSource {
        /// Creates a new APK asset source wrapping `app`.
        #[must_use]
        pub fn new(app: AndroidApp) -> Self {
            Self { app }
        }

        fn open_asset(&self, asset_path: &str) -> Result<Option<ndk::asset::Asset>, String> {
            let c_path = CString::new(asset_path).map_err(|err| {
                format!("APK asset path contains NUL byte ({asset_path:?}): {err}")
            })?;
            Ok(self.app.asset_manager().open(&c_path))
        }

        fn data_asset_path(rel_path: &str) -> Result<String, String> {
            let _ = validate_staging_rel_path(rel_path)?;
            Ok(format!("{APK_DATA_PREFIX}/{rel_path}"))
        }
    }

    impl StagingAssetSource for ApkAssetSource {
        fn list_entries(&self) -> Result<Vec<StagingEntry>, String> {
            if let Some(mut manifest_asset) = self.open_asset(STAGING_MANIFEST_ASSET_PATH)? {
                let mut raw = String::new();
                manifest_asset.read_to_string(&mut raw).map_err(|err| {
                    format!("failed to read {STAGING_MANIFEST_ASSET_PATH:?} from APK: {err}")
                })?;
                let mut entries = parse_staging_manifest_text(&raw);
                for entry in &mut entries {
                    if entry.size_bytes == 0 {
                        let asset_path = Self::data_asset_path(&entry.rel_path)?;
                        if let Some(asset) = self.open_asset(&asset_path)? {
                            entry.size_bytes = u64::try_from(asset.length()).unwrap_or(0);
                        }
                    }
                }
                return Ok(entries);
            }

            let mut entries = Vec::new();
            for &rel in FALLBACK_CORE_ASSET_PATHS {
                let asset_path = Self::data_asset_path(rel)?;
                if let Some(asset) = self.open_asset(&asset_path)? {
                    entries.push(StagingEntry {
                        rel_path: rel.to_owned(),
                        size_bytes: u64::try_from(asset.length()).unwrap_or(0),
                        preserve_if_exists: is_save_rel_path(rel),
                    });
                }
            }
            Ok(entries)
        }

        fn read_entry(&self, rel_path: &str) -> Result<Vec<u8>, String> {
            let asset_path = Self::data_asset_path(rel_path)?;
            let mut asset = self
                .open_asset(&asset_path)?
                .ok_or_else(|| format!("APK asset not found: {asset_path}"))?;
            let mut buf = Vec::with_capacity(asset.length());
            asset
                .read_to_end(&mut buf)
                .map_err(|err| format!("failed to read APK asset {asset_path:?}: {err}"))?;
            Ok(buf)
        }
    }

    /// Opens an uncompressed `media.pak` stored inside the APK as a zero-copy
    /// [`OffsetReadPackSource<File>`] via `AAsset_openFileDescriptor64`.
    ///
    /// Probes `Data/media.pak` first and falls back to top-level `media.pak`.
    /// Returns `None` if no uncompressed `media.pak` is bundled.
    #[must_use]
    pub fn open_apk_media_pak(app: &AndroidApp) -> Option<OffsetReadPackSource<File>> {
        let assets = app.asset_manager();
        for candidate in [APK_MEDIA_PAK_ASSET_PATH, APK_MEDIA_PAK_ALT_ASSET_PATH] {
            let Ok(c_path) = CString::new(candidate) else {
                continue;
            };
            let Some(asset) = assets.open(&c_path) else {
                continue;
            };
            let Ok(ofd) = asset.open_file_descriptor() else {
                continue;
            };
            let file = File::from(ofd.fd);
            let offset = u64::try_from(ofd.offset).ok()?;
            let size = u64::try_from(ofd.size).ok()?;
            if let Ok(source) = OffsetReadPackSource::checked(file, offset, size) {
                return Some(source);
            }
        }
        None
    }

    /// Named zero-copy audio [`wolf_format::media_pack::PackSource`] passed to `AudioBridge`.
    pub type AudioPackSource = (String, Box<dyn wolf_format::media_pack::PackSource + Send>);

    /// Opens both the visual [`wolf_format::media_pack::MediaPack`] and an independent
    /// audio [`wolf_format::media_pack::PackSource`] pointing at the uncompressed
    /// `media.pak` entry inside the APK via separate `AAsset_openFileDescriptor64` handles.
    #[must_use]
    pub fn open_apk_media_and_audio(
        app: &AndroidApp,
    ) -> (
        Option<wolf_format::media_pack::MediaPack>,
        Option<AudioPackSource>,
    ) {
        let media_pack = open_apk_media_pak(app).and_then(|src| {
            match wolf_format::media_pack::MediaPack::open_source("apk://media.pak", Box::new(src))
            {
                Ok(pack) => Some(pack),
                Err(err) => {
                    eprintln!("[wolf-shell] failed to open zero-copy APK media.pak: {err}");
                    None
                }
            }
        });
        let audio_pack_source = open_apk_media_pak(app).map(|src| {
            let boxed: Box<dyn wolf_format::media_pack::PackSource + Send> = Box::new(src);
            ("apk://media.pak".to_owned(), boxed)
        });
        (media_pack, audio_pack_source)
    }

    /// Invokes `MainActivity.launchImportSavePicker(null)` via JNI so the user can pick
    /// a `.zip` or `.sav` file through Android's Storage Access Framework.
    #[allow(unsafe_code)]
    pub fn call_launch_import_save_picker(app: &AndroidApp) -> Result<(), String> {
        let vm_ptr = app.vm_as_ptr().cast::<jni::sys::JavaVM>();
        let activity_ptr = app.activity_as_ptr() as jobject;
        if vm_ptr.is_null() || activity_ptr.is_null() {
            return Err("Android JavaVM or Activity pointer is null".to_owned());
        }
        // SAFETY: `AndroidApp::vm_as_ptr()` returns the live process-wide `JavaVM*`
        // owned by Android's `GameActivity` for the lifetime of the native process.
        let vm = unsafe { JavaVM::from_raw(vm_ptr) };
        vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            // SAFETY: `AndroidApp::activity_as_ptr()` is a valid global `jobject`
            // reference to `MainActivity` owned by `GameActivity`; `JObject` is a
            // transparent non-owning wrapper with no `Drop` side effects.
            let activity = unsafe { JObject::from_raw(env, activity_ptr) };
            let null_mimes = JObject::null();
            env.call_method(
                &activity,
                jni_str!("launchImportSavePicker"),
                jni_sig!("([Ljava/lang/String;)V"),
                &[JValue::Object(&null_mimes)],
            )?;
            Ok(())
        })
        .map_err(|err| format!("JNI launchImportSavePicker failed: {err}"))
    }

    /// Invokes `MainActivity.launchExportSavePicker(suggestedName, payload)` via JNI
    /// so Android's Storage Access Framework writes the exported save archive.
    #[allow(unsafe_code)]
    pub fn call_launch_export_save_picker(
        app: &AndroidApp,
        suggested_name: &str,
        payload: &[u8],
    ) -> Result<(), String> {
        let vm_ptr = app.vm_as_ptr().cast::<jni::sys::JavaVM>();
        let activity_ptr = app.activity_as_ptr() as jobject;
        if vm_ptr.is_null() || activity_ptr.is_null() {
            return Err("Android JavaVM or Activity pointer is null".to_owned());
        }
        // SAFETY: `AndroidApp::vm_as_ptr()` returns the live process-wide `JavaVM*`
        // owned by Android's `GameActivity` for the lifetime of the native process.
        let vm = unsafe { JavaVM::from_raw(vm_ptr) };
        vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            // SAFETY: `AndroidApp::activity_as_ptr()` is a valid global `jobject`
            // reference to `MainActivity` owned by `GameActivity`; `JObject` is a
            // transparent non-owning wrapper with no `Drop` side effects.
            let activity = unsafe { JObject::from_raw(env, activity_ptr) };
            let j_name = env.new_string(suggested_name)?;
            let j_payload = env.byte_array_from_slice(payload)?;
            env.call_method(
                &activity,
                jni_str!("launchExportSavePicker"),
                jni_sig!("(Ljava/lang/String;[B)V"),
                &[JValue::Object(&j_name), JValue::Object(&j_payload)],
            )?;
            Ok(())
        })
        .map_err(|err| format!("JNI launchExportSavePicker failed: {err}"))
    }

    fn resolve_apk_staging_stamp(app: &AndroidApp) -> String {
        let Ok(c_path) = CString::new(STAGING_STAMP_ASSET_PATH) else {
            return DEFAULT_STAGING_STAMP.to_owned();
        };
        let Some(mut asset) = app.asset_manager().open(&c_path) else {
            return DEFAULT_STAGING_STAMP.to_owned();
        };
        let mut text = String::new();
        if asset.read_to_string(&mut text).is_ok() {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        DEFAULT_STAGING_STAMP.to_owned()
    }

    /// Android `GameActivity` native entrypoint called by `android-activity`.
    ///
    /// Uses the default `"Rust"` ABI because `android-activity` declares
    /// `extern "Rust" { pub fn android_main(app: AndroidApp); }` and [`AndroidApp`]
    /// is a non-`#[repr(C)]` Rust type.
    #[no_mangle]
    #[allow(unsafe_code)]
    pub fn android_main(app: AndroidApp) {
        let Some(files_dir) = app.internal_data_path() else {
            eprintln!("[wolf-shell] AndroidApp::internal_data_path() returned None");
            return;
        };

        let paths = AndroidUserPaths::from_files_dir(files_dir);
        let stamp = resolve_apk_staging_stamp(&app);
        let source = Arc::new(ApkAssetSource::new(app.clone()));
        let plan = StagingPlan::new(paths.clone(), stamp, source);
        let opts = android_launch_options(&paths);

        if !plan.needs_staging() {
            let (media_pack, audio_pack_source) = open_apk_media_and_audio(&app);
            if let Err(err) = crate::app::run_android_with_media_and_audio(
                app,
                opts,
                media_pack,
                audio_pack_source,
            ) {
                eprintln!("[wolf-shell] Android event loop exited with error: {err}");
            }
            return;
        }

        let worker = plan.start();
        if let Err(err) = crate::app::run_android_with_staging(app, opts, worker) {
            eprintln!("[wolf-shell] Android staging event loop exited with error: {err}");
        }
    }

    /// JNI hook matching `MainActivity.nativeOnSafeAreaChanged(left, top, right, bottom)`.
    #[no_mangle]
    #[allow(unsafe_code, non_snake_case)]
    pub extern "system" fn Java_com_inusuku_imoutolife_MainActivity_nativeOnSafeAreaChanged<
        'local,
    >(
        mut unowned_env: EnvUnowned<'local>,
        _this: JObject<'local>,
        left: jint,
        top: jint,
        right: jint,
        bottom: jint,
    ) {
        unowned_env
            .with_env(|_env| -> jni::errors::Result<()> {
                let mut bridge = host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                bridge.set_safe_area_insets(SafeAreaInsets {
                    left,
                    top,
                    right,
                    bottom,
                });
                Ok(())
            })
            .resolve::<LogErrorAndDefault>()
    }

    /// JNI hook matching `MainActivity.nativeOnAudioFocusChanged(paused, ducked)`.
    #[no_mangle]
    #[allow(unsafe_code, non_snake_case)]
    pub extern "system" fn Java_com_inusuku_imoutolife_MainActivity_nativeOnAudioFocusChanged<
        'local,
    >(
        mut unowned_env: EnvUnowned<'local>,
        _this: JObject<'local>,
        paused: jboolean,
        ducked: jboolean,
    ) {
        unowned_env
            .with_env(|_env| -> jni::errors::Result<()> {
                let mut bridge = host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                bridge.set_audio_focus(paused, ducked);
                Ok(())
            })
            .resolve::<LogErrorAndDefault>()
    }

    /// JNI hook matching `MainActivity.nativeOnSafImportResult(displayName, payload, error)`.
    #[no_mangle]
    #[allow(unsafe_code, non_snake_case)]
    pub extern "system" fn Java_com_inusuku_imoutolife_MainActivity_nativeOnSafImportResult<
        'local,
    >(
        mut unowned_env: EnvUnowned<'local>,
        _this: JObject<'local>,
        display_name: JString<'local>,
        payload: JByteArray<'local>,
        error: JString<'local>,
    ) {
        unowned_env
            .with_env(|env| -> jni::errors::Result<()> {
                let display_name = if display_name.is_null() {
                    String::new()
                } else {
                    display_name.try_to_string(env)?
                };
                let payload = if payload.is_null() {
                    None
                } else {
                    Some(env.convert_byte_array(&payload)?)
                };
                let error = if error.is_null() {
                    None
                } else {
                    Some(error.try_to_string(env)?)
                };
                let mut bridge = host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                bridge.push_saf_import(SafImportResult {
                    display_name,
                    payload,
                    error,
                });
                Ok(())
            })
            .resolve::<LogErrorAndDefault>()
    }

    /// JNI hook matching `MainActivity.nativeOnSafExportResult(success, error)`.
    #[no_mangle]
    #[allow(unsafe_code, non_snake_case)]
    pub extern "system" fn Java_com_inusuku_imoutolife_MainActivity_nativeOnSafExportResult<
        'local,
    >(
        mut unowned_env: EnvUnowned<'local>,
        _this: JObject<'local>,
        success: jboolean,
        error: JString<'local>,
    ) {
        unowned_env
            .with_env(|env| -> jni::errors::Result<()> {
                let error = if error.is_null() {
                    None
                } else {
                    Some(error.try_to_string(env)?)
                };
                let mut bridge = host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                bridge.push_saf_export(SafExportResult { success, error });
                Ok(())
            })
            .resolve::<LogErrorAndDefault>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{resolve_idle_throttle, EntryMode};
    use std::path::PathBuf;

    #[test]
    fn host_bridge_safe_area_and_audio_focus_roundtrip() {
        let mut bridge = AndroidHostBridge::default();
        assert_eq!(bridge.safe_area_insets(), SafeAreaInsets::default());
        assert!(!bridge.is_audio_focus_paused());
        assert!(!bridge.is_audio_focus_ducked());

        let insets = SafeAreaInsets {
            left: 88,
            top: 24,
            right: 44,
            bottom: 32,
        };
        bridge.set_safe_area_insets(insets);
        assert_eq!(bridge.safe_area_insets(), insets);

        bridge.set_audio_focus(false, true);
        assert!(!bridge.is_audio_focus_paused());
        assert!(bridge.is_audio_focus_ducked());

        bridge.set_audio_focus_paused(true);
        assert!(bridge.is_audio_focus_paused());
        assert!(!bridge.is_audio_focus_ducked());

        bridge.set_audio_focus_paused(false);
        assert!(!bridge.is_audio_focus_paused());
    }

    #[test]
    fn host_bridge_uri_and_saf_queues_are_take_once() {
        let mut bridge = AndroidHostBridge::default();
        assert_eq!(bridge.take_import_uri(), None);
        assert_eq!(bridge.take_export_uri(), None);
        assert_eq!(bridge.take_saf_import(), None);
        assert_eq!(bridge.take_saf_export(), None);

        bridge.push_import_uri("content://com.android.providers/document/1");
        bridge.push_import_uri("content://com.android.providers/document/2");
        assert_eq!(
            bridge.take_import_uri().as_deref(),
            Some("content://com.android.providers/document/2")
        );
        assert_eq!(bridge.take_import_uri(), None);

        bridge.push_export_uri("content://com.android.providers/document/export.zip");
        assert_eq!(
            bridge.take_export_uri().as_deref(),
            Some("content://com.android.providers/document/export.zip")
        );
        assert_eq!(bridge.take_export_uri(), None);

        let import_res = SafImportResult {
            display_name: "SaveData01.sav".to_owned(),
            payload: Some(vec![0x57, 0x4F, 0x4C, 0x46]),
            error: None,
        };
        bridge.push_saf_import(import_res.clone());
        assert_eq!(bridge.take_saf_import(), Some(import_res));
        assert_eq!(bridge.take_saf_import(), None);

        let export_res = SafExportResult {
            success: true,
            error: None,
        };
        bridge.push_saf_export(export_res.clone());
        assert_eq!(bridge.take_saf_export(), Some(export_res));
        assert_eq!(bridge.take_saf_export(), None);
    }

    #[test]
    fn global_host_bridge_singleton_is_shared_across_calls() {
        let bridge_a = host_bridge();
        let bridge_b = host_bridge();
        assert!(std::ptr::eq(bridge_a, bridge_b));

        let insets = SafeAreaInsets {
            left: 16,
            top: 8,
            right: 16,
            bottom: 12,
        };
        {
            let mut guard = bridge_a.lock().expect("lock host bridge");
            guard.set_safe_area_insets(insets);
            guard.set_audio_focus_paused(true);
            guard.push_import_uri("content://test/import.zip");
        }
        {
            let mut guard = bridge_b.lock().expect("lock host bridge");
            assert_eq!(guard.safe_area_insets(), insets);
            assert!(guard.is_audio_focus_paused());
            assert_eq!(
                guard.take_import_uri().as_deref(),
                Some("content://test/import.zip")
            );
            // Reset shared singleton to default state.
            *guard = AndroidHostBridge::default();
        }
    }

    #[test]
    fn android_launch_options_maps_private_dirs_and_mobile_defaults() {
        let paths = AndroidUserPaths::from_files_dir("/data/user/0/com.inusuku.imoutolife/files");
        let opts = android_launch_options(&paths);

        assert_eq!(
            opts.data_root,
            Some(PathBuf::from(
                "/data/user/0/com.inusuku.imoutolife/files/data"
            ))
        );
        assert_eq!(
            opts.save_dir,
            Some(PathBuf::from(
                "/data/user/0/com.inusuku.imoutolife/files/Save"
            ))
        );
        assert_eq!(
            opts.config_dir,
            Some(PathBuf::from("/data/user/0/com.inusuku.imoutolife/files"))
        );
        assert!(opts.touch_mode);
        assert_eq!(opts.idle_throttle, None);
        assert_eq!(opts.entry, EntryMode::Boot);
        assert!(!opts.no_audio);
        assert!(!opts.fullscreen);
        assert_eq!(opts.frames, None);

        // Verify mobile default idle throttling resolves to true when unoverridden.
        assert!(resolve_idle_throttle(
            opts.idle_throttle,
            None,
            None,
            opts.touch_mode
        ));
    }

    #[test]
    fn parse_staging_manifest_ignores_comments_blanks_invalid_paths_and_marks_saves() {
        let manifest = "\u{FEFF}# Generated Android staging manifest\r\n\
            \r\n\
            BasicData/Game.dat\r\n\
              # indented comment\n\
            BasicData/CommonEvent.dat\t2227358\n\
            BasicData/Game.dat\n\
            Lolita.ttf\t772332\n\
            Save/System.sav\t4096\r\n\
            save/SaveData01.sav\n\
            ../escape.dat\n\
            /leading/slash.dat\n\
            back\\slash.dat\n\
            drive:colon.dat\n\
            MapData/TitleMap.mps\tinvalid_size\n";

        let entries = parse_staging_manifest_text(manifest);
        assert_eq!(
            entries,
            vec![
                StagingEntry {
                    rel_path: "BasicData/Game.dat".to_owned(),
                    size_bytes: 0,
                    preserve_if_exists: false,
                },
                StagingEntry {
                    rel_path: "BasicData/CommonEvent.dat".to_owned(),
                    size_bytes: 2_227_358,
                    preserve_if_exists: false,
                },
                StagingEntry {
                    rel_path: "Lolita.ttf".to_owned(),
                    size_bytes: 772_332,
                    preserve_if_exists: false,
                },
                StagingEntry {
                    rel_path: "Save/System.sav".to_owned(),
                    size_bytes: 4096,
                    preserve_if_exists: true,
                },
                StagingEntry {
                    rel_path: "save/SaveData01.sav".to_owned(),
                    size_bytes: 0,
                    preserve_if_exists: true,
                },
                StagingEntry {
                    rel_path: "MapData/TitleMap.mps".to_owned(),
                    size_bytes: 0,
                    preserve_if_exists: false,
                },
            ]
        );
    }

    #[test]
    fn parse_staging_manifest_empty_or_comments_only_returns_empty() {
        assert!(parse_staging_manifest_text("").is_empty());
        assert!(parse_staging_manifest_text("  \n# only comment\r\n\t\n").is_empty());
    }
}
