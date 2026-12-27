//! Android `cdylib` entrypoint (`android_main`), `MainActivity` JNI callback bridge,
//! APK asset staging source, and zero-copy `media.pak` descriptor helper.
//!
//! Split into two layers so pure bridge, launch-option, and manifest parsing logic
//! compiles and unit-tests on every desktop host with zero `unsafe`, while Android-only
//! `GameActivity` / `AAssetManager` / JNI symbols live behind `#[cfg(target_os = "android")]`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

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

/// Maximum permitted byte size for Android SAF save imports and exports (64 MiB).
pub const MAX_SAF_TRANSFER_BYTES: usize = crate::save_transfer::MAX_SAF_TRANSFER_BYTES;

/// App-private staging filename written by Rust before launching the SAF export picker.
pub const SAF_EXPORT_STAGING_FILENAME: &str = "saf_export_pending.tmp";

/// App-private staging filename written by Kotlin when streaming a SAF import document.
pub const SAF_IMPORT_STAGING_FILENAME: &str = "saf_import_staging.tmp";

/// Current and legacy SAF staging temporary filenames swept on startup and shutdown.
pub const SAF_STAGING_CLEANUP_FILENAMES: &[&str] = &[
    SAF_IMPORT_STAGING_FILENAME,
    "saf_import_staging.tmp.part",
    SAF_EXPORT_STAGING_FILENAME,
    "saf_export_pending.tmp.tmp",
    "saf_export_pending.tmp.swap.tmp",
    "saf_export_pending.zip.tmp",
    ".saf_export_pending.zip",
    ".saf_export_pending.zip.tmp",
    ".saf_import_pending.zip",
    ".saf_import_pending.sav",
];

/// Removes residual SAF import/export staging temporary files from `dir`
/// (typically Android's `Context.getFilesDir()` / `config_dir`).
///
/// Returns the number of staging files deleted.
pub fn sweep_saf_staging_files(dir: &Path) -> usize {
    let mut removed = 0usize;
    for name in SAF_STAGING_CLEANUP_FILENAMES {
        let path = dir.join(name);
        if path.is_file() && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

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
    pub staged_path: Option<PathBuf>,
    pub error: Option<String>,
}

/// Result payload delivered by `MainActivity.nativeOnSafExportResult`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafExportResult {
    pub success: bool,
    pub error: Option<String>,
}

/// Effective audio playback policy derived from Android host lifecycle, audio focus,
/// and `ACTION_AUDIO_BECOMING_NOISY` signals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AndroidAudioState {
    /// Foreground, focus held, output route stable: playback allowed at full gain.
    #[default]
    Active,
    /// Transient duck requested (`AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK`).
    Ducked,
    /// Paused because audio focus was lost, delayed, or denied (`AUDIOFOCUS_REQUEST_FAILED`).
    PausedByFocus,
    /// Paused because audio output became noisy (headphone unplug / Bluetooth disconnect);
    /// recoverable in foreground via user interaction or next `onResume`.
    PausedByNoisy,
    /// Paused because `MainActivity.onPause()` ran (background, dialog, or SAF picker).
    PausedByLifecycle,
}

/// Synchronized state bridged between Android Kotlin `MainActivity` JNI callbacks
/// and the Rust `wolf-shell` event loop.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AndroidHostBridge {
    safe_area_insets: SafeAreaInsets,
    activity_paused: bool,
    audio_focus_paused: bool,
    audio_focus_ducked: bool,
    audio_noisy_paused: bool,
    pending_noisy_notice: bool,
    pending_import_uri: Option<String>,
    pending_export_uri: Option<String>,
    pending_saf_import: Option<SafImportResult>,
    pending_saf_export: Option<SafExportResult>,
    pending_back_presses: u32,
    pending_trim_memory_level: Option<i32>,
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

    /// Records `MainActivity.onPause()` (`paused = true`) or `onResume()` (`paused = false`).
    ///
    /// Returning to foreground (`true -> false`) clears a stale noisy-output pause so
    /// `onResume()` audio-focus negotiation can restore playback when focus is granted.
    pub fn set_activity_paused(&mut self, paused: bool) {
        if self.activity_paused && !paused {
            self.audio_noisy_paused = false;
            self.pending_noisy_notice = false;
        }
        self.activity_paused = paused;
        if paused {
            self.audio_focus_ducked = false;
        }
    }

    /// Returns `true` while `MainActivity` is paused (`onPause()` until next `onResume()`).
    #[must_use]
    pub const fn is_activity_paused(&self) -> bool {
        self.activity_paused
    }

    /// Updates whether Android audio focus currently requires playback to pause.
    pub fn set_audio_focus_paused(&mut self, paused: bool) {
        self.audio_focus_paused = paused;
        if paused {
            self.audio_focus_ducked = false;
        }
    }

    /// Returns `true` when Android audio focus specifically requires playback to pause.
    #[must_use]
    pub const fn is_audio_focus_paused(&self) -> bool {
        self.audio_focus_paused
    }

    /// Updates both pause and transient-duck flags from `MainActivity.nativeOnAudioFocusChanged`.
    ///
    /// Does not clear `audio_noisy_paused` so transient notification duck/gain cycles
    /// cannot unexpectedly resume speaker output after a headphone unplug.
    pub fn set_audio_focus(&mut self, paused: bool, ducked: bool) {
        self.audio_focus_paused = paused;
        self.audio_focus_ducked = !paused && ducked;
    }

    /// Records `AudioManager.ACTION_AUDIO_BECOMING_NOISY` (headphone unplug / BT disconnect).
    pub fn on_audio_becoming_noisy(&mut self) {
        self.audio_noisy_paused = true;
        self.audio_focus_ducked = false;
        self.pending_noisy_notice = true;
    }

    /// Explicitly sets or clears the noisy-output pause flag.
    pub fn set_audio_noisy_paused(&mut self, paused: bool) {
        if paused {
            self.on_audio_becoming_noisy();
        } else {
            self.audio_noisy_paused = false;
            self.pending_noisy_notice = false;
        }
    }

    /// Returns `true` while playback is paused due to `ACTION_AUDIO_BECOMING_NOISY`.
    #[must_use]
    pub const fn is_audio_noisy_paused(&self) -> bool {
        self.audio_noisy_paused
    }

    /// Clears a pending noisy-output pause and returns `true` if one was active.
    pub fn clear_noisy_pause(&mut self) -> bool {
        let was_noisy = self.audio_noisy_paused;
        self.audio_noisy_paused = false;
        self.pending_noisy_notice = false;
        was_noisy
    }

    /// Attempts to resume audio after `ACTION_AUDIO_BECOMING_NOISY` upon foreground user input.
    ///
    /// Clears `audio_noisy_paused` when active and returns `true` iff a noisy pause was cleared
    /// and no other host pause reason (activity lifecycle or audio focus) remains active.
    pub fn request_resume_after_noisy(&mut self) -> bool {
        if !self.audio_noisy_paused {
            return false;
        }
        self.audio_noisy_paused = false;
        self.pending_noisy_notice = false;
        !self.should_pause_audio()
    }

    /// Consumes the one-shot notification flag raised by `on_audio_becoming_noisy()`.
    #[must_use]
    pub fn take_noisy_pause_notice(&mut self) -> bool {
        std::mem::replace(&mut self.pending_noisy_notice, false)
    }

    /// Returns `true` when any Android host reason (lifecycle pause, audio focus loss/denial,
    /// or becoming-noisy) requires audio playback to remain paused.
    #[must_use]
    pub const fn should_pause_audio(&self) -> bool {
        self.activity_paused || self.audio_focus_paused || self.audio_noisy_paused
    }

    /// Returns `true` when Android audio focus requests transient volume ducking and
    /// playback is not paused by any host reason.
    #[must_use]
    pub const fn is_audio_focus_ducked(&self) -> bool {
        self.audio_focus_ducked && !self.should_pause_audio()
    }

    /// Returns the unified Android audio state with deterministic priority:
    /// `PausedByLifecycle > PausedByFocus > PausedByNoisy > Ducked > Active`.
    #[must_use]
    pub const fn audio_state(&self) -> AndroidAudioState {
        if self.activity_paused {
            AndroidAudioState::PausedByLifecycle
        } else if self.audio_focus_paused {
            AndroidAudioState::PausedByFocus
        } else if self.audio_noisy_paused {
            AndroidAudioState::PausedByNoisy
        } else if self.audio_focus_ducked {
            AndroidAudioState::Ducked
        } else {
            AndroidAudioState::Active
        }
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

    /// Queues one back-press event delivered by `MainActivity.nativeOnBackPressed`.
    pub fn push_back_press(&mut self) {
        self.pending_back_presses = self.pending_back_presses.saturating_add(1);
    }

    /// Drains and returns the number of queued back-press events.
    #[must_use]
    pub fn take_back_presses(&mut self) -> u32 {
        std::mem::replace(&mut self.pending_back_presses, 0)
    }

    /// Records a memory-trim pressure level from `MainActivity.nativeOnTrimMemory`,
    /// retaining the highest (most severe) unconsumed level.
    pub fn push_trim_memory(&mut self, level: i32) {
        self.pending_trim_memory_level = Some(
            self.pending_trim_memory_level
                .map_or(level, |prev| prev.max(level)),
        );
    }

    /// Consumes the highest pending memory-trim pressure level, if any.
    #[must_use]
    pub fn take_trim_memory_level(&mut self) -> Option<i32> {
        self.pending_trim_memory_level.take()
    }
}

static HOST_BRIDGE: OnceLock<Mutex<AndroidHostBridge>> = OnceLock::new();

/// Returns the process-wide [`AndroidHostBridge`] singleton shared across JNI callbacks
/// and the native main loop.
#[must_use]
pub fn host_bridge() -> &'static Mutex<AndroidHostBridge> {
    HOST_BRIDGE.get_or_init(|| Mutex::new(AndroidHostBridge::default()))
}

static ANDROID_REFRESH_RATES_HZ: OnceLock<Mutex<Vec<f32>>> = OnceLock::new();
static ANDROID_TARGET_FPS_REQUEST: AtomicU32 = AtomicU32::new(0);

/// Adjacent refresh rates within 0.1 Hz merge into one bucket so nominal 59.94 Hz
/// and 60.0 Hz reports (0.06 Hz apart) collapse to their bucket average.
const REFRESH_RATE_MERGE_TOLERANCE_HZ: f32 = 0.1;

fn android_refresh_rates_cell() -> &'static Mutex<Vec<f32>> {
    ANDROID_REFRESH_RATES_HZ.get_or_init(|| Mutex::new(Vec::new()))
}

fn normalize_refresh_rates(mut values: Vec<f32>) -> Vec<f32> {
    values.retain(|rate| rate.is_finite());
    values.sort_by(|a, b| a.total_cmp(b));
    let mut out = Vec::with_capacity(values.len());
    let mut group_sum = 0.0f32;
    let mut group_count = 0usize;
    let mut group_anchor = 0.0f32;
    for rate in values {
        if group_count > 0 && (rate - group_anchor).abs() <= REFRESH_RATE_MERGE_TOLERANCE_HZ {
            group_sum += rate;
            group_count += 1;
            continue;
        }
        if group_count > 0 {
            out.push(group_sum / group_count as f32);
        }
        group_sum = rate;
        group_count = 1;
        group_anchor = rate;
    }
    if group_count > 0 {
        out.push(group_sum / group_count as f32);
    }
    out
}

/// Snapshot of supported refresh rates (Hz) reported by Android for the current
/// physical display resolution. Empty before the first report or on non-Android hosts.
#[must_use]
pub fn supported_refresh_rates_hz() -> Vec<f32> {
    android_refresh_rates_cell()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Normalizes and stores Android-supported refresh rates reported over JNI (or host tests).
#[doc(hidden)]
pub fn store_supported_refresh_rates_hz(rates: Vec<f32>) {
    let normalized = normalize_refresh_rates(rates);
    *android_refresh_rates_cell()
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = normalized;
}

/// Records the latest requested Android target frame rate (used to replay after
/// `Surface` recreation). Initial value is `0` (no request recorded).
pub fn record_android_target_fps_request(fps: u32) {
    ANDROID_TARGET_FPS_REQUEST.store(fps, Ordering::Relaxed);
}

/// Returns the last value passed to [`record_android_target_fps_request`] (`0` initially).
#[must_use]
pub fn last_android_target_fps_request() -> u32 {
    ANDROID_TARGET_FPS_REQUEST.load(Ordering::Relaxed)
}

/// Applies `fps` on Android via `MainActivity.applyTargetFrameRate` and records the
/// request so it can be replayed after a `Surface` rebuild.
#[cfg(target_os = "android")]
pub fn apply_android_target_fps(
    app: &android_activity::AndroidApp,
    fps: u32,
) -> Result<(), String> {
    record_android_target_fps_request(fps);
    platform::call_apply_target_frame_rate(app, fps as f32)
}

/// Filters `(width, height, refresh_rate_hz)` display modes to `width` x `height`,
/// drops non-finite or `<= 0` rates, sorts ascending, and merges adjacent rates within
/// 0.1 Hz (averaging each bucket so 59.94/60.0 nominal variants collapse together).
#[must_use]
pub fn filter_display_modes_for_refresh_rates(
    modes: &[(i32, i32, f32)],
    width: i32,
    height: i32,
) -> Vec<f32> {
    let matching: Vec<f32> = modes
        .iter()
        .filter_map(|&(w, h, rate)| {
            if w == width && h == height && rate.is_finite() && rate > 0.0 {
                Some(rate)
            } else {
                None
            }
        })
        .collect();
    normalize_refresh_rates(matching)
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
    use std::ffi::{c_char, c_int, CString};
    use std::fs::File;
    use std::io::Read;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, PoisonError};

    use android_activity::AndroidApp;
    use jni::errors::ErrorPolicy;
    use jni::objects::{JFloatArray, JObject, JString};
    use jni::sys::{jboolean, jint, jobject};
    use jni::{jni_sig, jni_str, Env, EnvUnowned, JValue, JavaVM};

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

    const ANDROID_LOG_ERROR: c_int = 6;
    const ANDROID_LOG_TAG: &[u8] = b"ImoutoLifeShell\0";

    #[link(name = "log")]
    extern "C" {
        fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }

    #[allow(unsafe_code)]
    fn android_log_error(msg: &str) {
        let sanitized = msg.replace('\0', " ");
        if let Ok(c_msg) = CString::new(sanitized) {
            // SAFETY: Both `ANDROID_LOG_TAG` and `c_msg` are valid NUL-terminated C strings.
            unsafe {
                __android_log_write(
                    ANDROID_LOG_ERROR,
                    ANDROID_LOG_TAG.as_ptr().cast::<c_char>(),
                    c_msg.as_ptr(),
                );
            }
        } else {
            eprintln!("[wolf-shell] {msg}");
        }
    }

    fn clear_pending_java_exception(env: &Env<'_>) {
        if env.exception_check() {
            env.exception_clear();
        }
    }

    /// JNI callback error policy that clears any pending Java exception before returning
    /// to Kotlin and emits diagnostics to Android logcat instead of letting uncaught
    /// exceptions crash the host activity.
    struct ClearExceptionAndLog;

    impl<T: Default, E: std::error::Error> ErrorPolicy<T, E> for ClearExceptionAndLog {
        type Captures<'unowned_env_local: 'native_method, 'native_method> = ();

        fn on_error<'unowned_env_local: 'native_method, 'native_method>(
            env: &mut Env<'unowned_env_local>,
            _cap: &mut Self::Captures<'unowned_env_local, 'native_method>,
            err: E,
        ) -> jni::errors::Result<T> {
            clear_pending_java_exception(env);
            android_log_error(&format!("JNI callback error: {err}"));
            Ok(T::default())
        }

        fn on_panic<'unowned_env_local: 'native_method, 'native_method>(
            env: &mut Env<'unowned_env_local>,
            _cap: &mut Self::Captures<'unowned_env_local, 'native_method>,
            payload: Box<dyn std::any::Any + Send + 'static>,
        ) -> jni::errors::Result<T> {
            clear_pending_java_exception(env);
            let msg = if let Some(s) = payload.downcast_ref::<&'static str>() {
                (*s).to_owned()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "non-string panic payload".to_owned()
            };
            android_log_error(&format!("JNI callback panic: {msg}"));
            Ok(T::default())
        }
    }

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
            let outcome = (|| -> jni::errors::Result<()> {
                // SAFETY: `AndroidApp::activity_as_ptr()` is a valid JNI global reference
                // owned by `GameActivity` for the lifetime of `app`. `Env::as_cast_raw`
                // borrows the raw reference without taking ownership or deleting it on drop.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_ptr)? };
                let null_mimes = JObject::null();
                env.call_method(
                    &*activity,
                    jni_str!("launchImportSavePicker"),
                    jni_sig!("([Ljava/lang/String;)V"),
                    &[JValue::Object(&null_mimes)],
                )?;
                Ok(())
            })();
            if let Err(err) = outcome {
                clear_pending_java_exception(env);
                android_log_error(&format!("JNI launchImportSavePicker failed: {err}"));
                return Err(err);
            }
            Ok(())
        })
        .map_err(|err| format!("JNI launchImportSavePicker failed: {err}"))
    }

    /// Invokes `MainActivity.launchExportSavePicker(suggestedName, stagedFilePath)` via JNI
    /// so Android's Storage Access Framework streams the staged save archive to the picked URI.
    #[allow(unsafe_code)]
    pub fn call_launch_export_save_picker(
        app: &AndroidApp,
        suggested_name: &str,
        staged_file_path: &Path,
    ) -> Result<(), String> {
        let staged_path_str = staged_file_path
            .to_str()
            .ok_or_else(|| "staged SAF export file path is not valid UTF-8".to_owned())?;
        let vm_ptr = app.vm_as_ptr().cast::<jni::sys::JavaVM>();
        let activity_ptr = app.activity_as_ptr() as jobject;
        if vm_ptr.is_null() || activity_ptr.is_null() {
            return Err("Android JavaVM or Activity pointer is null".to_owned());
        }
        // SAFETY: `AndroidApp::vm_as_ptr()` returns the live process-wide `JavaVM*`
        // owned by Android's `GameActivity` for the lifetime of the native process.
        let vm = unsafe { JavaVM::from_raw(vm_ptr) };
        vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            let outcome = (|| -> jni::errors::Result<()> {
                // SAFETY: `AndroidApp::activity_as_ptr()` is a valid JNI global reference
                // owned by `GameActivity` for the lifetime of `app`. `Env::as_cast_raw`
                // borrows the raw reference without taking ownership or deleting it on drop.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_ptr)? };
                let j_name = env.new_string(suggested_name)?;
                let j_staged_path = env.new_string(staged_path_str)?;
                env.call_method(
                    &*activity,
                    jni_str!("launchExportSavePicker"),
                    jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
                    &[JValue::Object(&j_name), JValue::Object(&j_staged_path)],
                )?;
                Ok(())
            })();
            if let Err(err) = outcome {
                clear_pending_java_exception(env);
                android_log_error(&format!("JNI launchExportSavePicker failed: {err}"));
                return Err(err);
            }
            Ok(())
        })
        .map_err(|err| format!("JNI launchExportSavePicker failed: {err}"))
    }

    /// Invokes `MainActivity.applyTargetFrameRate(fps)` via JNI on the Android UI thread.
    #[allow(unsafe_code)]
    pub fn call_apply_target_frame_rate(app: &AndroidApp, fps: f32) -> Result<(), String> {
        if !fps.is_finite() || fps <= 0.0 {
            return Err(format!("invalid target frame rate: {fps}"));
        }
        let vm_ptr = app.vm_as_ptr().cast::<jni::sys::JavaVM>();
        let activity_ptr = app.activity_as_ptr() as jobject;
        if vm_ptr.is_null() || activity_ptr.is_null() {
            return Err("Android JavaVM or Activity pointer is null".to_owned());
        }
        // SAFETY: `AndroidApp::vm_as_ptr()` returns the live process-wide `JavaVM*`
        // owned by Android's `GameActivity` for the lifetime of the native process.
        let vm = unsafe { JavaVM::from_raw(vm_ptr) };
        vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            let outcome = (|| -> jni::errors::Result<()> {
                // SAFETY: `AndroidApp::activity_as_ptr()` is a valid JNI global reference
                // owned by `GameActivity` for the lifetime of `app`. `Env::as_cast_raw`
                // borrows the raw reference without taking ownership or deleting it on drop.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_ptr)? };
                env.call_method(
                    &*activity,
                    jni_str!("applyTargetFrameRate"),
                    jni_sig!("(F)V"),
                    &[JValue::Float(fps)],
                )?;
                Ok(())
            })();
            if let Err(err) = outcome {
                clear_pending_java_exception(env);
                android_log_error(&format!("JNI applyTargetFrameRate failed: {err}"));
                return Err(err);
            }
            Ok(())
        })
        .map_err(|err| format!("JNI applyTargetFrameRate failed: {err}"))
    }

    /// Replays the most recent non-zero target frame rate request after `Surface` rebuild.
    pub fn apply_android_target_fps_stored(app: &AndroidApp) -> Result<(), String> {
        let fps = super::last_android_target_fps_request();
        if fps == 0 {
            return Ok(());
        }
        super::apply_android_target_fps(app, fps)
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
        let _ = super::sweep_saf_staging_files(&paths.files_dir);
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
            .resolve::<ClearExceptionAndLog>()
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
            .resolve::<ClearExceptionAndLog>()
    }

    /// JNI hook matching `MainActivity.nativeOnActivityLifecycleChanged(paused)`.
    #[no_mangle]
    #[allow(unsafe_code, non_snake_case)]
    pub extern "system" fn Java_com_inusuku_imoutolife_MainActivity_nativeOnActivityLifecycleChanged<
        'local,
    >(
        mut unowned_env: EnvUnowned<'local>,
        _this: JObject<'local>,
        paused: jboolean,
    ) {
        unowned_env
            .with_env(|_env| -> jni::errors::Result<()> {
                let mut bridge = host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                bridge.set_activity_paused(paused);
                Ok(())
            })
            .resolve::<ClearExceptionAndLog>()
    }

    /// JNI hook matching `MainActivity.nativeOnAudioBecomingNoisy()`.
    #[no_mangle]
    #[allow(unsafe_code, non_snake_case)]
    pub extern "system" fn Java_com_inusuku_imoutolife_MainActivity_nativeOnAudioBecomingNoisy<
        'local,
    >(
        mut unowned_env: EnvUnowned<'local>,
        _this: JObject<'local>,
    ) {
        unowned_env
            .with_env(|_env| -> jni::errors::Result<()> {
                let mut bridge = host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                bridge.on_audio_becoming_noisy();
                Ok(())
            })
            .resolve::<ClearExceptionAndLog>()
    }

    /// JNI hook matching `MainActivity.nativeOnBackPressed()`.
    #[no_mangle]
    #[allow(unsafe_code, non_snake_case)]
    pub extern "system" fn Java_com_inusuku_imoutolife_MainActivity_nativeOnBackPressed<'local>(
        mut unowned_env: EnvUnowned<'local>,
        _this: JObject<'local>,
    ) {
        unowned_env
            .with_env(|_env| -> jni::errors::Result<()> {
                let mut bridge = host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                bridge.push_back_press();
                Ok(())
            })
            .resolve::<ClearExceptionAndLog>()
    }

    /// JNI hook matching `MainActivity.nativeOnTrimMemory(level)`.
    #[no_mangle]
    #[allow(unsafe_code, non_snake_case)]
    pub extern "system" fn Java_com_inusuku_imoutolife_MainActivity_nativeOnTrimMemory<'local>(
        mut unowned_env: EnvUnowned<'local>,
        _this: JObject<'local>,
        level: jint,
    ) {
        unowned_env
            .with_env(|_env| -> jni::errors::Result<()> {
                let mut bridge = host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                bridge.push_trim_memory(level);
                Ok(())
            })
            .resolve::<ClearExceptionAndLog>()
    }

    /// JNI hook matching `MainActivity.nativeNotifySupportedRefreshRates(rates)`.
    #[no_mangle]
    #[allow(unsafe_code, non_snake_case)]
    pub extern "system" fn Java_com_inusuku_imoutolife_MainActivity_nativeNotifySupportedRefreshRates<
        'local,
    >(
        mut unowned_env: EnvUnowned<'local>,
        _this: JObject<'local>,
        rates: JFloatArray<'local>,
    ) {
        unowned_env
            .with_env(|env| -> jni::errors::Result<()> {
                if rates.is_null() {
                    super::store_supported_refresh_rates_hz(Vec::new());
                    return Ok(());
                }
                let len = rates.len(env)?;
                let mut buf = vec![0.0f32; len];
                if len > 0 {
                    rates.get_region(env, 0, &mut buf)?;
                }
                super::store_supported_refresh_rates_hz(buf);
                Ok(())
            })
            .resolve::<ClearExceptionAndLog>()
    }

    /// JNI hook matching `MainActivity.nativeOnSafImportResult(displayName, stagedPath, error)`.
    #[no_mangle]
    #[allow(unsafe_code, non_snake_case)]
    pub extern "system" fn Java_com_inusuku_imoutolife_MainActivity_nativeOnSafImportResult<
        'local,
    >(
        mut unowned_env: EnvUnowned<'local>,
        _this: JObject<'local>,
        display_name: JString<'local>,
        staged_path: JString<'local>,
        error: JString<'local>,
    ) {
        unowned_env
            .with_env(|env| -> jni::errors::Result<()> {
                let display_name = if display_name.is_null() {
                    String::new()
                } else {
                    match display_name.try_to_string(env) {
                        Ok(s) => s,
                        Err(err) => {
                            clear_pending_java_exception(env);
                            android_log_error(&format!(
                                "nativeOnSafImportResult displayName conversion failed: {err}"
                            ));
                            let mut bridge =
                                host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                            bridge.push_saf_import(SafImportResult {
                                display_name: String::new(),
                                staged_path: None,
                                error: Some(format!("jni_conversion_failed: {err}")),
                            });
                            return Ok(());
                        }
                    }
                };
                let staged_path = if staged_path.is_null() {
                    None
                } else {
                    match staged_path.try_to_string(env) {
                        Ok(s) if !s.is_empty() => Some(PathBuf::from(s)),
                        Ok(_) => None,
                        Err(err) => {
                            clear_pending_java_exception(env);
                            android_log_error(&format!(
                                "nativeOnSafImportResult stagedPath conversion failed: {err}"
                            ));
                            let mut bridge =
                                host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                            bridge.push_saf_import(SafImportResult {
                                display_name,
                                staged_path: None,
                                error: Some(format!("jni_conversion_failed: {err}")),
                            });
                            return Ok(());
                        }
                    }
                };
                let error = if error.is_null() {
                    None
                } else {
                    match error.try_to_string(env) {
                        Ok(s) => Some(s),
                        Err(err) => {
                            clear_pending_java_exception(env);
                            android_log_error(&format!(
                                "nativeOnSafImportResult error string conversion failed: {err}"
                            ));
                            Some(format!("jni_conversion_failed: {err}"))
                        }
                    }
                };
                let mut bridge = host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                bridge.push_saf_import(SafImportResult {
                    display_name,
                    staged_path,
                    error,
                });
                Ok(())
            })
            .resolve::<ClearExceptionAndLog>()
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
                let (success, error) = if error.is_null() {
                    (success, None)
                } else {
                    match error.try_to_string(env) {
                        Ok(s) => (success, Some(s)),
                        Err(err) => {
                            clear_pending_java_exception(env);
                            android_log_error(&format!(
                                "nativeOnSafExportResult error string conversion failed: {err}"
                            ));
                            (false, Some(format!("jni_conversion_failed: {err}")))
                        }
                    }
                };
                let mut bridge = host_bridge().lock().unwrap_or_else(PoisonError::into_inner);
                bridge.push_saf_export(SafExportResult { success, error });
                Ok(())
            })
            .resolve::<ClearExceptionAndLog>()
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
            staged_path: Some(PathBuf::from(
                "/data/user/0/com.inusuku.imoutolife/files/saf_import_staging.tmp",
            )),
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
    fn host_bridge_audio_lifecycle_focus_and_noisy_state_machine() {
        let mut bridge = AndroidHostBridge::default();
        assert_eq!(bridge.audio_state(), AndroidAudioState::Active);
        assert!(!bridge.should_pause_audio());
        assert!(!bridge.is_activity_paused());
        assert!(!bridge.is_audio_noisy_paused());
        assert!(!bridge.take_noisy_pause_notice());

        // 1. Headphone unplug (ACTION_AUDIO_BECOMING_NOISY) pauses without clobbering focus flag
        //    and emits a one-shot notice for the UI layer.
        bridge.on_audio_becoming_noisy();
        assert!(bridge.is_audio_noisy_paused());
        assert!(!bridge.is_audio_focus_paused());
        assert!(bridge.should_pause_audio());
        assert_eq!(bridge.audio_state(), AndroidAudioState::PausedByNoisy);
        assert!(bridge.take_noisy_pause_notice());
        assert!(!bridge.take_noisy_pause_notice());

        // Transient notification duck/gain must not unexpectedly resume speakers after unplug.
        bridge.set_audio_focus(false, true);
        assert!(bridge.should_pause_audio());
        assert!(!bridge.is_audio_focus_ducked());
        bridge.set_audio_focus(false, false);
        assert!(bridge.is_audio_noisy_paused());
        assert!(bridge.should_pause_audio());

        // Foreground user interaction clears noisy pause and allows immediate resume.
        assert!(bridge.request_resume_after_noisy());
        assert!(!bridge.is_audio_noisy_paused());
        assert!(!bridge.should_pause_audio());
        assert_eq!(bridge.audio_state(), AndroidAudioState::Active);
        // Repeated call when not noisy-paused returns false.
        assert!(!bridge.request_resume_after_noisy());

        // 2. If audio focus is also lost (e.g., phone call / AUDIOFOCUS_REQUEST_FAILED),
        //    clearing noisy pause must NOT unblock audio.
        bridge.on_audio_becoming_noisy();
        bridge.set_audio_focus(true, false);
        assert_eq!(bridge.audio_state(), AndroidAudioState::PausedByFocus);
        assert!(!bridge.request_resume_after_noisy());
        assert!(!bridge.is_audio_noisy_paused());
        assert!(bridge.is_audio_focus_paused());
        assert!(bridge.should_pause_audio());

        // Focus regained restores playback.
        bridge.set_audio_focus(false, false);
        assert!(!bridge.should_pause_audio());
        assert_eq!(bridge.audio_state(), AndroidAudioState::Active);

        // 3. Activity onPause() marks lifecycle paused and suppresses ducking.
        bridge.set_audio_focus(false, true);
        assert_eq!(bridge.audio_state(), AndroidAudioState::Ducked);
        bridge.set_activity_paused(true);
        assert!(bridge.is_activity_paused());
        assert!(bridge.should_pause_audio());
        assert!(!bridge.is_audio_focus_ducked());
        assert_eq!(bridge.audio_state(), AndroidAudioState::PausedByLifecycle);

        // Activity onResume() with AUDIOFOCUS_REQUEST_FAILED keeps audio paused by focus.
        bridge.on_audio_becoming_noisy();
        bridge.set_audio_focus(true, false);
        bridge.set_activity_paused(false);
        assert!(!bridge.is_activity_paused());
        assert!(!bridge.is_audio_noisy_paused());
        assert!(bridge.is_audio_focus_paused());
        assert!(bridge.should_pause_audio());
        assert_eq!(bridge.audio_state(), AndroidAudioState::PausedByFocus);

        // clear_noisy_pause reports previous state accurately.
        assert!(!bridge.clear_noisy_pause());
        bridge.set_audio_noisy_paused(true);
        assert!(bridge.clear_noisy_pause());
        assert!(!bridge.is_audio_noisy_paused());
    }

    #[test]
    fn parse_staging_manifest_empty_or_comments_only_returns_empty() {
        assert!(parse_staging_manifest_text("").is_empty());
        assert!(parse_staging_manifest_text("  \n# only comment\r\n\t\n").is_empty());
    }

    #[test]
    fn sweep_saf_staging_files_removes_current_and_legacy_temps_only() {
        let dir = std::env::temp_dir().join(format!(
            "wolf_shell_android_entry_sweep_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        for name in [
            SAF_IMPORT_STAGING_FILENAME,
            "saf_import_staging.tmp.part",
            SAF_EXPORT_STAGING_FILENAME,
            "saf_export_pending.zip.tmp",
            ".saf_export_pending.zip",
            ".saf_export_pending.zip.tmp",
            ".saf_import_pending.zip",
            ".saf_import_pending.sav",
        ] {
            std::fs::write(dir.join(name), b"residual").expect("write residual temp");
        }
        let keep = dir.join("frontend.cfg");
        std::fs::write(&keep, b"keep=1").expect("write config");

        let removed = sweep_saf_staging_files(&dir);
        assert_eq!(removed, 8);
        assert!(keep.is_file(), "non-staging files must be preserved");
        for name in SAF_STAGING_CLEANUP_FILENAMES {
            assert!(
                !dir.join(name).exists(),
                "staging temp {name} must be swept"
            );
        }
        assert_eq!(sweep_saf_staging_files(&dir), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_bridge_queues_back_presses_and_merges_max_trim_memory_level() {
        let mut bridge = AndroidHostBridge::default();
        assert_eq!(bridge.take_back_presses(), 0);
        bridge.push_back_press();
        bridge.push_back_press();
        assert_eq!(bridge.take_back_presses(), 2);
        assert_eq!(bridge.take_back_presses(), 0);

        assert_eq!(bridge.take_trim_memory_level(), None);
        bridge.push_trim_memory(10); // TRIM_MEMORY_RUNNING_LOW
        bridge.push_trim_memory(60); // TRIM_MEMORY_MODERATE
        bridge.push_trim_memory(20); // TRIM_MEMORY_UI_HIDDEN (lower than 60)
        assert_eq!(bridge.take_trim_memory_level(), Some(60));
        assert_eq!(bridge.take_trim_memory_level(), None);
    }

    #[test]
    fn filter_display_modes_filters_resolution_dedups_and_sorts() {
        let modes = [
            (1080, 2400, 120.0),
            (1080, 2400, 60.0),
            (1080, 2400, 90.0),
            (1080, 2400, 59.94),
            (1080, 2400, 120.0),
            (1080, 2400, f32::NAN),
            (1080, 2400, f32::INFINITY),
            (1080, 2400, 0.0),
            (1080, 2400, -60.0),
            (1440, 3120, 144.0),
            (2400, 1080, 240.0),
        ];
        let rates = filter_display_modes_for_refresh_rates(&modes, 1080, 2400);
        assert_eq!(rates.len(), 3);
        assert!(
            (rates[0] - 59.97).abs() < 0.01,
            "unexpected merged 60 Hz bucket: {rates:?}"
        );
        assert_eq!(rates[1], 90.0);
        assert_eq!(rates[2], 120.0);

        let only_60_120 = [(2400, 1080, 60.0), (2400, 1080, 120.0), (1080, 2400, 90.0)];
        assert_eq!(
            filter_display_modes_for_refresh_rates(&only_60_120, 2400, 1080),
            vec![60.0, 120.0]
        );
        assert!(filter_display_modes_for_refresh_rates(&modes, 999, 999).is_empty());
        assert!(filter_display_modes_for_refresh_rates(&[], 1080, 2400).is_empty());
    }

    #[test]
    fn android_refresh_rate_and_target_fps_globals_roundtrip() {
        store_supported_refresh_rates_hz(Vec::new());
        assert_eq!(supported_refresh_rates_hz(), Vec::<f32>::new());

        store_supported_refresh_rates_hz(vec![
            120.0,
            59.94,
            60.0,
            60.0,
            90.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ]);
        let snapshot = supported_refresh_rates_hz();
        assert_eq!(snapshot.len(), 3);
        assert!((snapshot[0] - 59.97).abs() < 0.01);
        assert_eq!(snapshot[1], 90.0);
        assert_eq!(snapshot[2], 120.0);

        store_supported_refresh_rates_hz(Vec::new());
        assert!(supported_refresh_rates_hz().is_empty());

        let previous_fps = last_android_target_fps_request();
        record_android_target_fps_request(120);
        assert_eq!(last_android_target_fps_request(), 120);
        record_android_target_fps_request(60);
        assert_eq!(last_android_target_fps_request(), 60);
        record_android_target_fps_request(previous_fps);
    }
}
