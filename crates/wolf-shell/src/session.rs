//! Shared runtime session core (`ShellSession`) driving both headless bench/capture
//! runs and the interactive desktop `winit` event loop.
//!
//! Owns the WOLF `Game`, `RenderBridge`, `AudioBridge`, `InputRouter`, `OverlayState`,
//! `FrontendConfig`, `CrashFlightRecorder`, and zero-copy primary font source.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Instant;

#[cfg(all(test, not(target_env = "ohos")))]
use winit::keyboard::KeyCode;
use wolf_format::media_pack::{MediaPack, PackSource};
use wolf_game::{key, Game, SaveSlotHit};
use wolf_render::{EyeCareMode, Renderer, SharedFontBytes, LOGICAL_H, LOGICAL_W};

use crate::android_entry::{
    sweep_saf_staging_files, MAX_SAF_TRANSFER_BYTES, SAF_EXPORT_STAGING_FILENAME,
    SAF_IMPORT_STAGING_FILENAME,
};
use crate::audio_bridge::AudioBridge;
use crate::cli::{self, EntryMode, EyeCarePreset, FpsTier, LaunchOptions, ScalePreset};
use crate::config::{
    config_text_has_frontend_key, CliConfigOverrides, FrontendConfig, CONFIG_FILENAME,
};
use crate::flight_recorder::CrashFlightRecorder;
use crate::font_loader;
use crate::frame_pacing::{
    available_fps_tiers, host_refresh_platform, next_fps_in_tiers, resolve_frame_rate, RefreshCap,
};
use crate::input::{
    effective_auto_advance, evaluate_fast_forward, route_escape_with_root_title, EscapeAction,
    FastForwardContext, FrameInputSnapshot, InputRouter, WheelContext, MOUSE_LEFT, WOLF_ENTER,
    WOLF_KEY_SPACE, WOLF_KEY_Z,
};
use crate::mobile_host::{PickerRequestQueue, SafExportResult, SafImportResult, SafeAreaInsets};
use crate::perf_stats::{BenchReport, PerfCollector, PERF_SPIKE_THRESHOLD_US};
use crate::platform::{
    paths::{PathEnvironment, SaveDirLock},
    CurrentPlatform, PlatformServices,
};
#[cfg(not(any(target_os = "android", target_os = "ios", target_env = "ohos")))]
use crate::platform_dialog::{self, FileDialogKind};
use crate::quick_dock::{self, AndroidBackOutcome, QuickDockButton, QuickDockState};
use crate::render_bridge::{FramePerfSample, RenderBridge};
use crate::save_transfer::{self, SaveTarget};
use crate::ui_render::{self, ChromeContext, ViewportTransform};
use crate::ui_state::{
    ModalDecision, ModalKind, ModalState, OverlayState, QuickSettingsChange, QuickSettingsState,
    BG_RESUME_FILENAME,
};

/// Consecutive idle frames required before static-scene idle throttling engages (3 s at 60 Hz).
pub const IDLE_THROTTLE_AFTER_FRAMES: u64 = 180;

/// Minimum allowed decoded RGBA asset cache budget in MiB.
pub const ASSET_CACHE_MIN_MB: u32 = 16;

/// Maximum allowed decoded RGBA asset cache budget in MiB.
pub const ASSET_CACHE_MAX_MB: u32 = 512;

/// Resolves the decoded RGBA asset cache byte budget from CLI `--asset-cache-mb`,
/// optional `WOLF_ASSET_CACHE_MB` environment variable (clamped to `16..=512` MiB),
/// and the platform profile default (`32 MiB` desktop / `32 MiB` mobile touch).
#[must_use]
pub fn resolve_asset_cache_bytes(
    cli_mb: Option<u32>,
    env_mb: Option<&str>,
    touch_mode: bool,
) -> usize {
    if let Some(mb) = cli_mb {
        let clamped = mb.clamp(ASSET_CACHE_MIN_MB, ASSET_CACHE_MAX_MB);
        return (clamped as usize) * 1024 * 1024;
    }
    if let Some(raw) = env_mb {
        if let Ok(mb) = raw.trim().parse::<u32>() {
            let clamped = mb.clamp(ASSET_CACHE_MIN_MB, ASSET_CACHE_MAX_MB);
            return (clamped as usize) * 1024 * 1024;
        }
    }
    if touch_mode {
        wolf_game::assets::MOBILE_LOW_MEMORY_CACHE_BYTES
    } else {
        wolf_game::assets::DESKTOP_ASSET_CACHE_BYTES
    }
}

fn apply_session_memory_profile(game: &mut Game, opts: &LaunchOptions) {
    let env_mb = std::env::var("WOLF_ASSET_CACHE_MB").ok();
    let env_parsed = env_mb
        .as_deref()
        .and_then(|raw| raw.trim().parse::<u32>().ok());
    if opts.asset_cache_mb.is_none() && env_parsed.is_none() {
        if opts.touch_mode {
            game.apply_mobile_low_memory_profile();
        } else {
            game.apply_desktop_memory_profile();
        }
    } else {
        game.set_asset_cache_byte_limit(resolve_asset_cache_bytes(
            opts.asset_cache_mb,
            env_mb.as_deref(),
            opts.touch_mode,
        ));
    }
}

/// Per-frame timing, upload, and control summary returned by [`ShellSession::step_and_render`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepSummary {
    /// 1-based logic frame index completed by this step.
    pub frame_index: u64,
    /// Time spent inside `Game::frame()` in microseconds.
    pub frame_us: u64,
    /// Time spent synchronizing dirty atlas pages to the GPU in microseconds.
    pub atlas_sync_us: u64,
    /// Time spent inside `Renderer::present()` in microseconds.
    pub present_us: u64,
    /// Number of atlas pages uploaded during this frame.
    pub uploaded_pages: u32,
    /// Number of atlas GPU textures freshly allocated or resized during this frame.
    pub page_rebuilds: u32,
    /// Number of sprite instances submitted to the renderer.
    pub sprite_count: usize,
    /// Number of logical text items submitted to the renderer.
    pub text_count: usize,
    /// True when WOLF opcode 175 (`EndGame`) requested process exit.
    pub quit_requested: bool,
    /// True when static-scene idle throttling is currently engaged.
    pub idle_throttled: bool,
    /// True when the renderer reported `DeviceLost` and GPU submission was skipped.
    pub device_lost: bool,
}

/// Summary produced by [`ShellSession::run_headless`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeadlessReport {
    /// Total logic frames executed.
    pub frames_run: u64,
    /// Sprite count submitted on the final frame.
    pub last_sprites: usize,
    /// Logical text count submitted on the final frame.
    pub last_texts: usize,
    /// Resident GPU atlas page count after the final frame.
    pub atlas_pages: usize,
    /// Session startup latency in milliseconds.
    pub startup_ms: f64,
    /// Mean `Game::frame()` duration across executed frames, in microseconds.
    pub avg_frame_us: u64,
    /// 95th percentile `Game::frame()` duration across executed frames, in microseconds.
    pub p95_frame_us: u64,
    /// 99th percentile `Game::frame()` duration across executed frames, in microseconds.
    pub p99_frame_us: u64,
    /// Peak `Game::frame()` duration across executed frames, in microseconds.
    pub max_frame_us: u64,
    /// 1% low FPS clamped to the 60 Hz logic frame floor.
    pub one_percent_low_fps: f64,
    /// Count of frames exceeding the 16 ms spike threshold.
    pub perf_spike_count: u64,
    /// Peak process RSS in bytes observed during the run, when available.
    pub peak_rss_bytes: Option<u64>,
    /// Final process RSS in bytes observed at session end, when available.
    pub end_rss_bytes: Option<u64>,
    /// Written PNG screenshot path when `--capture` was supplied.
    pub captured_path: Option<PathBuf>,
    /// Written JSON benchmark report path when `--bench-json` was supplied.
    pub bench_json_path: Option<PathBuf>,
}

/// Converts a shell [`EyeCarePreset`] into `wolf_render::EyeCareMode`.
#[must_use]
pub const fn eye_care_mode_for(preset: EyeCarePreset) -> EyeCareMode {
    match preset {
        EyeCarePreset::Off => EyeCareMode::Off,
        EyeCarePreset::WarmPaper => EyeCareMode::WarmPaper,
        EyeCarePreset::Night => EyeCareMode::Night,
    }
}

/// Explicit overrides take precedence over the application bundle and development paths.
#[must_use]
pub fn resolve_data_root(opts: &LaunchOptions) -> PathBuf {
    PathEnvironment::current()
        .map(|env| env.data_root(CurrentPlatform::PATH_LAYOUT, opts))
        .unwrap_or_else(|_| {
            opts.data_root
                .clone()
                .unwrap_or_else(|| PathBuf::from("Data"))
        })
}

/// Resolves the frontend configuration and flight-recorder directory.
#[must_use]
pub fn resolve_config_dir(opts: &LaunchOptions, save_dir: &Path) -> PathBuf {
    if let Some(path) = opts.config_dir.as_ref() {
        return path.clone();
    }
    CurrentPlatform::config_dir().unwrap_or_else(|| save_dir.to_path_buf())
}

#[cfg(test)]
fn platform_config_dir_for(is_ios: bool) -> Option<PathBuf> {
    if is_ios {
        return None;
    }
    CurrentPlatform::config_dir()
}

/// Pure state machine for CE131 save-slot overwrite interception, 1-frame click replay,
/// and modal release-guard input suppression.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct OverwriteGuard {
    pending_overwrite_center: Option<[i32; 2]>,
    confirmed_overwrite_click: Option<[i32; 2]>,
    release_guard: bool,
}

impl OverwriteGuard {
    /// Intercepts an occupied non-loading save slot, latching its logical center and
    /// enabling `release_guard` until the modal finishes and held inputs are released.
    fn begin_intercept(
        &mut self,
        slot: i32,
        center: [i32; 2],
        occupied: bool,
        loading: bool,
    ) -> Option<ModalKind> {
        if !occupied || loading {
            return None;
        }
        let slot_u32 = u32::try_from(slot).unwrap_or(0);
        self.pending_overwrite_center = Some(center);
        self.confirmed_overwrite_click = None;
        self.release_guard = true;
        Some(ModalKind::OverwriteSave {
            slot: slot_u32,
            label: format!("存档槽 {slot_u32:02}"),
        })
    }

    /// Promotes the pending slot center into a 1-frame synthetic replay click upon Confirm.
    fn confirm(&mut self) -> bool {
        if let Some(center) = self.pending_overwrite_center.take() {
            self.confirmed_overwrite_click = Some(center);
            true
        } else {
            false
        }
    }

    /// Discards any pending overwrite center on Cancel while holding `release_guard` active.
    fn cancel(&mut self) {
        self.pending_overwrite_center = None;
        self.confirmed_overwrite_click = None;
        self.release_guard = true;
    }

    /// Clears `release_guard` once no confirm key or left mouse button remains held.
    fn update_release_guard(&mut self, any_confirm_or_left_held: bool) {
        if !any_confirm_or_left_held {
            self.release_guard = false;
        }
    }

    /// Consumes a queued 1-frame overwrite replay click, clearing `release_guard`.
    fn take_confirmed_click(&mut self) -> Option<[i32; 2]> {
        let center = self.confirmed_overwrite_click.take()?;
        self.release_guard = false;
        Some(center)
    }

    /// Filters a `FrameInputSnapshot` while `release_guard` is active by masking out
    /// left mouse button and confirm key bits/raw codes so dismissed modals cannot bleed
    /// into CE131 or the scene underneath.
    fn mask_guarded_input(
        &self,
        snap: &FrameInputSnapshot,
        key_config: &[u32; 6],
    ) -> (u32, Vec<i32>, u32) {
        if !self.release_guard {
            return (snap.key_bits, snap.raw_keys.clone(), snap.mouse_buttons);
        }
        let confirm_raw = key_config[0] as i32;
        let enter_raw = WOLF_ENTER as i32;
        let space_raw = WOLF_KEY_SPACE;
        let z_raw = WOLF_KEY_Z;
        let key_bits = snap.key_bits & !key::OK;
        let raw_keys = snap
            .raw_keys
            .iter()
            .copied()
            .filter(|&raw| {
                raw != confirm_raw && raw != enter_raw && raw != space_raw && raw != z_raw
            })
            .collect();
        let mouse_buttons = snap.mouse_buttons & !MOUSE_LEFT;
        (key_bits, raw_keys, mouse_buttons)
    }
}

/// Pending mobile save-picker request queued by [`ShellSession`] for the host
/// event loop to dispatch via Android SAF or iOS `UIDocumentPickerViewController`.
pub use crate::mobile_host::MobilePickerAction as PendingSafAction;

/// Background save import worker handle polled from `advance_logic_tick`.
struct PendingSaveImport {
    rx: mpsc::Receiver<Result<save_transfer::TransferReport, String>>,
    handle: Option<JoinHandle<()>>,
}

impl PendingSaveImport {
    /// Waits for the worker thread to finish disk writes before dropping the receiver.
    /// A worker panic is reported on stderr and never unwinds into session shutdown.
    fn join(mut self) {
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() {
                eprintln!(
                    "[wolf-shell] background save import worker panicked during shutdown join"
                );
            }
        }
    }
}

impl Drop for PendingSaveImport {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Complete host runtime session shared by windowed and headless drivers.
pub struct ShellSession {
    /// Parsed command-line launch options.
    pub opts: LaunchOptions,
    /// Resolved unpacked game data root.
    pub data_root: PathBuf,
    /// Resolved writable save directory.
    pub save_dir: PathBuf,
    /// Resolved frontend config and flight-recorder directory.
    pub config_dir: PathBuf,
    /// Loaded and CLI-overridden frontend preferences active for this session.
    pub config: FrontendConfig,
    /// Baseline preferences loaded from disk (without transient CLI overrides).
    persisted_config: FrontendConfig,
    /// One-shot CLI display overrides kept separate from persisted preferences.
    cli_overrides: CliConfigOverrides,
    /// Effective idle-throttle setting after CLI / env / config / platform resolution.
    pub idle_throttle_effective: bool,
    /// Available FPS tiers for the current platform and display (60/80/90/120 subset).
    pub target_fps_tiers: Vec<u32>,
    /// Currently resolved presentation FPS (`60`/`80`/`90`/`120` or legacy `30`/`15`).
    pub effective_target_fps: u32,
    /// Render stride in logic ticks (`1` normal, `2` legacy Med 30 Hz, `4` legacy Low 15 Hz).
    pub fps_power_saving_stride: u32,
    /// Monotonic counter bumped whenever presentation pacing inputs change.
    frame_rate_generation: u64,
    /// Whether `frontend.cfg` explicitly wrote an `fps_tier=` key.
    fps_tier_explicit_in_file: bool,
    /// Whether `--config-dir` was explicitly supplied on the command line.
    explicit_config_dir: bool,
    /// Ring-buffered sanitized crash flight recorder.
    pub flight: CrashFlightRecorder,
    /// Core WOLF RPG runtime.
    pub game: Game,
    /// Multi-page atlas and render submission bridge.
    pub render_bridge: RenderBridge,
    /// Audio mixer and `media.pak` bridge.
    pub audio_bridge: AudioBridge,
    /// Keyboard, mouse, wheel, and touch gesture router.
    pub input: InputRouter,
    /// Pure shell overlay UI state (quick settings, backlog, modal, toast, clean view).
    pub overlay: OverlayState,
    /// Mobile floating 5-button quick-dock bar state and touch ownership controller.
    pub quick_dock: QuickDockState,
    /// Zero-copy primary font bytes shared with `wolf-render`.
    pub font_source: Option<SharedFontBytes>,
    /// Ordered lazily loaded fallback font sources (e.g., system CJK then symbol) shared
    /// with `wolf-render` and replayed on renderer rebuild / save-transfer reload.
    pub fallback_font_sources: Vec<SharedFontBytes>,
    /// File paths already loaded as primary or fallback fonts, preventing duplicate installs.
    installed_font_paths: Vec<PathBuf>,
    /// Total 60 Hz logic frames completed so far.
    pub frame_index: u64,
    pub(crate) presented_frames: u64,
    /// Consecutive static frames eligible for idle throttling.
    pub idle_frames: u64,
    /// Whether `--auto-new-game` has already locked in the title new-game selection.
    pub auto_new_game_done: bool,
    headless: bool,
    cjk_fallback_attempted: bool,
    symbol_fallback_attempted: bool,
    safe_area_insets: SafeAreaInsets,
    pending_saf_action: PickerRequestQueue,
    active_saf_import_path: Option<PathBuf>,
    prepared_import: Option<save_transfer::PreparedImport>,
    slot_recovery: Option<SlotRecovery>,
    retrying_slot: Option<PathBuf>,
    pending_save_import: Option<PendingSaveImport>,
    // Fields drop in declaration order: join the worker before releasing the lease.
    save_lock: Option<SaveDirLock>,
    restart_required: bool,
    last_auto_saved_banner: bool,
    shutdown_done: bool,
    save_return_hovered: bool,
    save_export_hovered: bool,
    save_import_hovered: bool,
    gamepad_cursor_overlay: Option<([f32; 2], f32, bool)>,
    gamepad_skip_held: bool,
    touch_skip_active: bool,
    overwrite_guard: OverwriteGuard,
    media_pack: Option<Arc<MediaPack>>,
    perf_collector: PerfCollector,
    last_sprites: usize,
    last_texts: usize,
    opened_at: Instant,
    last_bench_state_key: Option<(&'static str, bool, u64)>,
}

impl ShellSession {
    /// Opens a new runtime session for either interactive (`headless = false`) or
    /// offscreen bench/capture (`headless = true`) execution.
    pub fn open(opts: &LaunchOptions, headless: bool) -> Result<Self, String> {
        Self::open_with_media_and_audio_pack(opts, headless, None, None)
    }

    /// Opens a new runtime session with an optional host-provided zero-copy [`MediaPack`]
    /// (for example, an uncompressed `media.pak` read straight out of an Android APK).
    pub fn open_with_media_pack(
        opts: &LaunchOptions,
        headless: bool,
        media_pack: Option<MediaPack>,
    ) -> Result<Self, String> {
        Self::open_with_media_and_audio_pack(opts, headless, media_pack, None)
    }

    /// Opens a new runtime session with optional zero-copy visual [`MediaPack`] and
    /// independent zero-copy audio [`PackSource`] (e.g. Android APK `AAsset` descriptors).
    pub fn open_with_media_and_audio_pack(
        opts: &LaunchOptions,
        headless: bool,
        media_pack: Option<MediaPack>,
        audio_pack_source: Option<(String, Box<dyn PackSource + Send>)>,
    ) -> Result<Self, String> {
        Self::open_with_media_audio_pack_and_backend(
            opts,
            headless,
            media_pack,
            audio_pack_source,
            None,
        )
    }

    /// Opens a new runtime session with optional zero-copy visual [`MediaPack`],
    /// independent zero-copy audio [`PackSource`], and a custom audio output backend
    /// (e.g. HarmonyOS NEXT `OHAudio` stream backend).
    pub fn open_with_media_audio_pack_and_backend(
        opts: &LaunchOptions,
        headless: bool,
        media_pack: Option<MediaPack>,
        audio_pack_source: Option<(String, Box<dyn PackSource + Send>)>,
        audio_backend: Option<Arc<dyn wolf_audio::AudioOutputBackend>>,
    ) -> Result<Self, String> {
        let open_started = Instant::now();
        let _ = wolf_game::install_local_clock(crate::localclock::now_local);

        let mut paths = CurrentPlatform::runtime_paths(opts)?;
        let save_lock = if headless {
            if save_transfer::recovery_pending(&paths.save_dir)? {
                return Err("检测到未完成导入，请先以交互模式启动以恢复存档。".into());
            }
            None
        } else {
            Some(paths.prepare_for_play()?)
        };
        let data_root = paths.data_root;
        let save_dir = paths.save_dir;
        let config_dir = paths.config_dir;
        let _ = sweep_saf_staging_files(&config_dir);

        let cfg_path = config_dir.join(CONFIG_FILENAME);
        let fps_tier_explicit_in_file = cfg_path.is_file()
            && fs::read_to_string(&cfg_path)
                .ok()
                .is_some_and(|text| config_text_has_frontend_key(&text, "fps_tier"));
        let persisted_config =
            FrontendConfig::load_or_migrate(&cfg_path, paths.legacy_config.as_deref(), headless);

        let cli_overrides = CliConfigOverrides::from_launch_options(opts);
        let config = cli_overrides.apply(&persisted_config);

        let env_throttle = std::env::var("WOLF_IDLE_THROTTLE").ok();
        let idle_throttle_effective = cli::resolve_idle_throttle(
            opts.idle_throttle,
            env_throttle.as_deref(),
            config.idle_throttle,
            opts.touch_mode,
        );

        let mut flight = match CrashFlightRecorder::begin_session(&paths.log_dir) {
            Ok(recorder) => recorder,
            Err(err) => {
                eprintln!(
                    "[wolf-shell] cannot initialize flight recorder in {}: {err}; continuing in memory-only mode",
                    paths.log_dir.display()
                );
                CrashFlightRecorder::new_memory_only(&paths.log_dir)
            }
        };
        if flight.is_persistence_enabled() {
            crate::lifecycle::register_flight_log_path(flight.flight_log_path());
        }
        crate::lifecycle::set_stage("open");
        flight.record(&format!(
            "open entry={} headless={} touch={}",
            opts.entry.as_str(),
            headless,
            opts.touch_mode
        ));

        let media_pack = media_pack.map(Arc::new);
        let mut game = Game::with_overlays_and_save_dir_and_media(
            &data_root,
            Vec::new(),
            &save_dir,
            media_pack.clone(),
        )
        .map_err(|err| format!("cannot load game data from {}: {err}", data_root.display()))?;
        crate::lifecycle::set_stage("game_data_loaded");
        flight.record("game_data_loaded");

        apply_session_memory_profile(&mut game, opts);
        game.previous_history = Some(Vec::new());
        if opts.touch_mode {
            game.set_touch_mode(true);
        }
        game.set_title_quit_enabled(CurrentPlatform::supports_title_quit());

        // Only live interactive sessions enable daily auto-save and fresh RNG entropy so
        // headless captures and automated runs stay deterministic and never mutate saves.
        let interactive_play = !headless && opts.capture.is_none() && !opts.auto_new_game;
        if interactive_play {
            game.set_auto_save_slot(config.auto_save_slot);
            game.set_live_rng(true);
        } else {
            game.set_auto_save_slot(None);
        }
        game.apply_settings();

        if opts.auto_new_game {
            game.auto_advance = true;
            game.auto_choice = true;
            game.auto_choice_delay = 0;
        }

        let (primary_font_path, font_source) =
            match font_loader::discover_primary_font(&data_root, opts.touch_mode) {
                Some(path) => match font_loader::load_font_source(&path) {
                    Ok(src) => (Some(path), Some(src)),
                    Err(_) => (None, None),
                },
                None => (None, None),
            };
        let mut installed_font_paths = Vec::new();
        if let Some(path) = primary_font_path {
            installed_font_paths.push(path);
        }
        apply_session_font_metrics(&mut game, font_source.as_ref(), &[]);
        crate::lifecycle::set_stage("font_loaded");
        flight.record(&format!("font_loaded primary={}", font_source.is_some()));

        let audio_enabled = !headless && !opts.no_audio;
        let audio_bridge = AudioBridge::new_with_pack_source_and_backend(
            audio_enabled,
            &data_root,
            &[],
            audio_pack_source,
            audio_backend,
        );
        crate::lifecycle::set_stage("audio_init_done");
        flight.record(&format!("audio_init_done enabled={audio_enabled}"));
        let render_bridge = RenderBridge::new();

        match opts.entry {
            EntryMode::Boot => {
                game.boot().map_err(|err| format!("boot failed: {err}"))?;
            }
            EntryMode::Menu => {
                game.start_title()
                    .map_err(|err| format!("start_title failed: {err}"))?;
            }
            EntryMode::MenuPrimed => {
                game.prime_engine();
                game.start_title()
                    .map_err(|err| format!("start_title failed: {err}"))?;
            }
        }
        crate::lifecycle::set_stage("boot_done");
        flight.record(&format!("boot_done entry={}", opts.entry.as_str()));

        let mut overlay =
            OverlayState::from_config_for_mode(&config, idle_throttle_effective, opts.touch_mode);
        if interactive_play && opts.frames.is_none() && game.on_title_screen() {
            probe_bg_resume_with_validation(&mut overlay, &mut flight, &save_dir);
        }

        let mut input = InputRouter::new();
        input.set_key_config(game.live_settings().key_config);

        let initial_platform = host_refresh_platform();
        let initial_fps_tiers = available_fps_tiers(initial_platform, &[]);
        let initial_fps_res = resolve_frame_rate(
            initial_platform,
            &initial_fps_tiers,
            config.target_fps,
            config.fps_tier,
            cli_overrides.fps_tier,
            fps_tier_explicit_in_file,
            opts.config_dir.is_some(),
        );
        overlay
            .quick_settings
            .set_fps_cap_state(initial_fps_tiers.clone(), initial_fps_res.target_fps);

        let mut quick_dock = QuickDockState::new();
        quick_dock.visible = opts.touch_mode
            && config.dock_visible
            && !overlay.any_blocking_overlay()
            && !game.on_title_screen()
            && !game.blocking_system_menu_active()
            && !game.save_grid_open();
        quick_dock.auto_active = game.auto_advance;

        let startup_us = open_started.elapsed().as_micros() as u64;
        let expected_frames = opts.frames.unwrap_or(256).min(1_000_000) as usize;
        let bench_mode = headless || opts.bench_json.is_some();
        let perf_collector = PerfCollector::with_mode(startup_us, expected_frames, bench_mode);

        let mut session = Self {
            opts: opts.clone(),
            data_root,
            save_dir,
            config_dir,
            save_lock,
            prepared_import: None,
            slot_recovery: None,
            retrying_slot: None,
            restart_required: false,
            config,
            persisted_config,
            cli_overrides,
            idle_throttle_effective,
            target_fps_tiers: initial_fps_tiers,
            effective_target_fps: initial_fps_res.target_fps,
            fps_power_saving_stride: initial_fps_res.stride,
            frame_rate_generation: 0,
            fps_tier_explicit_in_file,
            explicit_config_dir: opts.config_dir.is_some(),
            flight,
            game,
            render_bridge,
            audio_bridge,
            input,
            overlay,
            quick_dock,
            font_source,
            fallback_font_sources: Vec::new(),
            installed_font_paths,
            frame_index: 0,
            presented_frames: 0,
            idle_frames: 0,
            auto_new_game_done: false,
            headless,
            cjk_fallback_attempted: false,
            symbol_fallback_attempted: false,
            safe_area_insets: SafeAreaInsets::default(),
            pending_saf_action: PickerRequestQueue::default(),
            active_saf_import_path: None,
            pending_save_import: None,
            last_auto_saved_banner: false,
            shutdown_done: false,
            save_return_hovered: false,
            save_export_hovered: false,
            save_import_hovered: false,
            gamepad_cursor_overlay: None,
            gamepad_skip_held: false,
            touch_skip_active: false,
            overwrite_guard: OverwriteGuard::default(),
            media_pack,
            perf_collector,
            last_sprites: 0,
            last_texts: 0,
            opened_at: open_started,
            last_bench_state_key: None,
        };
        session.maybe_write_bench_state();
        Ok(session)
    }

    /// Installs the zero-copy primary font source, any lazily loaded fallback font
    /// sources, scaling mode, and eye-care filter onto `renderer`.
    pub fn install_renderer_font(&self, renderer: &mut Renderer) {
        if let Some(src) = self.font_source.as_ref() {
            if let Err(err) = renderer.set_font_source(Arc::clone(src)) {
                eprintln!("[wolf-shell] renderer rejected font source: {err}");
            }
        }
        for fb in &self.fallback_font_sources {
            if let Err(err) = renderer.add_fallback_font_source(Arc::clone(fb)) {
                eprintln!("[wolf-shell] renderer rejected fallback font source: {err}");
            }
        }
        renderer.set_scale_mode(self.config.scale_mode.to_render_mode());
        renderer.set_eye_care(eye_care_mode_for(self.config.eye_care));
    }

    /// Lazily loads a fallback font file (memory-mapped when >= 4 MiB in a read-only
    /// system font directory) and registers it onto `renderer`, `self.game`, and this
    /// session. Returns `Ok(true)` when newly installed, or `Ok(false)` if `path` is
    /// already installed as the primary font or an earlier fallback.
    pub fn try_install_fallback_font_path(
        &mut self,
        renderer: &mut Renderer,
        path: &Path,
    ) -> Result<bool, String> {
        let installed = install_fallback_font_path_into(
            renderer,
            &mut self.fallback_font_sources,
            &mut self.installed_font_paths,
            path,
        )?;
        if installed {
            if let Some(src) = self.fallback_font_sources.last() {
                let _ = self.game.add_fallback_font_metrics_slice((**src).as_ref());
            }
            let label = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("fallback");
            self.flight.record(&format!("font fallback_loaded {label}"));
        }
        Ok(installed)
    }

    /// Updates the physical-pixel safe-area cutout insets reported by Android `MainActivity`.
    pub fn set_safe_area_insets(&mut self, insets: SafeAreaInsets) {
        self.safe_area_insets = insets;
    }

    /// Returns the latest physical-pixel safe-area insets applied to the session.
    #[must_use]
    pub const fn safe_area_insets(&self) -> SafeAreaInsets {
        self.safe_area_insets
    }

    /// Consumes any pending Android SAF picker request queued by the session.
    #[must_use]
    pub fn take_pending_saf_action(&mut self) -> Option<PendingSafAction> {
        self.pending_saf_action.pop()
    }

    /// Returns `true` while an Android SAF picker launch request is queued.
    #[must_use]
    pub const fn has_pending_saf_action(&self) -> bool {
        self.pending_saf_action.is_some()
    }

    /// Returns `true` after [`Self::shutdown_clean`] has completed.
    #[must_use]
    pub const fn is_shutdown(&self) -> bool {
        self.shutdown_done
    }

    /// The OS can change the native fullscreen state independently of the saved preference.
    #[cfg(not(target_env = "ohos"))]
    pub(crate) fn set_fullscreen_config(&mut self, fullscreen: bool) {
        self.config.fullscreen = fullscreen;
        self.cli_overrides.clear_fullscreen();
        self.save_config_best_effort();
    }

    /// Builds a [`WheelContext`] from the current overlay and WOLF runtime state.
    #[must_use]
    pub fn wheel_context(&self) -> WheelContext {
        self.overlay.wheel_context(
            self.game.choices_active(),
            self.game.save_grid_open(),
            self.game.message_active(),
        )
    }

    /// Builds the current [`ChromeContext`] for Pass 4 non-blocking shell chrome.
    #[must_use]
    pub fn chrome_context(&self) -> ChromeContext {
        let on_title = self.game.on_title_screen();
        let save_grid_open = self.game.save_grid_open();
        let save_grid_loading = save_grid_open
            && self
                .game
                .selected_save_slot()
                .map_or(on_title, |hit| hit.loading);
        ChromeContext {
            on_title,
            save_grid_open,
            save_grid_loading,
            in_submenu: self.game.in_submenu(),
            clean_view: self.overlay.clean_view,
            save_return_hovered: self.save_return_hovered,
            save_return_textured: self.render_bridge.save_return_textured(),
            save_export_hovered: self.save_export_hovered,
            save_import_hovered: self.save_import_hovered,
        }
    }

    /// Sets the virtual gamepad cursor state rendered atop Pass 4 overlays.
    pub fn set_gamepad_cursor_overlay(&mut self, cursor: Option<([f32; 2], f32, bool)>) {
        self.gamepad_cursor_overlay = cursor;
    }

    /// Sets whether gamepad `RT` fast-forward skip (`WOLF_KEY_CTRL_SKIP`) is currently held.
    pub fn set_gamepad_skip_held(&mut self, held: bool) {
        self.gamepad_skip_held = held;
        self.quick_dock.skip_active = held || self.touch_skip_active;
    }

    /// Returns `true` when the touch quick-dock fast-forward skip toggle is active.
    #[must_use]
    pub const fn touch_skip_active(&self) -> bool {
        self.touch_skip_active
    }

    /// Synchronizes [`QuickDockState`] visibility and toggle highlights with current
    /// runtime and overlay state.
    pub fn sync_quick_dock_state(&mut self) {
        let visible = self.opts.touch_mode
            && self.config.dock_visible
            && !self.overlay.clean_view
            && !self.overlay.any_blocking_overlay()
            && !self.game.on_title_screen()
            && !self.game.blocking_system_menu_active()
            && !self.game.save_grid_open();
        self.quick_dock.visible = visible;
        if !visible {
            self.quick_dock.reset_input();
        }
        self.quick_dock.auto_active = self.game.auto_advance;
        self.quick_dock.skip_active = self.gamepad_skip_held || self.touch_skip_active;
        self.quick_dock.clean_view_active = self.overlay.clean_view;
    }

    /// Executes an action triggered by tapping one of the 5 expanded quick-dock buttons.
    pub fn handle_quick_dock_button(&mut self, btn: QuickDockButton) {
        match btn {
            QuickDockButton::History => {
                self.quick_dock.collapse();
                self.toggle_backlog();
            }
            QuickDockButton::Auto => {
                self.game.auto_advance = !self.game.auto_advance;
                let label = if self.game.auto_advance {
                    "自动播放：开启"
                } else {
                    "自动播放：关闭"
                };
                self.overlay.show_toast(label, 1.8);
            }
            QuickDockButton::Skip => {
                self.touch_skip_active = !self.touch_skip_active;
                let label = if self.touch_skip_active {
                    "快进：开启"
                } else {
                    "快进：关闭"
                };
                self.overlay.show_toast(label, 1.8);
            }
            QuickDockButton::HideUi => {
                let active = self.toggle_clean_view();
                if active {
                    self.quick_dock.collapse();
                }
            }
            QuickDockButton::Settings => {
                self.quick_dock.collapse();
                self.toggle_quick_settings();
            }
        }
        self.sync_quick_dock_state();
    }

    /// Returns `true` when the title save-grid export/import pills are visible and clickable.
    #[must_use]
    pub fn save_transfer_buttons_visible(&self) -> bool {
        !self.save_io_blocked()
            && self.game.on_title_screen()
            && self.game.save_grid_open()
            && !self.overlay.clean_view
            && !self.overlay.any_blocking_overlay()
    }

    /// Updates pointer hover states for the title save-grid export and import buttons.
    /// Returns `true` when either hover flag changed.
    pub fn set_save_transfer_hover(&mut self, export_hovered: bool, import_hovered: bool) -> bool {
        let visible = self.save_transfer_buttons_visible();
        let next_export = visible && export_hovered;
        let next_import = visible && import_hovered;
        if self.save_export_hovered == next_export && self.save_import_hovered == next_import {
            return false;
        }
        self.save_export_hovered = next_export;
        self.save_import_hovered = next_import;
        true
    }

    /// Exports all transferable `.sav` files from `self.save_dir` directly into an
    /// app-private staging file (`<config_dir>/saf_export_pending.tmp`) with atomic
    /// replacement and a 64 MiB upper bound, returning `(staged_path, file_count)`
    /// for streaming Android SAF export.
    pub fn stage_export_save_zip(&self) -> Result<(PathBuf, usize), String> {
        if self.save_io_blocked() {
            return Err("存档不可用，请稍后再试。".into());
        }
        stage_export_save_zip_in_with_lock_state(
            &self.save_dir,
            &self.config_dir,
            MAX_SAF_TRANSFER_BYTES,
            self.save_lock.is_some(),
        )
    }

    /// Opens the native save-file dialog (or queues an Android SAF export picker request)
    /// to export all transferable saves into a `.zip` archive.
    pub fn trigger_save_export(&mut self, owner_hwnd: Option<isize>) {
        if self.save_io_blocked() || self.prepared_import.is_some() {
            return;
        }
        self.save_export_hovered = false;
        self.save_import_hovered = false;
        self.input.clear_on_focus_loss();

        #[cfg(any(target_os = "android", target_os = "ios", target_env = "ohos"))]
        {
            let _ = owner_hwnd;
            match self.stage_export_save_zip() {
                Ok((staged_path, file_count)) => {
                    if let Some(PendingSafAction::Export {
                        staged_path: prev, ..
                    }) = self.pending_saf_action.pop()
                    {
                        if prev != staged_path {
                            let _ = fs::remove_file(&prev);
                        }
                    }
                    self.overwrite_guard.release_guard = true;
                    self.flight
                        .record(&format!("save saf_export_queue files={file_count}"));
                    self.pending_saf_action.push(PendingSafAction::Export {
                        suggested_name: "ImoutoLife-saves.zip".to_owned(),
                        staged_path,
                    });
                }
                Err(err) => {
                    self.overwrite_guard.release_guard = false;
                    self.overlay.show_toast(format!("导出失败：{err}"), 3.5);
                }
            }
        }

        #[cfg(not(any(target_os = "android", target_os = "ios", target_env = "ohos")))]
        {
            let dialog = FileDialogKind::SaveZip {
                default_name: "ImoutoLife-saves.zip".to_owned(),
            };
            match platform_dialog::pick_file_with_owner(dialog, Some(&self.save_dir), owner_hwnd) {
                Ok(Some(dest)) => self.export_saves_to_zip_path(&dest),
                Ok(None) => {
                    self.overwrite_guard.release_guard = false;
                }
                Err(err) => {
                    self.overwrite_guard.release_guard = false;
                    self.overlay
                        .show_toast(format!("无法打开保存对话框：{err}"), 3.5);
                }
            }
        }
    }

    /// Exports all transferable `.sav` files from `self.save_dir` into `dest` and opens
    /// a completion modal or error toast.
    pub fn export_saves_to_zip_path(&mut self, dest: &Path) {
        if self.save_io_blocked() || self.prepared_import.is_some() {
            return;
        }
        let result = if self.save_lock.is_some() {
            save_transfer::export_save_zip_bounded_unlocked(
                &self.save_dir,
                dest,
                save_transfer::MAX_ARCHIVE_BYTES,
            )
        } else {
            save_transfer::export_save_zip(&self.save_dir, dest)
        };
        match result {
            Ok(report) => {
                self.overwrite_guard.release_guard = true;
                self.flight.record(&format!(
                    "save export_zip files={}",
                    report.written_files.len()
                ));
                let file_name = dest
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("ImoutoLife-saves.zip");
                self.overlay.modal = Some(ModalState::new(ModalKind::SaveTransferDone {
                    title: "导出完成".to_owned(),
                    detail: format!(
                        "已导出 {} 个存档文件到 {file_name}。",
                        report.written_files.len()
                    ),
                    can_restart: false,
                }));
            }
            Err(err) => {
                self.overwrite_guard.release_guard = false;
                self.overlay.show_toast(format!("导出失败：{err}"), 3.5);
            }
        }
    }

    /// Opens the native file picker (or queues an Android SAF import picker request)
    /// for importing a `.zip` save archive or single `.sav` file.
    pub fn trigger_save_import(&mut self, owner_hwnd: Option<isize>) {
        if self.save_io_blocked() || self.prepared_import.is_some() {
            return;
        }
        self.save_export_hovered = false;
        self.save_import_hovered = false;
        self.input.clear_on_focus_loss();

        #[cfg(any(target_os = "android", target_os = "ios", target_env = "ohos"))]
        {
            let _ = owner_hwnd;
            self.overwrite_guard.release_guard = true;
            self.flight.record("save saf_import_queue");
            self.pending_saf_action.push(PendingSafAction::Import);
        }

        #[cfg(not(any(target_os = "android", target_os = "ios", target_env = "ohos")))]
        {
            match platform_dialog::pick_file_with_owner(
                FileDialogKind::OpenSaveOrZip,
                Some(&self.save_dir),
                owner_hwnd,
            ) {
                Ok(Some(path)) => self.begin_save_import_from_path(path),
                Ok(None) => {
                    self.overwrite_guard.release_guard = false;
                }
                Err(err) => {
                    self.overwrite_guard.release_guard = false;
                    self.overlay
                        .show_toast(format!("无法打开文件对话框：{err}"), 3.5);
                }
            }
        }
    }

    /// Processes a path-based SAF import result delivered by Android `MainActivity`,
    /// inspecting the staged file directly on disk (without copying into an intermediate
    /// buffer) and opening the confirmation/target modal identically to desktop imports.
    pub fn handle_saf_import_result(&mut self, result: SafImportResult) {
        if self.save_io_blocked() || self.prepared_import.is_some() {
            return;
        }
        if let Some(prev) = self.active_saf_import_path.take() {
            if result.staged_path.as_ref() != Some(&prev) && prev.is_file() {
                let _ = fs::remove_file(&prev);
            }
        }
        if let Some((staged_path, is_zip)) = resolve_saf_import_result(&mut self.overlay, result) {
            self.active_saf_import_path = Some(staged_path.clone());
            self.begin_save_import_from_path_with_kind(staged_path, is_zip);
            if self.overlay.modal.is_none() {
                self.cleanup_active_saf_import_file();
                cleanup_saf_import_staged_files_in(&self.config_dir);
                self.overwrite_guard.release_guard = false;
            }
        } else {
            self.cleanup_active_saf_import_file();
            cleanup_saf_import_staged_files_in(&self.config_dir);
            self.overwrite_guard.release_guard = false;
        }
    }

    /// Processes a SAF export callback result delivered by Android `MainActivity`.
    pub fn handle_saf_export_result(&mut self, result: SafExportResult) {
        cleanup_saf_export_staged_files_in(&self.config_dir);
        if apply_saf_export_result(&mut self.overlay, result) {
            self.overwrite_guard.release_guard = true;
            self.flight.record("save saf_export_done");
        } else {
            self.overwrite_guard.release_guard = false;
        }
    }

    /// Validates an already-chosen `.zip` or `.sav` path and opens the corresponding
    /// confirmation or target-selection modal (or shows an error toast on failure).
    pub fn begin_save_import_from_path(&mut self, path: PathBuf) {
        let is_zip = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
        self.begin_save_import_from_path_with_kind(path, is_zip);
    }

    fn begin_save_import_from_path_with_kind(&mut self, path: PathBuf, is_zip: bool) {
        if self.save_io_blocked() || self.prepared_import.is_some() {
            return;
        }
        self.save_export_hovered = false;
        self.save_import_hovered = false;
        self.input.clear_on_focus_loss();

        if is_zip {
            let prepared = save_transfer::PreparedImport::zip(&self.save_dir, &path);
            self.show_import_preview(path, prepared);
        } else {
            match inspect_single_sav_for_import(&path) {
                Ok(()) => {
                    self.overwrite_guard.release_guard = true;
                    self.overlay.modal = Some(ModalState::new(ModalKind::SelectSavImportTarget {
                        source_path: path,
                        target_index: 1,
                    }));
                }
                Err(err) => {
                    self.overwrite_guard.release_guard = false;
                    self.overlay.show_toast(format!("导入失败：{err}"), 3.5);
                }
            }
        }
    }

    fn save_io_blocked(&self) -> bool {
        self.shutdown_done || self.restart_required || self.pending_save_import.is_some()
    }

    fn show_import_preview(
        &mut self,
        path: PathBuf,
        prepared: Result<save_transfer::PreparedImport, String>,
    ) {
        match prepared {
            Ok(plan) => {
                let preview = plan.preview();
                self.overwrite_guard.release_guard = true;
                self.overlay.modal = Some(ModalState::new(ModalKind::ConfirmSaveImport {
                    source_path: path,
                    file_count: preview.file_count,
                    checksum_warning: !preview.checksum_warning_files.is_empty(),
                    summary: format!(
                        "{}\n{}",
                        preview.summary(),
                        if preview.overwritten_files.is_empty()
                            && preview.retained_files.is_empty()
                            && preview.removed_files.is_empty()
                        {
                            "当前没有存档，无需备份。".to_owned()
                        } else {
                            format!(
                                "备份：{}",
                                crate::platform::paths::backup_parent(&self.save_dir)
                                    .join("Save-backup-*")
                                    .display()
                            )
                        }
                    ),
                }));
                self.prepared_import = Some(plan);
            }
            Err(err) => {
                self.cleanup_active_saf_import_file();
                self.overwrite_guard.release_guard = false;
                self.overlay.show_toast(format!("导入失败：{err}"), 4.5);
            }
        }
    }

    fn cleanup_active_saf_import_file(&mut self) {
        if let Some(path) = self.active_saf_import_path.take() {
            if path.is_file() {
                let _ = fs::remove_file(&path);
            }
        }
    }

    /// Reloads save metadata and runtime title state after an external save import.
    ///
    /// Reconstructs `Game` reusing the existing zero-copy `MediaPack`, primes the engine
    /// init chain (`CE48/261/269/270/271/63`) and executes `boot()` (loading `TitleMap.mps`
    /// and setting `boot_map_active`), immediately halts prior audio tracks, and schedules
    /// GPU atlas page reclamation via [`RenderBridge::on_renderer_rebuilt`].
    pub fn reload_after_save_transfer(&mut self) {
        self.cleanup_active_saf_import_file();
        cleanup_saf_import_staged_files_in(&self.config_dir);
        self.delete_bg_resume_snapshot();
        self.save_export_hovered = false;
        self.save_import_hovered = false;
        self.save_return_hovered = false;
        self.touch_skip_active = false;
        self.quick_dock.suppress_skip();
        self.quick_dock.reset_input();
        self.overwrite_guard.release_guard = true;
        self.input.clear_on_focus_loss();

        if let Ok(mut fresh_game) = Game::with_overlays_and_save_dir_and_media(
            &self.data_root,
            Vec::new(),
            &self.save_dir,
            self.media_pack.clone(),
        ) {
            apply_session_memory_profile(&mut fresh_game, &self.opts);
            if self.opts.touch_mode {
                fresh_game.set_touch_mode(true);
            }
            fresh_game.set_title_quit_enabled(CurrentPlatform::supports_title_quit());
            let interactive_play =
                !self.headless && self.opts.capture.is_none() && !self.opts.auto_new_game;
            if interactive_play {
                fresh_game.set_auto_save_slot(self.config.auto_save_slot);
                fresh_game.set_live_rng(true);
            } else {
                fresh_game.set_auto_save_slot(None);
            }
            fresh_game.apply_settings();
            apply_session_font_metrics(
                &mut fresh_game,
                self.font_source.as_ref(),
                &self.fallback_font_sources,
            );

            // Finish one-shot CE48 initialization before installing TitleMap.mps via
            // `boot()` so immediate save loads cannot be overwritten by CE48, cancelling
            // CE131 re-enters CE42 cleanly (`boot_map_active = true`), and engine services
            // (`CE261/269/270/271/63`) stay active for new games.
            fresh_game.prime_engine();
            fresh_game.sounds.clear();
            if fresh_game.boot().is_ok() {
                // Immediately halt any previously playing BGM/BGS/SE without depending on
                // queued sound commands on the old Game instance.
                self.audio_bridge.stop_all();

                self.restart_required = false;
                self.game.clear_message_history();
                fresh_game.previous_history = self.game.previous_history.take();
                self.game = fresh_game;
                self.render_bridge = RenderBridge::new();
                self.render_bridge.on_renderer_rebuilt();
                self.input
                    .set_key_config(self.game.live_settings().key_config);
                self.audio_bridge.pump_game_sounds(&mut self.game);
                self.idle_frames = 0;
                self.last_auto_saved_banner = false;
                self.overlay.bg_resume.checked = true;
                self.flight.record("save reload_after_transfer");
                self.overlay.show_toast("已重新加载存档", 2.2);
                return;
            }
        }

        if self.restart_required {
            self.overlay.modal = Some(ModalState::new(ModalKind::RestartRequired {
                detail: "存档已写入，请退出后重新启动，以加载新设置。".into(),
            }));
            return;
        }

        // Fallback when reconstructing Game fails: stop prior audio, refresh summaries,
        // reset to title (`boot()` + `prime_engine()`), and reclaim GPU atlas pages.
        self.audio_bridge.stop_all();
        self.game.invalidate_save_summaries();
        self.game.reset_to_title();
        self.game.prime_engine();
        self.render_bridge.on_renderer_rebuilt();
        self.input
            .set_key_config(self.game.live_settings().key_config);
        self.audio_bridge.pump_game_sounds(&mut self.game);
        self.idle_frames = 0;
        self.last_auto_saved_banner = false;
        self.overlay.bg_resume.checked = true;
        self.flight.record("save reload_after_transfer_fallback");
        self.overlay.show_toast("已重新加载存档", 2.2);
    }

    /// Returns `true` when the in-game save-page return-to-title ("结束") button is visible and clickable.
    #[must_use]
    pub fn save_return_button_visible(&self) -> bool {
        !self.game.on_title_screen()
            && self.game.save_grid_open()
            && !self.overlay.clean_view
            && !self.overlay.any_blocking_overlay()
    }

    /// Updates pointer hover state for the in-game save-page return-to-title ("结束") button.
    /// Returns `true` when the hover state changed.
    pub fn set_save_return_hovered(&mut self, hovered: bool) -> bool {
        let effective = hovered && self.save_return_button_visible();
        if self.save_return_hovered == effective {
            return false;
        }
        self.save_return_hovered = effective;
        true
    }

    /// Opens the return-to-title confirmation modal and engages `release_guard` so
    /// the triggering pointer press cannot bleed into the scene underneath.
    pub fn open_return_to_title_modal(&mut self) {
        if self.overlay.any_blocking_overlay() || self.game.on_title_screen() {
            return;
        }
        self.save_return_hovered = false;
        self.overwrite_guard.release_guard = true;
        self.input.clear_on_focus_loss();
        self.overlay.modal = Some(ModalState::new(ModalKind::ConfirmReturnToTitle));
    }

    /// Intercepts a left-click on an occupied CE131 save slot (save mode or title load mode),
    /// opening [`ModalKind::OverwriteSave`] or [`ModalKind::TitleLoadSlot`] and returning `true`
    /// if consumed.
    pub fn try_intercept_save_click(&mut self, logical_pos: [i32; 2]) -> bool {
        if !self.game.save_grid_open() || self.overlay.any_blocking_overlay() {
            return false;
        }
        let Some(hit) = self.game.save_slot_at(logical_pos[0], logical_pos[1]) else {
            return false;
        };
        self.intercept_save_slot_hit(hit)
    }

    /// Intercepts a keyboard Confirm press on an occupied CE131 save slot (save mode or title
    /// load mode), opening [`ModalKind::OverwriteSave`] or [`ModalKind::TitleLoadSlot`] and
    /// returning `true` if consumed.
    pub fn try_intercept_save_confirm(&mut self) -> bool {
        if !self.game.save_grid_open() || self.overlay.any_blocking_overlay() {
            return false;
        }
        let Some(hit) = self.game.selected_save_slot() else {
            return false;
        };
        self.intercept_save_slot_hit(hit)
    }

    fn intercept_save_slot_hit(&mut self, hit: SaveSlotHit) -> bool {
        if hit.occupied && hit.loading && self.game.on_title_screen() {
            let slot = u32::try_from(hit.slot).unwrap_or(0);
            self.overwrite_guard.pending_overwrite_center = None;
            self.overwrite_guard.confirmed_overwrite_click = None;
            self.overwrite_guard.release_guard = true;
            self.save_return_hovered = false;
            self.input.clear_on_focus_loss();
            self.overlay.modal = Some(ModalState::new(ModalKind::TitleLoadSlot { slot }));
            return true;
        }
        let Some(modal_kind) =
            self.overwrite_guard
                .begin_intercept(hit.slot, hit.center, hit.occupied, hit.loading)
        else {
            return false;
        };
        self.save_return_hovered = false;
        self.input.clear_on_focus_loss();
        self.overlay.modal = Some(ModalState::new(modal_kind));
        true
    }

    /// Releases rebuildable game asset/text/save-summary caches and reclaims
    /// non-pinned atlas pages under host memory pressure (e.g., Android `onTrimMemory`).
    pub fn trim_memory_caches(&mut self) {
        self.game
            .trim_memory_caches_with_atlas(self.render_bridge.atlas_mut());
        self.render_bridge.shrink_scratch_pixels();
    }

    /// Returns `true` while modal release-guard suppression is active.
    #[must_use]
    pub const fn release_guard_active(&self) -> bool {
        self.overwrite_guard.release_guard
    }

    /// Clears `release_guard` once no confirm key or left mouse button remains held.
    pub fn update_release_guard(&mut self, any_confirm_or_left_held: bool) {
        self.overwrite_guard
            .update_release_guard(any_confirm_or_left_held);
    }

    /// Advances one 60 Hz logic tick without submitting a GPU frame (used when `FpsTier`
    /// skips presentation on intermediate frames).
    pub fn step_logic_only(&mut self, had_input: bool) -> StepSummary {
        let (frame_us, active_input) = self.advance_logic_tick(had_input);
        let idle_throttled = self.update_idle_tracking(active_input, false);
        self.perf_collector.record_frame(frame_us, frame_us, 0, 0);
        StepSummary {
            frame_index: self.frame_index,
            frame_us,
            atlas_sync_us: 0,
            present_us: 0,
            uploaded_pages: 0,
            page_rebuilds: 0,
            sprite_count: 0,
            text_count: 0,
            quit_requested: self.game.quit_requested,
            idle_throttled,
            device_lost: false,
        }
    }

    /// Advances one 60 Hz logic frame, synchronizes audio and dirty atlas pages, submits
    /// the logical game scene and Pass 4 native-DPI shell overlays, and presents to `renderer`.
    /// Advances one 60 Hz logic frame, synchronizes audio and dirty atlas pages, submits
    /// the logical game scene and Pass 4 native-DPI shell overlays, and presents to `renderer`.
    pub fn step_and_render(
        &mut self,
        renderer: &mut Renderer,
        had_input: bool,
        viewport: ViewportTransform,
        touch_ripple: Option<([f32; 2], f32)>,
    ) -> StepSummary {
        let (frame_us, active_input) = self.advance_logic_tick(had_input);
        self.render_frame(
            renderer,
            viewport,
            touch_ripple,
            frame_us,
            active_input,
            true,
        )
    }

    /// Renders and presents the current game/shell state at `effective_target_fps`
    /// without advancing the fixed 60 Hz logic state machine (`Game::frame`).
    pub fn render_only(
        &mut self,
        renderer: &mut Renderer,
        viewport: ViewportTransform,
        touch_ripple: Option<([f32; 2], f32)>,
    ) -> StepSummary {
        self.render_frame(renderer, viewport, touch_ripple, 0, false, false)
    }

    pub(crate) fn present(&mut self, renderer: &mut Renderer) {
        renderer.present();
        if renderer.last_present_succeeded() {
            self.presented_frames += 1;
        }
    }

    fn render_frame(
        &mut self,
        renderer: &mut Renderer,
        viewport: ViewportTransform,
        touch_ripple: Option<([f32; 2], f32)>,
        frame_us: u64,
        active_input: bool,
        update_idle: bool,
    ) -> StepSummary {
        let render_started = Instant::now();
        renderer.set_eye_care(eye_care_mode_for(self.config.eye_care));
        self.perf_collector
            .note_render_backend(renderer.adapter_info().backend.to_str());
        renderer.set_scale_mode(self.config.scale_mode.to_render_mode());

        let perf: FramePerfSample =
            self.render_bridge
                .prepare_frame(&mut self.game, renderer, self.overlay.clean_view);

        if perf.device_lost {
            let idle_throttled = if update_idle {
                self.update_idle_tracking(
                    active_input,
                    touch_ripple.is_some() || self.gamepad_cursor_overlay.is_some(),
                )
            } else {
                self.idle_throttle_effective && self.idle_frames >= IDLE_THROTTLE_AFTER_FRAMES
            };
            return StepSummary {
                frame_index: self.frame_index,
                frame_us,
                atlas_sync_us: 0,
                present_us: 0,
                uploaded_pages: 0,
                page_rebuilds: 0,
                sprite_count: 0,
                text_count: 0,
                quit_requested: self.game.quit_requested,
                idle_throttled,
                device_lost: true,
            };
        }

        let logical_insets = quick_dock::safe_area_insets_logical(self.safe_area_insets, viewport);
        self.quick_dock.set_safe_area_insets_logical(logical_insets);
        let chrome = self.chrome_context();
        let mut ui = ui_render::build_ui_overlay_with_insets(
            &self.overlay,
            &self.config,
            self.game.message_history(),
            self.idle_throttle_effective,
            viewport,
            touch_ripple,
            chrome,
            logical_insets,
        );
        self.sync_quick_dock_state();
        if self.quick_dock.visible {
            quick_dock::append_quick_dock_sdf(&mut ui, &self.quick_dock, viewport);
        }
        if let Some((pos, alpha, pressed)) = self.gamepad_cursor_overlay {
            ui_render::append_gamepad_cursor(&mut ui, pos, alpha, pressed, viewport);
        }
        ui.submit_to_renderer(renderer);

        let present_started = Instant::now();
        self.present(renderer);
        let mut present_us = present_started.elapsed().as_micros() as u64;

        if (!self.cjk_fallback_attempted || !self.symbol_fallback_attempted)
            && self.render_bridge.has_missing_glyphs(renderer)
        {
            let touch_mode = self.opts.touch_mode;
            present_us = present_us.saturating_add(self.try_lazy_missing_glyph_fallbacks(
                renderer,
                &ui,
                || discover_lazy_cjk_fallback(touch_mode),
                font_loader::discover_windows_symbol_fallback,
            ));
        }

        self.perf_collector
            .record_presentation(render_started.elapsed());
        let idle_throttled = if update_idle {
            self.update_idle_tracking(
                active_input,
                touch_ripple.is_some() || self.gamepad_cursor_overlay.is_some(),
            )
        } else {
            self.idle_throttle_effective && self.idle_frames >= IDLE_THROTTLE_AFTER_FRAMES
        };

        let total_us = frame_us
            .saturating_add(perf.atlas_sync_us)
            .saturating_add(present_us);
        self.last_sprites = perf.sprite_count;
        self.last_texts = perf.text_count;
        if update_idle {
            self.perf_collector.record_frame(
                frame_us,
                total_us,
                u64::from(perf.uploaded_pages),
                u64::from(perf.page_rebuilds),
            );
            if self.opts.log_perf && total_us > PERF_SPIKE_THRESHOLD_US {
                println!(
                "perf-spike: frame={} total_us={} frame_us={} atlas_sync_us={} present_us={} uploaded_pages={} rebuilds={} sprites={} texts={}",
                self.frame_index,
                total_us,
                frame_us,
                perf.atlas_sync_us,
                present_us,
                perf.uploaded_pages,
                perf.page_rebuilds,
                perf.sprite_count,
                perf.text_count,
            );
            }
            if self.opts.log_perf && self.frame_index > 0 && self.frame_index.is_multiple_of(300) {
                let mem = self.render_bridge.memory_stats();
                let asset_cache_bytes = self.game.assets.cache_bytes();
                let (_, se_cache_bytes) = self.audio_bridge.se_cache_stats();
                println!(
                "perf-mem: frame={} live_gpu_pages={} gpu_atlas_bytes={} cpu_atlas_pixel_bytes={} oversized_pages={} scratch_pixels_cap={} asset_cache_bytes={} se_cache_bytes={}",
                self.frame_index,
                mem.live_gpu_pages,
                mem.gpu_atlas_bytes,
                mem.cpu_atlas_pixel_bytes,
                mem.oversized_pages,
                mem.scratch_pixels_cap,
                asset_cache_bytes,
                se_cache_bytes,
            );
            }
        }

        StepSummary {
            frame_index: self.frame_index,
            frame_us,
            atlas_sync_us: perf.atlas_sync_us,
            present_us,
            uploaded_pages: perf.uploaded_pages,
            page_rebuilds: perf.page_rebuilds,
            sprite_count: perf.sprite_count,
            text_count: perf.text_count,
            quit_requested: self.game.quit_requested,
            idle_throttled,
            device_lost: renderer.is_device_lost(),
        }
    }

    fn try_lazy_missing_glyph_fallbacks(
        &mut self,
        renderer: &mut Renderer,
        ui: &ui_render::UiOverlayFrame,
        discover_cjk: impl FnOnce() -> Option<PathBuf>,
        discover_symbol: impl FnOnce() -> Option<PathBuf>,
    ) -> u64 {
        let mut extra_present_us = 0u64;

        if !self.cjk_fallback_attempted && self.render_bridge.has_missing_glyphs(renderer) {
            self.cjk_fallback_attempted = true;
            if let Some(path) = discover_cjk() {
                extra_present_us = extra_present_us
                    .saturating_add(self.install_and_retry_fallback_font(renderer, ui, &path));
            }
        }

        if !self.symbol_fallback_attempted && self.render_bridge.has_missing_glyphs(renderer) {
            self.symbol_fallback_attempted = true;
            if let Some(path) = discover_symbol() {
                extra_present_us = extra_present_us
                    .saturating_add(self.install_and_retry_fallback_font(renderer, ui, &path));
            }
        }

        extra_present_us
    }

    fn install_and_retry_fallback_font(
        &mut self,
        renderer: &mut Renderer,
        ui: &ui_render::UiOverlayFrame,
        path: &Path,
    ) -> u64 {
        match self.try_install_fallback_font_path(renderer, path) {
            Ok(true) => {
                eprintln!("[wolf-shell] lazy fallback font loaded: {}", path.display());
                // Re-submit logical scene + Pass 4 UI and re-present immediately so
                // cleared text buffers redraw with the new fallback font on this frame.
                let _ = self.render_bridge.prepare_frame(
                    &mut self.game,
                    renderer,
                    self.overlay.clean_view,
                );
                ui.submit_to_renderer(renderer);
                let retry_started = Instant::now();
                self.present(renderer);
                retry_started.elapsed().as_micros() as u64
            }
            Ok(false) => 0,
            Err(err) => {
                eprintln!("[wolf-shell] lazy fallback font failed: {err}");
                0
            }
        }
    }

    fn advance_logic_tick(&mut self, had_input: bool) -> (u64, bool) {
        self.perf_collector.note_logic_wake(Instant::now());
        self.poll_pending_save_import();
        self.input
            .set_key_config(self.game.live_settings().key_config);
        let snap = self.input.consume_logic_frame_input();

        if self.opts.auto_new_game
            && !self.auto_new_game_done
            && self.game.on_title_screen()
            && self.game.choices_active()
        {
            self.game.set_choice_cursor(0);
            self.auto_new_game_done = true;
        }

        let blocking_overlay = self.save_io_blocked() || self.overlay.any_blocking_overlay();
        let mut replayed_overwrite = false;
        let mut ff_any_source_active = false;
        let frame_us = if blocking_overlay {
            // Pause `Game::frame()` while a blocking shell overlay (modal, quick settings,
            // backlog) is open so timed events, `auto_advance`, and playtime stay frozen.
            self.game.key_bits = 0;
            self.game.raw_keys.clear();
            self.game.mouse = [-1, -1];
            self.game.mouse_buttons = 0;
            self.game.wheel = 0;
            0
        } else {
            if let Some(center) = self.overwrite_guard.take_confirmed_click() {
                // Replay a 1-frame synthetic left click at the confirmed save slot's center
                // so CE131 executes its native save flow and updates System.sav metadata.
                replayed_overwrite = true;
                self.game.key_bits = 0;
                self.game.raw_keys.clear();
                self.game.mouse = center;
                self.game.mouse_buttons = MOUSE_LEFT;
                self.game.wheel = 0;
            } else if self.overwrite_guard.release_guard {
                let key_config = self.game.live_settings().key_config;
                let (key_bits, raw_keys, mouse_buttons) =
                    self.overwrite_guard.mask_guarded_input(&snap, &key_config);
                self.game.key_bits = key_bits;
                self.game.raw_keys.clear();
                self.game.raw_keys.extend_from_slice(&raw_keys);
                self.game.mouse = snap.mouse_pos;
                self.game.mouse_buttons = mouse_buttons;
                self.game.wheel = snap.wheel_delta;
            } else {
                self.game.key_bits = snap.key_bits;
                self.game.raw_keys.clear();
                self.game.raw_keys.extend_from_slice(&snap.raw_keys);
                self.game.mouse = snap.mouse_pos;
                self.game.mouse_buttons = snap.mouse_buttons;
                self.game.wheel = snap.wheel_delta;
            }

            let rebind_or_settings_active = self
                .game
                .vm
                .instances()
                .iter()
                .any(|instance| matches!(instance.event, 132 | 301 | 303));
            let ff = evaluate_fast_forward(FastForwardContext {
                hold_skip_active: snap.hold_skip_active,
                quick_dock_skip_active: self.touch_skip_active
                    || self.quick_dock.is_skip_requested(),
                gamepad_skip_held: self.gamepad_skip_held,
                message_active: self.game.message_active(),
                choices_active: self.game.choices_active(),
                overlay_open: false,
                save_ui_active: self.game.save_grid_open(),
                at_title: self.game.on_title_screen(),
                rebind_or_settings_active,
            });
            if ff.clear_latched_skip_toggle {
                self.touch_skip_active = false;
                self.quick_dock.suppress_skip();
            }
            ff_any_source_active = ff.any_source_active;

            let user_auto = self.game.auto_advance;
            self.game.auto_advance = effective_auto_advance(user_auto, ff);
            let frame_started = Instant::now();
            let _outcome = self.game.frame();
            let elapsed = frame_started.elapsed().as_micros() as u64;
            self.game.auto_advance = user_auto;
            elapsed
        };

        self.frame_index = self.frame_index.saturating_add(1);

        let retry = if blocking_overlay {
            None
        } else {
            self.retrying_slot.take()
        };
        let mut load_failed_this_frame = false;
        if let Some(failed_path) = self.game.take_load_failure() {
            load_failed_this_frame = true;
            let file_name = failed_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("存档");
            let is_bg_resume = file_name.eq_ignore_ascii_case(BG_RESUME_FILENAME);
            self.flight.record(&format!("load failed file={file_name}"));
            eprintln!("[wolf-shell] load failed: {}", failed_path.display());
            if is_bg_resume {
                self.overlay
                    .show_toast("恢复上次进度失败：存档可能已损坏", 3.5);
            } else if retry.as_ref() == Some(&failed_path) {
                self.overlay
                    .show_toast("已恢复备份，但重新读取存档失败", 4.0);
            } else if let Some(recovery) = SlotRecovery::prepare(
                &self.save_dir,
                &failed_path,
                self.overlay.bg_resume.pending_delete,
            ) {
                self.overwrite_guard.cancel();
                self.input.clear_on_focus_loss();
                self.touch_skip_active = false;
                self.overlay.modal = Some(ModalState::new(ModalKind::RecoverSaveSlot {
                    slot: recovery.slot,
                }));
                self.slot_recovery = Some(recovery);
            } else {
                self.overlay
                    .show_toast(format!("读取 {file_name} 失败，没有可用备份"), 3.5);
            }
        }

        if !blocking_overlay && self.overlay.bg_resume.pending_delete {
            self.overlay.bg_resume.pending_delete = false;
            if !load_failed_this_frame {
                self.delete_bg_resume_snapshot();
            }
        }

        self.audio_bridge.pump_game_sounds(&mut self.game);
        if self.frame_index == 1 {
            self.audio_bridge.prewarm_common_se();
        }

        if !blocking_overlay {
            let auto_banner = self.game.auto_saved_banner();
            if self.game.manual_saved() || auto_banner {
                self.delete_bg_resume_snapshot();
            }
            if auto_banner && !self.last_auto_saved_banner {
                if let Some(slot) = self.config.auto_save_slot {
                    self.overlay
                        .show_toast(format!("已自动保存到存档槽 {slot}"), 2.5);
                }
            }
            self.last_auto_saved_banner = auto_banner;
        }

        // Deferred one-time `_bg_resume.sav` check for `EntryMode::Boot` once splashes finish.
        if !self.save_io_blocked()
            && !self.headless
            && self.opts.frames.is_none()
            && self.opts.capture.is_none()
            && !self.opts.auto_new_game
            && !self.overlay.bg_resume.checked
            && self.game.on_title_screen()
            && self.overlay.modal.is_none()
        {
            probe_bg_resume_with_validation(&mut self.overlay, &mut self.flight, &self.save_dir);
        }

        self.overlay.tick(1.0 / 60.0);

        self.maybe_write_bench_state();

        let active_input = had_input
            || replayed_overwrite
            || ff_any_source_active
            || snap.key_bits != 0
            || snap.mouse_buttons != 0
            || snap.wheel_delta != 0
            || !snap.raw_keys.is_empty()
            || snap.hold_skip_active;
        (frame_us, active_input)
    }

    fn maybe_write_bench_state(&mut self) {
        let Some(path) = self.opts.bench_state_file.as_ref() else {
            return;
        };
        let on_title = self.game.on_title_screen();
        let save_grid_open = self.game.save_grid_open();
        let title_menu_ready = self.game.is_on_root_title_menu() || self.game.choices_active();
        let scene_epoch = self.game.scene_epoch();
        let phase = classify_bench_phase(on_title, title_menu_ready, save_grid_open);
        let key = (phase, on_title, scene_epoch);
        if self.last_bench_state_key == Some(key) {
            return;
        }
        self.last_bench_state_key = Some(key);
        let elapsed_ms = u64::try_from(self.opened_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let json =
            format_bench_state_json(phase, self.frame_index, on_title, elapsed_ms, scene_epoch);
        let _ = crate::config::write_text_atomic(path, &json);
    }

    fn update_idle_tracking(&mut self, active_input: bool, ripple_active: bool) -> bool {
        if !active_input
            && !self.overlay.any_blocking_overlay()
            && self.overlay.toast.is_none()
            && !ripple_active
            && self.game.can_idle_throttle()
        {
            self.idle_frames = self.idle_frames.saturating_add(1);
        } else {
            self.idle_frames = 0;
        }
        self.idle_throttle_effective && self.idle_frames >= IDLE_THROTTLE_AFTER_FRAMES
    }

    /// Executes the Android Back router with root-title distinction and applies the
    /// resulting shell or game action.
    pub fn handle_android_back(&mut self) -> AndroidBackOutcome {
        self.dispatch_android_back(self.game.is_on_root_title_menu())
    }

    fn dispatch_android_back(&mut self, on_root_title: bool) -> AndroidBackOutcome {
        use AndroidBackOutcome::*;
        let ctx = self.overlay.android_back_context();
        let outcome = match quick_dock::route_android_back_with_title(ctx, on_root_title) {
            ForwardCancelToGame if self.game.any_side_panel_open() => CloseSidePanel,
            ForwardCancelToGame
                if !self.game.on_title_screen()
                    && !self.game.save_grid_open()
                    && !self.game.in_submenu() =>
            {
                ConfirmReturnToTitle
            }
            action => action,
        };
        match outcome {
            CloseModal => {
                let _ = self.handle_modal_decision(ModalDecision::Cancel);
            }
            CloseQuickSettings => self.overlay.quick_settings.close(),
            CloseBacklog => self.overlay.backlog.close(),
            ExitCleanView => {
                self.restore_clean_view();
            }
            CloseSidePanel => {
                self.game.close_side_panels();
            }
            ConfirmReturnToTitle => self.open_return_to_title_modal(),
            ConfirmQuit => {
                self.overwrite_guard.release_guard = true;
                self.input.clear_on_focus_loss();
                self.overlay.modal = Some(ModalState::new(ModalKind::ConfirmQuit));
            }
            ForwardCancelToGame => {
                self.input.latch_escape_cancel();
            }
        }
        self.sync_quick_dock_state();
        outcome
    }

    /// Only a free map may request a return to the title via Escape.
    pub fn handle_escape(&mut self) -> EscapeAction {
        let on_root_title = self.game.is_on_root_title_menu();
        let ctx = self.overlay.escape_context(
            self.game.in_submenu(),
            self.game.save_grid_open(),
            self.game.on_title_screen(),
        );
        let action = route_escape_with_root_title(ctx, on_root_title);
        match action {
            EscapeAction::CloseModal => {
                let _ = self.handle_modal_decision(ModalDecision::Cancel);
            }
            EscapeAction::CloseQuickSettings => {
                self.overlay.quick_settings.close();
                self.sync_quick_dock_state();
            }
            EscapeAction::CloseBacklog => {
                self.overlay.backlog.close();
            }
            EscapeAction::ExitCleanView => {
                self.restore_clean_view();
            }
            EscapeAction::ForwardCancelToGame => {
                self.input.latch_escape_cancel();
            }
            EscapeAction::OpenQuickSettings => {
                self.toggle_quick_settings();
            }
            EscapeAction::ConfirmReturnToTitle => self.open_return_to_title_modal(),
        }
        action
    }

    /// Applies a single quick-settings mutation to config, game, renderer, and disk.
    pub fn apply_quick_settings_change(
        &mut self,
        change: QuickSettingsChange,
        renderer: Option<&mut Renderer>,
    ) {
        match change {
            QuickSettingsChange::EyeCare(preset) => {
                self.config.eye_care = preset;
                self.cli_overrides.clear_eye_care();
                self.overlay.quick_settings.eye_care = preset;
                if let Some(r) = renderer {
                    r.set_eye_care(eye_care_mode_for(preset));
                }
            }
            QuickSettingsChange::ScaleMode(preset) => {
                self.config.scale_mode = preset;
                self.cli_overrides.clear_scale();
                self.overlay.quick_settings.scale_mode = preset;
                if let Some(r) = renderer {
                    r.set_scale_mode(preset.to_render_mode());
                }
            }
            QuickSettingsChange::AutoSaveSlot(slot) => {
                self.config.auto_save_slot = slot;
                self.overlay.quick_settings.auto_save_slot = slot;
                if !self.headless && self.opts.capture.is_none() && !self.opts.auto_new_game {
                    self.game.set_auto_save_slot(slot);
                }
            }
            QuickSettingsChange::RememberWindow(enabled) => {
                self.config.remember_window = enabled;
                self.overlay.quick_settings.remember_window = enabled;
            }
            QuickSettingsChange::TouchDock(visible) => {
                self.config.dock_visible = visible;
                self.overlay.quick_settings.dock_visible = visible;
                self.sync_quick_dock_state();
            }
            QuickSettingsChange::IdleThrottle(enabled) => {
                self.config.idle_throttle = Some(enabled);
                self.overlay.quick_settings.idle_throttle = enabled;
                self.idle_throttle_effective = enabled;
                if !enabled {
                    self.idle_frames = 0;
                }
            }
            QuickSettingsChange::FpsCap(fps) => {
                self.apply_target_fps_selection(fps);
            }
        }
        self.save_config_best_effort();
    }

    /// Resolves the active modal dialog. Returns `true` when the shell should exit cleanly.
    pub fn handle_modal_decision(&mut self, decision: ModalDecision) -> bool {
        if self.restart_required {
            return decision == ModalDecision::Confirm;
        }
        if self.save_io_blocked() {
            return false;
        }
        let Some(modal) = self.overlay.modal.take() else {
            return false;
        };
        let recovery = self.slot_recovery.take();
        // A headless session can still be driven through the modal API by a host.
        if self.save_lock.is_none()
            && decision == ModalDecision::Confirm
            && matches!(
                modal.kind,
                ModalKind::OverwriteSave { .. }
                    | ModalKind::RecoverSaveSlot { .. }
                    | ModalKind::ConfirmDeleteSave { .. }
                    | ModalKind::ConfirmSaveImport { .. }
            )
        {
            let lease = SaveDirLock::acquire(&self.save_dir).and_then(|lease| {
                if save_transfer::recovery_pending(&self.save_dir)? {
                    return Err("有未完成的导入，请先重新启动恢复存档。".into());
                }
                Ok(lease)
            });
            match lease {
                Ok(lease) => self.save_lock = Some(lease),
                Err(err) => {
                    self.prepared_import = None;
                    self.cleanup_active_saf_import_file();
                    self.overwrite_guard.cancel();
                    self.overlay.show_toast(err, 4.0);
                    return false;
                }
            }
        }
        match (modal.kind, decision) {
            (ModalKind::RecoverSaveSlot { slot }, decision) => {
                self.overwrite_guard.cancel();
                self.input.clear_on_focus_loss();
                if decision != ModalDecision::Confirm {
                    return false;
                }
                let Some(plan) = recovery.filter(|p| p.slot == slot) else {
                    self.overlay.show_toast("恢复请求已失效，请重新读档", 4.0);
                    return false;
                };
                if let Err(err) = plan.restore(&self.save_dir) {
                    self.overlay.show_toast(format!("恢复存档失败：{err}"), 4.0);
                    return false;
                }
                self.game.invalidate_save_summaries();
                self.flight.record(&format!("load recover_slot={slot:02}"));
                if self.game.request_load(&plan.path).is_ok() {
                    self.overlay.bg_resume.pending_delete = plan.delete_bg_on_success;
                    self.retrying_slot = Some(plan.path);
                } else {
                    self.overlay
                        .show_toast("已恢复备份，但无法重新读取存档", 4.0);
                }
                false
            }
            (ModalKind::RecoverBgResume { path }, ModalDecision::Confirm) => {
                if let Err(err) = validate_bg_resume_file(&path) {
                    self.overlay.bg_resume.pending_delete = false;
                    self.delete_bg_resume_snapshot();
                    self.flight.record("load bg_resume_corrupt");
                    eprintln!("[wolf-shell] corrupt _bg_resume.sav rejected: {err}");
                    self.overlay.show_toast("恢复上次进度失败：存档已损坏", 3.5);
                    return false;
                }
                // Keep `_bg_resume.sav` on disk until the queued `request_load` commits cleanly in `Game::frame()`.
                self.overlay.bg_resume.pending_delete = true;
                self.flight.record("load bg_resume");
                if self.game.request_load(&path).is_err() {
                    self.overlay.bg_resume.pending_delete = false;
                    self.overlay.show_toast("恢复上次进度失败", 2.5);
                }
                false
            }
            (ModalKind::RecoverBgResume { .. }, ModalDecision::Cancel) => {
                self.overlay.bg_resume.pending_delete = false;
                self.delete_bg_resume_snapshot();
                false
            }
            (ModalKind::ConfirmReturnToTitle, ModalDecision::Confirm) => {
                self.touch_skip_active = false;
                self.delete_bg_resume_snapshot();
                self.game.trigger_return_to_title();
                self.flight.record("title return_to_title");
                false
            }
            (ModalKind::ConfirmQuit, ModalDecision::Confirm) => {
                self.shutdown_clean_with_reason("quit_requested");
                true
            }
            (ModalKind::OverwriteSave { slot, .. }, ModalDecision::Confirm) => {
                if self.overwrite_guard.confirm() {
                    // Defer `_bg_resume.sav` cleanup until `self.game.manual_saved()` confirms the replayed click saved cleanly.
                    self.flight
                        .record(&format!("save overwrite_confirm slot={slot:02}"));
                    self.overlay
                        .show_toast(format!("已确认覆盖存档槽 {slot:02}"), 2.0);
                } else {
                    let path = self.save_dir.join(format!("SaveData{slot:02}.sav"));
                    match self.game.save_to(&path) {
                        Ok(_) => {
                            self.delete_bg_resume_snapshot();
                            self.overlay
                                .show_toast(format!("已确认覆盖存档槽 {slot:02}"), 2.0);
                        }
                        Err(_) => {
                            self.overlay.show_toast("保存失败", 2.5);
                        }
                    }
                }
                false
            }
            (ModalKind::OverwriteSave { slot, .. }, ModalDecision::Secondary) => {
                self.overwrite_guard.cancel();
                self.input.clear_on_focus_loss();
                self.touch_skip_active = false;
                let path = self.save_dir.join(format!("SaveData{slot:02}.sav"));
                self.flight.record(&format!("load save_slot={slot:02}"));
                if self.game.request_load(&path).is_err() {
                    self.overlay.show_toast("读取存档失败", 2.5);
                }
                false
            }
            (ModalKind::OverwriteSave { .. }, ModalDecision::Cancel) => {
                self.overwrite_guard.cancel();
                self.input.clear_on_focus_loss();
                false
            }
            (ModalKind::TitleLoadSlot { slot }, ModalDecision::Confirm) => {
                self.overwrite_guard.cancel();
                self.input.clear_on_focus_loss();
                self.touch_skip_active = false;
                let path = self.save_dir.join(format!("SaveData{slot:02}.sav"));
                self.flight.record(&format!("load save_slot={slot:02}"));
                // Defer `_bg_resume.sav` deletion until the queued load succeeds in `Game::frame()`.
                self.overlay.bg_resume.pending_delete = true;
                if self.game.request_load(&path).is_err() {
                    self.overlay.bg_resume.pending_delete = false;
                    self.overlay.show_toast("读取存档失败", 2.5);
                }
                false
            }
            (ModalKind::TitleLoadSlot { slot }, ModalDecision::Secondary) => {
                self.overwrite_guard.release_guard = true;
                self.input.clear_on_focus_loss();
                self.overlay.modal = Some(ModalState::new(ModalKind::ConfirmDeleteSave { slot }));
                false
            }
            (ModalKind::TitleLoadSlot { .. }, ModalDecision::Cancel) => {
                self.overwrite_guard.cancel();
                self.input.clear_on_focus_loss();
                false
            }
            (ModalKind::ConfirmDeleteSave { slot }, ModalDecision::Confirm) => {
                self.overwrite_guard.cancel();
                self.input.clear_on_focus_loss();
                if slot >= 1 {
                    let path = self.save_dir.join(format!("SaveData{slot:02}.sav"));
                    match fs::remove_file(&path) {
                        Ok(()) => {
                            self.game.invalidate_save_summaries();
                            self.flight.record(&format!("save delete slot={slot:02}"));
                            self.overlay
                                .show_toast(format!("已删除存档槽 {slot:02}"), 2.0);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            self.game.invalidate_save_summaries();
                            self.overlay
                                .show_toast(format!("存档槽 {slot:02} 不存在"), 2.0);
                        }
                        Err(_) => {
                            self.overlay.show_toast("删除存档失败", 2.5);
                        }
                    }
                } else {
                    self.overlay.show_toast("删除存档失败", 2.5);
                }
                false
            }
            (ModalKind::ConfirmDeleteSave { .. }, ModalDecision::Cancel) => {
                self.overwrite_guard.cancel();
                self.input.clear_on_focus_loss();
                false
            }
            (ModalKind::ConfirmSaveImport { .. }, ModalDecision::Confirm) => {
                let Some(plan) = self.prepared_import.take() else {
                    return false;
                };
                self.overwrite_guard.release_guard = true;
                self.input.clear_on_focus_loss();
                let save_dir = self.save_dir.clone();
                let config_dir = self.config_dir.clone();
                let active_saf_path = self.active_saf_import_path.take();
                let (tx, rx) = mpsc::channel();
                match thread::Builder::new()
                    .name("wolf-save-import".to_owned())
                    .spawn(move || {
                        let res = plan.apply_confirmed(&save_dir);
                        if let Some(saf_path) = active_saf_path {
                            if saf_path.is_file() {
                                let _ = fs::remove_file(&saf_path);
                            }
                        }
                        cleanup_saf_import_staged_files_in(&config_dir);
                        let _ = tx.send(res);
                    }) {
                    Ok(handle) => {
                        self.pending_save_import = Some(PendingSaveImport {
                            rx,
                            handle: Some(handle),
                        });
                        self.overlay.show_toast("正在导入存档…", 30.0);
                    }
                    Err(err) => {
                        self.active_saf_import_path = None;
                        cleanup_saf_import_staged_files_in(&self.config_dir);
                        self.overwrite_guard.release_guard = false;
                        self.overlay
                            .show_toast(format!("导入失败：无法启动后台线程 ({err})"), 3.5);
                    }
                }
                false
            }
            (
                ModalKind::SelectSavImportTarget {
                    source_path,
                    target_index,
                },
                ModalDecision::Confirm,
            ) => {
                self.overwrite_guard.release_guard = true;
                self.input.clear_on_focus_loss();
                let target = match target_index {
                    0 => SaveTarget::System,
                    1..=4 => SaveTarget::Slot(target_index as u32),
                    _ => SaveTarget::Slot(1),
                };
                let plan =
                    save_transfer::PreparedImport::single(&self.save_dir, target, &source_path);
                self.show_import_preview(source_path, plan);
                false
            }
            (
                ModalKind::ConfirmSaveImport { .. } | ModalKind::SelectSavImportTarget { .. },
                ModalDecision::Cancel,
            ) => {
                self.prepared_import = None;
                self.cleanup_active_saf_import_file();
                cleanup_saf_import_staged_files_in(&self.config_dir);
                self.overwrite_guard.cancel();
                false
            }
            (
                ModalKind::SaveTransferDone {
                    can_restart: true, ..
                },
                ModalDecision::Confirm,
            ) => {
                self.reload_after_save_transfer();
                false
            }
            (
                ModalKind::SaveTransferDone {
                    can_restart: false, ..
                },
                ModalDecision::Confirm,
            ) => {
                self.overwrite_guard.release_guard = true;
                false
            }
            (ModalKind::RestartRequired { .. }, ModalDecision::Confirm) => true,
            (_, ModalDecision::Cancel | ModalDecision::Secondary) => {
                self.overwrite_guard.cancel();
                false
            }
        }
    }

    const CLEAN_VIEW_HINT: &'static str = "隐藏界面（按键或点击恢复）";

    pub(crate) fn can_hide_ui(&self) -> bool {
        !self.overlay.any_blocking_overlay()
            && !self.game.on_title_screen()
            && !self.game.save_grid_open()
            && !self.game.in_submenu()
    }

    pub(crate) fn restore_clean_view(&mut self) -> bool {
        if !self.overlay.clean_view || self.overlay.any_blocking_overlay() {
            return false;
        }
        self.overlay.clean_view = false;
        self.reset_clean_view_input();
        true
    }

    fn reset_clean_view_input(&mut self) {
        // A queued pointer handoff can outlive both edges of the restoring press.
        self.input.clear_on_focus_loss();
        self.input.set_mouse_pos([-1, -1]);
        self.set_gamepad_skip_held(false);
        self.set_gamepad_cursor_overlay(None);
        if self
            .overlay
            .toast
            .as_ref()
            .is_some_and(|toast| toast.message == Self::CLEAN_VIEW_HINT)
        {
            self.overlay.toast = None;
        }
        self.sync_quick_dock_state();
    }

    /// Returns whether clean view is active after the request.
    pub fn toggle_clean_view(&mut self) -> bool {
        if self.overlay.clean_view {
            self.restore_clean_view();
        } else if self.can_hide_ui() {
            self.overlay.clean_view = true;
            self.reset_clean_view_input();
            self.overlay.show_toast(Self::CLEAN_VIEW_HINT, 1.8);
        }
        self.overlay.clean_view
    }

    /// Opens the current session's dialogue backlog, including completed scenes.
    pub fn open_backlog(&mut self) {
        if self.overlay.modal.is_some() || self.overlay.quick_settings.open {
            return;
        }
        let lines = self
            .game
            .previous_history
            .iter()
            .flatten()
            .chain(self.game.message_history().iter().map(|msg| &msg.text));
        self.overlay.backlog.open_lines(lines);
        self.input.clear_on_focus_loss();
    }

    /// Toggles the dialogue backlog overlay (`L`).
    pub fn toggle_backlog(&mut self) -> bool {
        if self.overlay.modal.is_some() || self.overlay.quick_settings.open {
            return false;
        }
        if self.overlay.backlog.open {
            self.overlay.backlog.close();
            false
        } else {
            self.open_backlog();
            true
        }
    }

    /// Toggles the 6-row quick-settings overlay (`F2`).
    pub fn toggle_quick_settings(&mut self) -> bool {
        if self.overlay.modal.is_some() {
            return false;
        }
        if self.overlay.quick_settings.open {
            self.overlay.quick_settings.close();
            self.sync_quick_dock_state();
            false
        } else {
            self.overlay.backlog.close();
            self.overlay.quick_settings = QuickSettingsState::from_config_for_mode(
                &self.config,
                self.idle_throttle_effective,
                self.opts.touch_mode,
            );
            self.overlay
                .quick_settings
                .set_fps_cap_state(self.target_fps_tiers.clone(), self.effective_target_fps);
            self.overlay.quick_settings.open();
            self.sync_quick_dock_state();
            self.input.clear_on_focus_loss();
            true
        }
    }

    /// Cycles presentation target FPS through the current platform/display tiers
    /// (same tiers and values as the QuickSettings `帧率上限` row) and shows a toast.
    pub fn cycle_fps_tier(&mut self) -> FpsTier {
        let next = next_fps_in_tiers(&self.target_fps_tiers, self.effective_target_fps);
        self.apply_target_fps_selection(next);
        self.save_config_best_effort();
        self.config.fps_tier
    }

    /// Updates available FPS tiers from the current monitor/display modes; clamps
    /// effective FPS without overwriting the saved `target_fps` preference.
    pub fn set_available_fps_tiers(&mut self, mut tiers: Vec<u32>) {
        tiers.retain(|&t| t > 0);
        tiers.sort_unstable();
        tiers.dedup();
        if tiers.is_empty() {
            tiers.push(60);
        }
        if tiers != self.target_fps_tiers {
            self.target_fps_tiers = tiers;
            self.recompute_frame_rate();
        }
    }

    /// Monotonic generation counter for frame-rate setting changes.
    #[must_use]
    pub const fn target_fps_generation(&self) -> u64 {
        self.frame_rate_generation
    }

    /// Drains a one-shot informational toast queued by QuickSettings (e.g. 60 Hz limit hint).
    pub fn drain_quick_settings_pending_toast(&mut self) {
        if let Some(msg) = self.overlay.quick_settings.take_pending_toast() {
            self.overlay.show_toast(msg, 1.8);
        }
    }

    fn apply_target_fps_selection(&mut self, fps: u32) {
        self.config.target_fps = RefreshCap::from_hz(fps).unwrap_or(RefreshCap::Auto);
        self.config.fps_tier = FpsTier::High;
        self.cli_overrides.clear_fps_tier();
        self.recompute_frame_rate();
        self.overlay
            .quick_settings
            .set_fps_cap_state(self.target_fps_tiers.clone(), self.effective_target_fps);
        self.overlay
            .show_toast(format!("帧率上限：{} FPS", self.effective_target_fps), 1.8);
    }

    fn recompute_frame_rate(&mut self) {
        let res = resolve_frame_rate(
            host_refresh_platform(),
            &self.target_fps_tiers,
            self.config.target_fps,
            self.config.fps_tier,
            self.cli_overrides.fps_tier,
            self.fps_tier_explicit_in_file,
            self.explicit_config_dir,
        );
        let panel_tiers_match = self.overlay.quick_settings.fps_tiers == self.target_fps_tiers
            && self.overlay.quick_settings.fps_cap == res.target_fps;
        let changed = self.effective_target_fps != res.target_fps
            || self.fps_power_saving_stride != res.stride
            || !panel_tiers_match;
        self.effective_target_fps = res.target_fps;
        self.fps_power_saving_stride = res.stride;
        self.overlay
            .quick_settings
            .set_fps_cap_state(self.target_fps_tiers.clone(), res.target_fps);
        if changed {
            self.frame_rate_generation = self.frame_rate_generation.saturating_add(1);
        }
    }

    /// Cycles the scaling preset (`Integer -> FitNearest -> FitLinear -> Integer`) and shows a toast.
    pub fn cycle_scale_mode(&mut self, renderer: Option<&mut Renderer>) -> ScalePreset {
        let next = self.config.scale_mode.next();
        self.apply_quick_settings_change(QuickSettingsChange::ScaleMode(next), renderer);
        let label = match next {
            ScalePreset::Integer => "整数缩放",
            ScalePreset::FitNearest => "锐利铺满",
            ScalePreset::FitLinear => "柔和铺满",
        };
        self.overlay.show_toast(format!("画面缩放：{label}"), 1.8);
        next
    }

    /// Handles window focus loss or OS suspension: clears held/latched input, pauses audio,
    /// and optionally writes `_bg_resume.sav` when mid-gameplay.
    pub fn on_focus_lost(&mut self, save_bg_resume: bool) {
        self.perf_collector.discard_pending_input();
        self.input.clear_on_focus_loss();
        self.quick_dock.reset_input();
        self.audio_bridge.pause();
        if save_bg_resume {
            self.save_bg_resume_snapshot();
        }
    }

    /// Cleans up any stale `_bg_resume.sav` upon returning to foreground without modifying
    /// audio pause state (used by the event loop before calling its unified audio sync).
    pub fn on_focus_gained_deferred_audio(&mut self) {
        let recovering_bg = !self.overlay.bg_resume.checked
            || self.overlay.bg_resume.pending_delete
            || matches!(
                self.overlay.modal.as_ref().map(|m| &m.kind),
                Some(ModalKind::RecoverBgResume { .. })
            );
        if !recovering_bg {
            self.delete_bg_resume_snapshot();
        }
    }

    /// Handles window focus gain or OS resume: cleans stale `_bg_resume.sav` and resumes audio.
    pub fn on_focus_gained(&mut self) {
        self.on_focus_gained_deferred_audio();
        self.audio_bridge.resume();
    }

    /// Persists dirty `System.sav` settings (volume and key bindings) and `frontend.cfg`
    /// without marking clean exit (called during OS suspension as well as shutdown).
    pub fn persist_dirty_settings(&mut self) {
        if self.save_lock.is_some()
            && !self.restart_required
            && self.pending_save_import.is_none()
            && !self.headless
            && self.opts.capture.is_none()
            && self.game.settings_dirty()
        {
            let _ = self.game.save_system_settings();
        }
        self.save_config_best_effort();
    }

    /// Returns `true` while a background save import worker is running.
    #[must_use]
    pub const fn has_pending_save_import(&self) -> bool {
        self.pending_save_import.is_some()
    }

    /// Polls the background save import worker, updating modal/toast state when done.
    ///
    /// Returns `true` when an in-flight import completed on this poll.
    pub fn poll_pending_save_import(&mut self) -> bool {
        let Some(mut pending) = self.pending_save_import.take() else {
            return false;
        };
        match pending.rx.try_recv() {
            Ok(res) => {
                if let Some(handle) = pending.handle.take() {
                    let _ = handle.join();
                }
                self.apply_import_result(res);
                true
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.pending_save_import = Some(pending);
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                if let Some(handle) = pending.handle.take() {
                    let _ = handle.join();
                }
                self.restart_required = true;
                self.overlay.modal = Some(ModalState::new(ModalKind::RestartRequired {
                    detail: "导入中断，请保留备份并重启。".into(),
                }));
                true
            }
        }
    }

    fn apply_import_result(&mut self, res: Result<save_transfer::TransferReport, String>) {
        self.overlay.toast = None;
        match res {
            Ok(report) => {
                self.restart_required = true;
                self.reload_after_save_transfer();
                if self.restart_required {
                    return;
                }
                self.overlay.toast = None;
                self.flight.record(&format!(
                    "save import written={} removed={}",
                    report.written_files.len(),
                    report.removed_files.len()
                ));
                let mut detail = format!("已导入 {} 个存档文件。", report.written_files.len());
                if !report.removed_files.is_empty() {
                    detail.push_str(&format!(
                        " 已清理 {} 个旧槽位。",
                        report.removed_files.len()
                    ));
                }
                if let Some(name) = report
                    .backup_dir
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                {
                    detail.push_str(&format!("\n原存档已备份至 {name}。"));
                }
                self.overlay.modal = Some(ModalState::new(ModalKind::SaveTransferDone {
                    title: "导入完成".to_owned(),
                    detail,
                    can_restart: false,
                }));
            }
            Err(err) => {
                self.overwrite_guard.release_guard = false;
                if save_transfer::recovery_pending(&self.save_dir).unwrap_or(true) {
                    self.restart_required = true;
                    self.overlay.modal = Some(ModalState::new(ModalKind::RestartRequired {
                        detail: format!("请保留存档同级的 Save-backup-* 并退出重启。\n{err}"),
                    }));
                } else {
                    self.overlay.show_toast(format!("导入失败：{err}"), 4.5);
                }
            }
        }
    }

    /// Persists settings, cleans temporary/background-resume files, and records a clean
    /// shutdown marker in `flight_recorder.log` with an explicit reason tag. Idempotent.
    pub fn shutdown_clean_with_reason(&mut self, reason: &str) {
        if self.shutdown_done {
            return;
        }
        if reason == "device_lost_exhausted" {
            self.save_bg_resume_snapshot();
        }
        self.shutdown_done = true;
        self.perf_collector.note_exit_reason(reason);
        if self.write_bench_json_if_requested().is_err() {
            self.flight.record("diagnostic report unavailable");
        }

        // Worker applies confirmed plans without acquiring `SaveDirLock`, so joining
        // before cleanup and before releasing `save_lock` cannot deadlock on the lock.
        if let Some(pending) = self.pending_save_import.take() {
            pending.join();
            // The old Game has never seen the worker's final System.sav.
            self.restart_required = true;
        }
        if !self.restart_required && !self.headless && reason != "device_lost_exhausted" {
            delete_bg_resume_files_in(&self.save_dir);
        }
        self.cleanup_active_saf_import_file();
        if let Some(PendingSafAction::Export { staged_path, .. }) = self.pending_saf_action.pop() {
            if staged_path.is_file() {
                let _ = fs::remove_file(&staged_path);
            }
        }
        let _ = sweep_saf_staging_files(&self.config_dir);
        self.persist_dirty_settings();
        self.flight.record(&format!("shutdown reason={reason}"));
        self.flight.mark_clean_exit();
        self.save_lock = None;
    }

    /// Persists settings, cleans temporary/background-resume files, and records a clean
    /// shutdown marker in `flight_recorder.log`. Idempotent across multiple calls.
    pub fn shutdown_clean(&mut self) {
        self.shutdown_clean_with_reason("clean_exit");
    }

    /// Saves `frontend.cfg` atomically when running interactively or when `--config-dir`
    /// was explicitly supplied, preserving persisted values for untouched CLI overrides.
    pub fn save_config_best_effort(&self) {
        if !self.headless || self.opts.config_dir.is_some() {
            let merged = self
                .cli_overrides
                .merge_for_save(&self.persisted_config, &self.config);
            let _ = merged.save_atomic(&self.config_dir.join(CONFIG_FILENAME));
        }
    }

    pub(crate) fn save_bg_resume_snapshot(&mut self) {
        if self.save_io_blocked()
            || self.headless
            || self.game.on_title_screen()
            || self.game.save_grid_open()
        {
            return;
        }
        // The save grid shares the return prompt. Only a free map with no queued I/O is safe.
        if self.overlay.modal.as_ref().is_some_and(|modal| {
            !matches!(modal.kind, ModalKind::ConfirmReturnToTitle)
                || self.game.in_submenu()
                || self.overlay.bg_resume.pending_delete
                || self.retrying_slot.is_some()
                || self.overwrite_guard.confirmed_overwrite_click.is_some()
        }) {
            return;
        }
        if fs::create_dir_all(&self.save_dir).is_err() {
            return;
        }
        let path = self.save_dir.join(BG_RESUME_FILENAME);
        if self.game.save_to(&path).is_ok() {
            self.flight.record("save bg_resume");
        }
    }

    fn delete_bg_resume_snapshot(&self) {
        if !self.save_io_blocked() && self.save_lock.is_some() {
            delete_bg_resume_files_in(&self.save_dir);
        }
    }

    /// Builds a finalized [`BenchReport`] from the session's accumulated timing,
    /// atlas, cache, and process RSS telemetry.
    #[must_use]
    pub fn build_bench_report(&mut self) -> BenchReport {
        let atlas_pages = self.render_bridge.atlas().page_count();
        let asset_cache_bytes = self.game.assets.cache_bytes();
        self.perf_collector.finish(
            self.opts.entry.as_str(),
            atlas_pages,
            self.last_sprites,
            self.last_texts,
            asset_cache_bytes,
        )
    }

    pub fn note_input_received(&mut self, now: Instant) {
        self.perf_collector.note_input_received(now);
    }

    pub fn discard_pending_input(&mut self) {
        self.perf_collector.discard_pending_input();
    }

    pub fn finish_diagnostics(&mut self, reason: &str) -> Result<Option<PathBuf>, String> {
        self.perf_collector.note_exit_reason(reason);
        self.write_bench_json_if_requested()
    }

    /// Writes a [`BenchReport`] JSON file when `--bench-json <path>` was configured.
    pub fn write_bench_json_if_requested(&mut self) -> Result<Option<PathBuf>, String> {
        let Some(path) = self.opts.bench_json.clone() else {
            return Ok(None);
        };
        let report = self.build_bench_report();
        report.write_json(&path)?;
        Ok(Some(path))
    }

    fn finish_bench_report_and_write(&mut self) -> Result<(BenchReport, Option<PathBuf>), String> {
        let report = self.build_bench_report();
        let written_path = if let Some(path) = self.opts.bench_json.clone() {
            report.write_json(&path)?;
            Some(path)
        } else {
            None
        };
        Ok((report, written_path))
    }

    /// Runs a self-contained offscreen bench/capture session for `opts.frames.unwrap_or(120)`
    /// frames, returning structured [`crate::lifecycle::ExitReason`] classification on failure.
    pub fn run_headless_detailed(
        opts: &LaunchOptions,
    ) -> Result<HeadlessReport, (crate::lifecycle::ExitReason, String)> {
        let mut session = Self::open(opts, true)
            .map_err(|err| (crate::lifecycle::ExitReason::SessionOpenError, err))?;

        crate::lifecycle::set_stage("renderer_init_begin");
        session.flight.record("renderer_init_begin");
        let mut renderer = match Renderer::new_offscreen() {
            Ok(renderer) => renderer,
            Err(err) => {
                session.shutdown_clean_with_reason("renderer_init_error");
                return Err((
                    crate::lifecycle::ExitReason::RendererInitError,
                    format!("offscreen renderer init failed: {err}"),
                ));
            }
        };
        crate::lifecycle::set_stage("renderer_init_done");
        session.flight.record(&format!(
            "renderer_init_done backend={}",
            renderer.adapter_info().backend.to_str()
        ));
        session.install_renderer_font(&mut renderer);

        let viewport = ViewportTransform::identity();
        let completion_reason = session.run_headless_frames(|session| {
            session.step_and_render(&mut renderer, false, viewport, None)
        });

        let captured_path = if let Some(path) = opts.capture.clone() {
            let capture_res: Result<PathBuf, String> = (|| {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    fs::create_dir_all(parent).map_err(|err| {
                        format!(
                            "cannot create capture parent directory {}: {err}",
                            parent.display()
                        )
                    })?;
                }
                let rgba = renderer
                    .capture_rgba_filtered()
                    .map_err(|err| format!("framebuffer readback failed: {err}"))?;
                image::save_buffer(&path, &rgba, LOGICAL_W, LOGICAL_H, image::ColorType::Rgba8)
                    .map_err(|err| format!("cannot save capture PNG {}: {err}", path.display()))?;
                Ok(path)
            })();
            match capture_res {
                Ok(saved) => Some(saved),
                Err(err) => {
                    session.shutdown_clean_with_reason("event_loop_error");
                    return Err((crate::lifecycle::ExitReason::EventLoopError, err));
                }
            }
        } else {
            None
        };

        session
            .perf_collector
            .note_render_backend(renderer.adapter_info().backend.to_str());
        session.finish_headless(
            completion_reason,
            renderer.atlas_page_count(),
            captured_path,
        )
    }

    fn run_headless_frames(
        &mut self,
        mut step: impl FnMut(&mut Self) -> StepSummary,
    ) -> &'static str {
        for frame in 0..self.opts.frames.unwrap_or(120) {
            let summary = step(self);
            if frame == 0 {
                crate::lifecycle::set_stage("first_frame_done");
                self.flight.record("first_frame_done");
            }
            if summary.quit_requested {
                return "quit_requested";
            }
        }
        if self.opts.frames.is_some() {
            "frames_limit"
        } else {
            "clean_exit"
        }
    }

    fn finish_headless(
        &mut self,
        completion_reason: &str,
        atlas_pages: usize,
        captured_path: Option<PathBuf>,
    ) -> Result<HeadlessReport, (crate::lifecycle::ExitReason, String)> {
        self.perf_collector.note_exit_reason(completion_reason);
        let (bench, bench_json_path) = match self.finish_bench_report_and_write() {
            Ok(res) => res,
            Err(err) => {
                self.shutdown_clean_with_reason("event_loop_error");
                return Err((crate::lifecycle::ExitReason::EventLoopError, err));
            }
        };

        self.shutdown_clean_with_reason(completion_reason);

        Ok(HeadlessReport {
            frames_run: bench.frames_run,
            last_sprites: bench.last_sprites,
            last_texts: bench.last_texts,
            atlas_pages,
            startup_ms: bench.startup_ms,
            avg_frame_us: bench.avg_frame_us,
            p95_frame_us: bench.p95_frame_us,
            p99_frame_us: bench.p99_frame_us,
            max_frame_us: bench.max_frame_us,
            one_percent_low_fps: bench.one_percent_low_fps,
            perf_spike_count: bench.perf_spike_count,
            peak_rss_bytes: bench.peak_rss_bytes,
            end_rss_bytes: bench.end_rss_bytes,
            captured_path,
            bench_json_path,
        })
    }

    /// Runs a self-contained offscreen bench/capture session for `opts.frames.unwrap_or(120)`
    /// frames, writes `opts.capture` as a `1024x576` RGBA PNG if configured, writes
    /// `opts.bench_json` if configured, and shuts down cleanly.
    pub fn run_headless(opts: &LaunchOptions) -> Result<HeadlessReport, String> {
        Self::run_headless_detailed(opts).map_err(|(_, err)| err)
    }
}

/// Removes any temporary SAF import staging files left inside `config_dir`.
fn cleanup_saf_import_staged_files_in(config_dir: &Path) {
    for name in [
        SAF_IMPORT_STAGING_FILENAME,
        "saf_import_staging.tmp.part",
        ".saf_import_pending.zip",
        ".saf_import_pending.sav",
    ] {
        let staged = config_dir.join(name);
        if staged.is_file() {
            let _ = fs::remove_file(&staged);
        }
    }
}

/// Removes any temporary SAF export staging files left inside `config_dir`.
fn cleanup_saf_export_staged_files_in(config_dir: &Path) {
    for name in [
        SAF_EXPORT_STAGING_FILENAME,
        "saf_export_pending.tmp.tmp",
        "saf_export_pending.tmp.swap.tmp",
        "saf_export_pending.zip.tmp",
        ".saf_export_pending.zip",
        ".saf_export_pending.zip.tmp",
    ] {
        let staged = config_dir.join(name);
        if staged.is_file() {
            let _ = fs::remove_file(&staged);
        }
    }
}

/// Exports transferable saves from `save_dir` atomically into `<config_dir>/saf_export_pending.tmp`,
/// enforcing the 64 MiB [`MAX_SAF_TRANSFER_BYTES`] bound.
#[cfg(test)]
fn stage_export_save_zip_in(
    save_dir: &Path,
    config_dir: &Path,
) -> Result<(PathBuf, usize), String> {
    stage_export_save_zip_in_with_limit(save_dir, config_dir, MAX_SAF_TRANSFER_BYTES)
}

/// Exports transferable saves from `save_dir` atomically into `<config_dir>/saf_export_pending.tmp`,
/// rejecting archives larger than `max_bytes` and ensuring no stale/partial file remains on error.
#[cfg(test)]
fn stage_export_save_zip_in_with_limit(
    save_dir: &Path,
    config_dir: &Path,
    max_bytes: usize,
) -> Result<(PathBuf, usize), String> {
    stage_export_save_zip_in_with_lock_state(save_dir, config_dir, max_bytes, false)
}

/// `lock_already_held` must be `true` only when the caller holds `save_dir`'s `SaveDirLock`.
fn stage_export_save_zip_in_with_lock_state(
    save_dir: &Path,
    config_dir: &Path,
    max_bytes: usize,
    lock_already_held: bool,
) -> Result<(PathBuf, usize), String> {
    fs::create_dir_all(config_dir).map_err(|err| format!("无法创建临时导出目录：{err}"))?;
    let staged_path = config_dir.join(SAF_EXPORT_STAGING_FILENAME);
    let result = if lock_already_held {
        save_transfer::export_save_zip_bounded_unlocked(save_dir, &staged_path, max_bytes)
    } else {
        save_transfer::export_save_zip_bounded(save_dir, &staged_path, max_bytes)
    };
    match result {
        Ok(report) => Ok((staged_path, report.written_files.len())),
        Err(err) => {
            if staged_path.is_file() {
                let _ = fs::remove_file(&staged_path);
            }
            Err(err)
        }
    }
}

/// Validates an Android SAF import callback result pointing at a staged file on disk,
/// sniffing only the first 4 bytes for ZIP magic so the full archive is never copied
/// into an extra intermediate buffer.
///
/// Returns `Some((staged_path, is_zip))` on success, or `None` after showing an error
/// toast (or silently on user cancellation) and cleaning up any invalid staged file.
fn resolve_saf_import_result(
    overlay: &mut OverlayState,
    result: SafImportResult,
) -> Option<(PathBuf, bool)> {
    if result.error.as_deref() == Some("cancelled") {
        if let Some(path) = result.staged_path {
            let _ = fs::remove_file(&path);
        }
        return None;
    }
    if let Some(err) = result.error {
        if let Some(path) = result.staged_path {
            let _ = fs::remove_file(&path);
        }
        let msg = if err == "file_too_large" {
            "导入失败：文件超过 64 MiB 大小限制 (file_too_large)".to_owned()
        } else {
            format!("导入失败：{err}")
        };
        overlay.show_toast(msg, 3.5);
        return None;
    }
    let Some(staged_path) = result.staged_path else {
        overlay.show_toast("导入失败：未收到暂存文件路径", 3.5);
        return None;
    };
    let mut file = match fs::File::open(&staged_path) {
        Ok(f) => f,
        Err(err) => {
            overlay.show_toast(format!("导入失败：无法读取暂存文件：{err}"), 3.5);
            return None;
        }
    };
    match file.metadata() {
        Ok(meta) if meta.len() > MAX_SAF_TRANSFER_BYTES as u64 => {
            drop(file);
            let _ = fs::remove_file(&staged_path);
            overlay.show_toast("导入失败：文件超过 64 MiB 大小限制 (file_too_large)", 3.5);
            return None;
        }
        Ok(meta) if meta.len() == 0 => {
            drop(file);
            let _ = fs::remove_file(&staged_path);
            overlay.show_toast("导入失败：暂存文件为空", 3.5);
            return None;
        }
        Ok(_) => {}
        Err(err) => {
            drop(file);
            let _ = fs::remove_file(&staged_path);
            overlay.show_toast(format!("导入失败：无法读取暂存文件信息：{err}"), 3.5);
            return None;
        }
    }
    let mut magic = [0u8; 4];
    let n = match file.read(&mut magic) {
        Ok(n) => n,
        Err(err) => {
            drop(file);
            let _ = fs::remove_file(&staged_path);
            overlay.show_toast(format!("导入失败：无法读取暂存文件：{err}"), 3.5);
            return None;
        }
    };
    let head = &magic[..n];
    let is_zip = result.display_name.to_ascii_lowercase().ends_with(".zip")
        || head == b"PK\x03\x04"
        || head == b"PK\x05\x06";
    Some((staged_path, is_zip))
}

/// Applies an Android SAF export callback result to `overlay`, returning `true` on success.
fn apply_saf_export_result(overlay: &mut OverlayState, result: SafExportResult) -> bool {
    if result.success {
        overlay.modal = Some(ModalState::new(ModalKind::SaveTransferDone {
            title: "导出完成".to_owned(),
            detail: "已通过系统文件管理器导出存档压缩包。".to_owned(),
            can_restart: false,
        }));
        true
    } else if result.error.as_deref() == Some("cancelled") {
        false
    } else {
        let err = result.error.unwrap_or_else(|| "未知错误".to_owned());
        overlay.show_toast(format!("导出失败：{err}"), 3.5);
        false
    }
}

struct SlotRecovery {
    slot: u32,
    path: PathBuf,
    damaged: Vec<u8>,
    backup: Vec<u8>,
    delete_bg_on_success: bool,
}

impl SlotRecovery {
    fn prepare(save_dir: &Path, path: &Path, delete_bg_on_success: bool) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        let slot = name
            .strip_prefix("SaveData")?
            .strip_suffix(".sav")?
            .parse::<u32>()
            .ok()?;
        if !(1..=99).contains(&slot) || path != save_dir.join(format!("SaveData{slot:02}.sav")) {
            return None;
        }
        let backup = read_slot_file(&wolf_game::savegame::previous_save_path(path))?;
        let validation = save_transfer::check_import(&backup, name, Some(name)).ok()?;
        if validation.checksum_warning || validation.uncertain {
            return None;
        }
        let damaged = read_slot_file(path)?;
        // The runtime accepts parseable saves even with a checksum warning.
        if wolf_save::SaveFile::parse(&damaged).is_ok() {
            return None;
        }
        Some(Self {
            slot,
            path: path.to_owned(),
            damaged,
            backup,
            delete_bg_on_success,
        })
    }

    fn restore(&self, save_dir: &Path) -> Result<(), &'static str> {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        if self.path.parent() != Some(save_dir) || save_dir.is_symlink() {
            return Err("存档目录已变化");
        }
        let temp = self.path.with_extension(format!(
            "sav.recover.{}.{}.tmp",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = fs::File::create_new(&temp).map_err(|_| "无法创建临时文件")?;
        let result = (|| {
            let staged = file.write_all(&self.backup).and_then(|()| file.sync_all());
            drop(file);
            staged.map_err(|_| "无法写入备份")?;
            // Neither a new save nor a different backup is covered by this confirmation.
            let previous = wolf_game::savegame::previous_save_path(&self.path);
            if read_slot_file(&previous).as_ref() != Some(&self.backup)
                || read_slot_file(&self.path).as_ref() != Some(&self.damaged)
            {
                return Err("存档或备份已变化，请重新读档");
            }
            // Never rotate the damaged file into .prev or remove it before commit.
            fs::rename(&temp, &self.path).map_err(|_| "无法替换当前存档")
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        #[cfg(unix)]
        if result.is_ok() {
            let _ = fs::File::open(save_dir).and_then(|dir| dir.sync_all());
        }
        result
    }
}

fn read_slot_file(path: &Path) -> Option<Vec<u8>> {
    const LIMIT: u64 = save_transfer::MAX_SAV_BYTES as u64;
    if path.parent()?.is_symlink() || !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
    }
    if !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == meta.len()).then_some(bytes)
}

/// Removes `_bg_resume.sav`, `_bg_resume.sav.tmp`, and `_bg_resume.sav.prev` if present.
fn delete_bg_resume_files_in(save_dir: &Path) {
    for name in [
        BG_RESUME_FILENAME.to_owned(),
        format!("{BG_RESUME_FILENAME}.tmp"),
        format!("{BG_RESUME_FILENAME}.prev"),
    ] {
        let path = save_dir.join(name);
        if path.is_file() {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Validates `_bg_resume.sav` in memory via `wolf_save::SaveFile::parse` within
/// [`save_transfer::MAX_SAV_BYTES`].
fn validate_bg_resume_file(path: &Path) -> Result<(), String> {
    let file = fs::File::open(path).map_err(|err| format!("cannot open bg_resume: {err}"))?;
    if let Ok(meta) = file.metadata() {
        if meta.len() == 0 {
            return Err("bg_resume file is empty".to_owned());
        }
        if meta.len() as usize > save_transfer::MAX_SAV_BYTES {
            return Err("bg_resume file exceeds size limit".to_owned());
        }
    }
    let mut limited = file.take((save_transfer::MAX_SAV_BYTES as u64) + 1);
    let mut bytes = Vec::new();
    limited
        .read_to_end(&mut bytes)
        .map_err(|err| format!("cannot read bg_resume: {err}"))?;
    if bytes.is_empty() || bytes.len() > save_transfer::MAX_SAV_BYTES {
        return Err("bg_resume payload size invalid".to_owned());
    }
    wolf_save::SaveFile::parse(&bytes)
        .map(|_| ())
        .map_err(|err| format!("invalid bg_resume save: {err}"))
}

/// Probes `save_dir` once for `_bg_resume.sav`, pre-validating via `SaveFile::parse`.
///
/// Opens [`ModalKind::RecoverBgResume`] when valid and newer than formal saves; cleans
/// stale or corrupt snapshots automatically and displays a toast when a corrupt snapshot
/// was discarded.
fn probe_bg_resume_with_validation(
    overlay: &mut OverlayState,
    flight: &mut CrashFlightRecorder,
    save_dir: &Path,
) {
    if overlay.bg_resume.checked {
        return;
    }
    let bg_path = save_dir.join(BG_RESUME_FILENAME);
    match overlay.bg_resume.check_once(save_dir) {
        Some(path) => match validate_bg_resume_file(&path) {
            Ok(()) => {
                overlay.modal = Some(ModalState::new(ModalKind::RecoverBgResume { path }));
            }
            Err(err) => {
                delete_bg_resume_files_in(save_dir);
                flight.record("bg_resume corrupt_discarded");
                eprintln!("[wolf-shell] discarded corrupt _bg_resume.sav: {err}");
                overlay.show_toast("上次中断进度已损坏，已自动清理", 3.5);
            }
        },
        None => {
            // Silently remove stale/empty `_bg_resume.sav` superseded by a newer formal save.
            if bg_path.is_file() {
                delete_bg_resume_files_in(save_dir);
            }
        }
    }
}

/// Resolves the platform-appropriate lazy system CJK fallback font path.
///
/// Android checks `/system/fonts` via [`font_loader::discover_android_cjk_fallback`];
/// iOS checks PingFang via [`font_loader::discover_ios_cjk_fallback`]; desktop checks
/// Windows `%WINDIR%\Fonts` (`msyhbd.ttc`, `msyh.ttc`, ...) and then macOS / Linux
/// POSIX CJK font paths.
fn discover_lazy_cjk_fallback(touch_mode: bool) -> Option<PathBuf> {
    let android = if touch_mode {
        font_loader::discover_android_cjk_fallback()
    } else {
        None
    };
    android.or_else(font_loader::discover_system_cjk_font)
}

/// Returns true when `a` and `b` refer to the same font file path.
fn same_font_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        if ca == cb {
            return true;
        }
    }
    if CurrentPlatform::uses_case_insensitive_paths() {
        let na = a.to_string_lossy().replace('\\', "/");
        let nb = b.to_string_lossy().replace('\\', "/");
        na.eq_ignore_ascii_case(&nb)
    } else {
        false
    }
}

/// Replays the session's primary and any lazily loaded fallback font bytes onto `game`'s
/// glyph advance table so text layout stays synchronized with `wolf-render`.
fn apply_session_font_metrics(
    game: &mut Game,
    font_source: Option<&SharedFontBytes>,
    fallback_font_sources: &[SharedFontBytes],
) {
    if let Some(src) = font_source {
        let _ = game.set_font_metrics_slice((**src).as_ref());
    }
    for fb in fallback_font_sources {
        let _ = game.add_fallback_font_metrics_slice((**fb).as_ref());
    }
}

/// Loads `path` via [`font_loader::load_font_source`] and appends it onto `renderer`,
/// `fallbacks`, and `installed_paths` unless `path` is already installed.
fn install_fallback_font_path_into(
    renderer: &mut Renderer,
    fallbacks: &mut Vec<SharedFontBytes>,
    installed_paths: &mut Vec<PathBuf>,
    path: &Path,
) -> Result<bool, String> {
    if installed_paths
        .iter()
        .any(|existing| same_font_path(existing, path))
    {
        return Ok(false);
    }
    let src = font_loader::load_font_source(path)
        .map_err(|err| format!("cannot load fallback font {}: {err}", path.display()))?;
    renderer
        .add_fallback_font_source(Arc::clone(&src))
        .map_err(|err| format!("renderer rejected fallback font {}: {err}", path.display()))?;
    fallbacks.push(src);
    installed_paths.push(path.to_path_buf());
    Ok(true)
}

/// Validates a `.zip` archive in memory and counts its valid transferable `.sav` files
/// prior to opening [`ModalKind::ConfirmSaveImport`].
#[cfg(test)]
fn inspect_zip_for_import(path: &Path) -> Result<usize, String> {
    save_transfer::inspect_save_zip(path)
}

/// Classifies the current high-level diagnostic phase for `--bench-state-file`.
fn classify_bench_phase(
    on_title: bool,
    title_menu_ready: bool,
    save_grid_open: bool,
) -> &'static str {
    if !on_title {
        "gameplay"
    } else if save_grid_open {
        "save_grid"
    } else if title_menu_ready {
        "title"
    } else {
        "boot"
    }
}

/// Formats a minimal single-line JSON diagnostic snapshot for `--bench-state-file`.
fn format_bench_state_json(
    phase: &str,
    frame_index: u64,
    on_title: bool,
    elapsed_ms: u64,
    scene_epoch: u64,
) -> String {
    format!(
        "{{\"phase\": \"{phase}\", \"frame_index\": {frame_index}, \"on_title\": {on_title}, \"elapsed_ms\": {elapsed_ms}, \"scene_epoch\": {scene_epoch}}}\n"
    )
}

/// Validates a single `.sav` file in memory prior to opening [`ModalKind::SelectSavImportTarget`].
fn inspect_single_sav_for_import(path: &Path) -> Result<(), String> {
    save_transfer::inspect_single_sav(path)
}

#[cfg(test)]
pub(crate) fn create_synthetic_bootable_data_root_for_tests(tag: &str) -> PathBuf {
    tests::create_synthetic_bootable_data_root(tag)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{DEFAULT_KEY_CONFIG, MOUSE_RIGHT};

    #[test]
    fn overwrite_guard_ignores_empty_and_load_mode_slots() {
        let mut guard = OverwriteGuard::default();

        // Empty save slot passes straight through to CE131.
        assert_eq!(guard.begin_intercept(1, [366, 140], false, false), None);
        assert!(!guard.release_guard);
        assert_eq!(guard.pending_overwrite_center, None);

        // Occupied slot in load mode passes straight through to CE131.
        assert_eq!(guard.begin_intercept(1, [366, 140], true, true), None);
        assert!(!guard.release_guard);
        assert_eq!(guard.pending_overwrite_center, None);
    }

    #[test]
    fn overwrite_guard_confirm_queues_single_frame_replay_click_and_clears_guard() {
        let mut guard = OverwriteGuard::default();

        let modal = guard.begin_intercept(3, [366, 372], true, false);
        assert_eq!(
            modal,
            Some(ModalKind::OverwriteSave {
                slot: 3,
                label: "存档槽 03".to_owned(),
            })
        );
        assert!(guard.release_guard);
        assert_eq!(guard.pending_overwrite_center, Some([366, 372]));

        // Confirm promotes pending_overwrite_center into confirmed_overwrite_click.
        assert!(guard.confirm());
        assert_eq!(guard.pending_overwrite_center, None);
        assert_eq!(guard.confirmed_overwrite_click, Some([366, 372]));

        // Next logic frame consumes the 1-frame click and clears release_guard.
        assert_eq!(guard.take_confirmed_click(), Some([366, 372]));
        assert!(!guard.release_guard);
        assert_eq!(guard.take_confirmed_click(), None);
    }

    #[test]
    fn overwrite_guard_cancel_discards_replay_and_masks_held_inputs_until_release() {
        let mut guard = OverwriteGuard::default();
        assert!(guard.begin_intercept(2, [366, 256], true, false).is_some());

        // Cancel drops the pending center but keeps release_guard active.
        guard.cancel();
        assert_eq!(guard.pending_overwrite_center, None);
        assert_eq!(guard.confirmed_overwrite_click, None);
        assert!(guard.release_guard);
        assert_eq!(guard.take_confirmed_click(), None);

        // While physical input is still held, update_release_guard(true) keeps it armed
        // and masks out OK key bits, confirm raw keys, and MOUSE_LEFT.
        guard.update_release_guard(true);
        assert!(guard.release_guard);

        let snap = FrameInputSnapshot {
            key_bits: key::OK | key::UP,
            raw_keys: vec![144, WOLF_ENTER as i32, 172],
            mouse_pos: [366, 256],
            mouse_buttons: MOUSE_LEFT | MOUSE_RIGHT,
            wheel_delta: 0,
            hold_skip_active: false,
        };
        let (bits, raw, buttons) = guard.mask_guarded_input(&snap, &DEFAULT_KEY_CONFIG);
        assert_eq!(bits, key::UP);
        assert_eq!(raw, vec![172]);
        assert_eq!(buttons, MOUSE_RIGHT);

        // Once all confirm keys and left mouse are released, guard clears and input flows normally.
        guard.update_release_guard(false);
        assert!(!guard.release_guard);
        let (bits2, raw2, buttons2) = guard.mask_guarded_input(&snap, &DEFAULT_KEY_CONFIG);
        assert_eq!(bits2, snap.key_bits);
        assert_eq!(raw2, snap.raw_keys);
        assert_eq!(buttons2, snap.mouse_buttons);
    }

    #[test]
    fn inspect_import_helpers_reject_corrupt_files_and_empty_zips() {
        let dir = std::env::temp_dir().join(format!(
            "wolf_shell_session_import_inspect_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let bad_sav = dir.join("corrupt.sav");
        fs::write(&bad_sav, b"not a valid wolf save").expect("write corrupt sav");
        assert!(inspect_single_sav_for_import(&bad_sav).is_err());

        let empty_zip = dir.join("empty.zip");
        let zip_bytes = save_transfer::write_zip_entries(&[]).expect("write empty zip");
        fs::write(&empty_zip, zip_bytes).expect("write empty zip file");
        assert!(inspect_zip_for_import(&empty_zip).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    use crate::save_transfer::save_fixture::synthetic_valid_save;

    #[test]
    fn saf_import_result_handles_valid_zip_valid_sav_cancelled_oversized_missing_and_corrupt() {
        let dir =
            std::env::temp_dir().join(format!("wolf_shell_saf_import_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let sys_sav = synthetic_valid_save("sys");
        let slot1_sav = synthetic_valid_save("slot1");
        let zip_bytes = save_transfer::write_zip_entries(&[
            ("System.sav".to_owned(), sys_sav.clone()),
            ("SaveData01.sav".to_owned(), slot1_sav.clone()),
        ])
        .expect("write zip");

        // 1. Cancelled import is silent and cleans up any unexpected staged file.
        let mut overlay = OverlayState::new();
        let leftover = dir.join(SAF_IMPORT_STAGING_FILENAME);
        fs::write(&leftover, b"stale").expect("write stale");
        let res = resolve_saf_import_result(
            &mut overlay,
            SafImportResult {
                display_name: String::new(),
                staged_path: Some(leftover.clone()),
                error: Some("cancelled".to_owned()),
            },
        );
        assert_eq!(res, None);
        assert!(overlay.toast.is_none());
        assert!(overlay.modal.is_none());
        assert!(
            !leftover.exists(),
            "cancelled import must clean staged file"
        );

        // 2. Oversized error reported from Kotlin (`staged_path: None, error: Some("file_too_large")`).
        let res = resolve_saf_import_result(
            &mut overlay,
            SafImportResult {
                display_name: "huge.zip".to_owned(),
                staged_path: None,
                error: Some("file_too_large".to_owned()),
            },
        );
        assert_eq!(res, None);
        assert!(overlay
            .toast
            .as_ref()
            .is_some_and(|t| t.message.contains("file_too_large")));

        // 3. Generic SAF read error shows error toast.
        overlay.toast = None;
        let res = resolve_saf_import_result(
            &mut overlay,
            SafImportResult {
                display_name: "broken.zip".to_owned(),
                staged_path: None,
                error: Some("read_failed".to_owned()),
            },
        );
        assert_eq!(res, None);
        assert!(overlay
            .toast
            .as_ref()
            .is_some_and(|t| t.message.contains("read_failed")));

        // 4. Missing staged file on disk shows error toast cleanly.
        overlay.toast = None;
        let missing = dir.join("does_not_exist_staging.tmp");
        let res = resolve_saf_import_result(
            &mut overlay,
            SafImportResult {
                display_name: "missing.zip".to_owned(),
                staged_path: Some(missing),
                error: None,
            },
        );
        assert_eq!(res, None);
        assert!(overlay.toast.is_some());

        // 5. Oversized staged file (> 64 MiB) is rejected and deleted immediately.
        overlay.toast = None;
        let oversized = dir.join(SAF_IMPORT_STAGING_FILENAME);
        let f = fs::File::create(&oversized).expect("create oversized sparse file");
        f.set_len((MAX_SAF_TRANSFER_BYTES as u64) + 1)
            .expect("set oversized length");
        drop(f);
        let res = resolve_saf_import_result(
            &mut overlay,
            SafImportResult {
                display_name: "too_big.zip".to_owned(),
                staged_path: Some(oversized.clone()),
                error: None,
            },
        );
        assert_eq!(res, None);
        assert!(!oversized.exists(), "oversized staged file must be deleted");
        assert!(overlay
            .toast
            .as_ref()
            .is_some_and(|t| t.message.contains("file_too_large")));

        // 6. Valid ZIP staged at `.tmp` (detected by PK magic even without `.zip` display name).
        overlay.toast = None;
        let staged_zip_path = dir.join(SAF_IMPORT_STAGING_FILENAME);
        fs::write(&staged_zip_path, &zip_bytes).expect("write staged zip");
        let (resolved_zip, is_zip) = resolve_saf_import_result(
            &mut overlay,
            SafImportResult {
                display_name: "picked_document".to_owned(),
                staged_path: Some(staged_zip_path.clone()),
                error: None,
            },
        )
        .expect("zip must resolve");
        assert!(is_zip);
        assert_eq!(resolved_zip, staged_zip_path);
        assert_eq!(inspect_zip_for_import(&resolved_zip), Ok(2));

        // 7. Valid single `.sav` staged at `.tmp` resolves as non-zip and validates directly by path.
        let staged_sav_path = dir.join(SAF_IMPORT_STAGING_FILENAME);
        fs::write(&staged_sav_path, &slot1_sav).expect("write staged sav");
        let (resolved_sav, is_zip) = resolve_saf_import_result(
            &mut overlay,
            SafImportResult {
                display_name: "SaveData01.sav".to_owned(),
                staged_path: Some(staged_sav_path.clone()),
                error: None,
            },
        )
        .expect("sav must resolve");
        assert!(!is_zip);
        assert_eq!(resolved_sav, staged_sav_path);
        assert_eq!(inspect_single_sav_for_import(&resolved_sav), Ok(()));

        // 8. Corrupt staged file fails validation and cleanup removes it.
        fs::write(&staged_sav_path, b"not a valid wolf save").expect("write corrupt sav");
        let (corrupt_path, is_zip) = resolve_saf_import_result(
            &mut overlay,
            SafImportResult {
                display_name: "corrupt.sav".to_owned(),
                staged_path: Some(staged_sav_path.clone()),
                error: None,
            },
        )
        .expect("corrupt bytes resolve before save validation");
        assert!(!is_zip);
        assert!(inspect_single_sav_for_import(&corrupt_path).is_err());
        cleanup_saf_import_staged_files_in(&dir);
        assert!(!corrupt_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saf_import_session_flow_sweeps_on_startup_and_cleans_staged_file_on_all_paths() {
        let root = create_synthetic_bootable_data_root("saf_session_flow");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");

        // Plant residual SAF temp files before session startup.
        let stale_import = cfg_dir.join(SAF_IMPORT_STAGING_FILENAME);
        let stale_export = cfg_dir.join(SAF_EXPORT_STAGING_FILENAME);
        let stale_legacy = cfg_dir.join("saf_export_pending.zip.tmp");
        fs::write(&stale_import, b"stale import").expect("write stale import");
        fs::write(&stale_export, b"stale export").expect("write stale export");
        fs::write(&stale_legacy, b"stale legacy").expect("write stale legacy");

        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir.clone()),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open synthetic session");

        // Startup sweep must have removed all residual SAF temp files.
        assert!(
            !stale_import.exists(),
            "startup must sweep saf_import_staging.tmp"
        );
        assert!(
            !stale_export.exists(),
            "startup must sweep saf_export_pending.tmp"
        );
        assert!(
            !stale_legacy.exists(),
            "startup must sweep saf_export_pending.zip.tmp"
        );

        let sys_sav = synthetic_valid_save("sys");
        let slot1_sav = synthetic_valid_save("slot1");
        let zip_bytes = save_transfer::write_zip_entries(&[
            ("System.sav".to_owned(), sys_sav),
            ("SaveData01.sav".to_owned(), slot1_sav.clone()),
        ])
        .expect("write zip");

        // 1. Valid ZIP staged file -> opens ConfirmSaveImport -> Confirm imports and deletes temp.
        let staged_zip = cfg_dir.join(SAF_IMPORT_STAGING_FILENAME);
        fs::write(&staged_zip, &zip_bytes).expect("write staged zip");
        session.handle_saf_import_result(SafImportResult {
            display_name: "backup.zip".to_owned(),
            staged_path: Some(staged_zip.clone()),
            error: None,
        });
        assert!(matches!(
            session.overlay.modal.as_ref().map(|m| &m.kind),
            Some(ModalKind::ConfirmSaveImport { file_count: 2, .. })
        ));
        assert!(
            staged_zip.exists(),
            "staged file kept while awaiting confirmation"
        );
        assert!(!session.handle_modal_decision(ModalDecision::Confirm));
        assert!(session.has_pending_save_import());
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while session.has_pending_save_import() && Instant::now() < deadline {
            if !session.poll_pending_save_import() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert!(
            !session.has_pending_save_import(),
            "background zip import must finish within timeout"
        );
        assert!(
            !staged_zip.exists(),
            "staged zip must be deleted after import"
        );
        assert!(root.join("Save").join("System.sav").is_file());
        assert!(root.join("Save").join("SaveData01.sav").is_file());
        session.overlay.modal = None;

        // 2. Valid single `.sav` staged file -> opens SelectSavImportTarget -> Cancel deletes temp.
        let staged_sav = cfg_dir.join(SAF_IMPORT_STAGING_FILENAME);
        fs::write(&staged_sav, &slot1_sav).expect("write staged sav");
        session.handle_saf_import_result(SafImportResult {
            display_name: "SaveData01.sav".to_owned(),
            staged_path: Some(staged_sav.clone()),
            error: None,
        });
        assert!(matches!(
            session.overlay.modal.as_ref().map(|m| &m.kind),
            Some(ModalKind::SelectSavImportTarget { .. })
        ));
        assert!(!session.handle_modal_decision(ModalDecision::Cancel));
        assert!(!staged_sav.exists(), "staged sav must be deleted on cancel");

        // 3. Corrupt staged file -> rejected immediately and deleted.
        let staged_bad = cfg_dir.join(SAF_IMPORT_STAGING_FILENAME);
        fs::write(&staged_bad, b"corrupt bytes").expect("write corrupt staged");
        session.handle_saf_import_result(SafImportResult {
            display_name: "corrupt.sav".to_owned(),
            staged_path: Some(staged_bad.clone()),
            error: None,
        });
        assert!(session.overlay.modal.is_none());
        assert!(!session.release_guard_active());
        assert!(!staged_bad.exists(), "corrupt staged file must be deleted");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn saf_export_result_and_staging_helper_handle_atomic_write_and_size_bounds() {
        let dir =
            std::env::temp_dir().join(format!("wolf_shell_saf_export_test_{}", std::process::id()));
        let save_dir = dir.join("Save");
        let cfg_dir = dir.join("cfg");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&save_dir).expect("create save dir");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");

        assert_eq!(MAX_SAF_TRANSFER_BYTES, 64 * 1024 * 1024);

        fs::write(save_dir.join("System.sav"), synthetic_valid_save("sys")).expect("write sys");
        fs::write(
            save_dir.join("SaveData01.sav"),
            synthetic_valid_save("slot1"),
        )
        .expect("write slot1");

        // Atomic bounded staging writes `<cfg_dir>/saf_export_pending.tmp` cleanly.
        let (staged_path, count) =
            stage_export_save_zip_in(&save_dir, &cfg_dir).expect("stage export zip");
        assert_eq!(count, 2);
        assert_eq!(staged_path, cfg_dir.join(SAF_EXPORT_STAGING_FILENAME));
        assert!(staged_path.is_file());
        assert_eq!(save_transfer::inspect_save_zip(&staged_path), Ok(2));
        // Only the final atomic staging file should exist in cfg_dir (no leftover .tmp.tmp).
        let cfg_entries: Vec<PathBuf> = fs::read_dir(&cfg_dir)
            .expect("read cfg dir")
            .map(|e| e.expect("dir entry").path())
            .collect();
        assert_eq!(cfg_entries, vec![staged_path.clone()]);

        // Oversized export (> limit) is rejected and removes any previous staged file.
        let err = stage_export_save_zip_in_with_limit(&save_dir, &cfg_dir, 64)
            .expect_err("archive exceeding max_bytes must be rejected");
        assert!(err.contains("exceeds maximum allowed size"));
        assert!(
            !staged_path.exists(),
            "failed oversized export must not leave stale staged file behind"
        );

        for damaged in [b"".as_slice(), b"not-a-sav"] {
            fs::write(&staged_path, b"stale export").unwrap();
            let slot = save_dir.join("SaveData02.sav");
            fs::write(&slot, damaged).unwrap();
            let err = stage_export_save_zip_in(&save_dir, &cfg_dir).unwrap_err();
            assert!(err.contains("SaveData02.sav"), "{err}");
            assert_eq!(fs::read(slot).unwrap(), damaged);
            assert_eq!(fs::read_dir(&cfg_dir).unwrap().count(), 0);
        }

        // Success opens SaveTransferDone modal.
        let mut overlay = OverlayState::new();
        assert!(apply_saf_export_result(
            &mut overlay,
            SafExportResult {
                success: true,
                error: None,
            }
        ));
        assert!(matches!(
            overlay.modal.as_ref().map(|m| &m.kind),
            Some(ModalKind::SaveTransferDone {
                can_restart: false,
                ..
            })
        ));

        // Cancelled is silent.
        let mut overlay = OverlayState::new();
        assert!(!apply_saf_export_result(
            &mut overlay,
            SafExportResult {
                success: false,
                error: Some("cancelled".to_owned()),
            }
        ));
        assert!(overlay.modal.is_none());
        assert!(overlay.toast.is_none());

        // Error shows error toast.
        let mut overlay = OverlayState::new();
        assert!(!apply_saf_export_result(
            &mut overlay,
            SafExportResult {
                success: false,
                error: Some("write_failed".to_owned()),
            }
        ));
        assert!(overlay.modal.is_none());
        assert!(overlay
            .toast
            .as_ref()
            .is_some_and(|t| t.message.contains("write_failed")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shutdown_clean_joins_slow_import_worker_before_cleanup_and_is_idempotent() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let root = create_synthetic_bootable_data_root("shutdown_join_slow_worker");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir.clone()),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open synthetic session");
        session.save_lock =
            Some(SaveDirLock::acquire(&session.save_dir).expect("acquire save lock for test"));

        let leftover_saf = cfg_dir.join("custom_saf_pick.saf");
        fs::write(&leftover_saf, b"pending-saf-pick").unwrap();
        session.active_saf_import_path = Some(leftover_saf.clone());

        let marker = root.join("worker_finished.marker");
        let marker_in_worker = marker.clone();
        let finished = Arc::new(AtomicBool::new(false));
        let finished_in_worker = Arc::clone(&finished);
        let (tx, rx) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("test-slow-import-worker".to_owned())
            .spawn(move || {
                thread::sleep(std::time::Duration::from_millis(120));
                fs::write(&marker_in_worker, b"complete-worker-payload")
                    .expect("write worker completion payload");
                let _ = tx.send(Ok(save_transfer::TransferReport::default()));
                finished_in_worker.store(true, Ordering::SeqCst);
            })
            .expect("spawn worker");
        session.pending_save_import = Some(PendingSaveImport {
            rx,
            handle: Some(handle),
        });
        assert!(session.has_pending_save_import());

        session.shutdown_clean_with_reason("quit_requested");

        assert!(session.shutdown_done);
        assert!(!session.has_pending_save_import());
        assert!(finished.load(Ordering::SeqCst));
        assert_eq!(
            fs::read(&marker).expect("worker payload fully written before shutdown returns"),
            b"complete-worker-payload"
        );
        assert!(!leftover_saf.exists(), "SAF import cleanup runs after join");
        assert!(session.restart_required);
        assert!(session.save_lock.is_none());

        let flight_once = session.flight.serialized();
        session.shutdown_clean_with_reason("quit_requested");
        session.shutdown_clean();
        assert_eq!(session.flight.serialized(), flight_once);
        assert!(!session.has_pending_save_import());

        drop(session);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shutdown_clean_converges_real_import_worker_and_handles_panic_and_drop_fallback() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let root = create_synthetic_bootable_data_root("shutdown_join_real_import");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir.clone()),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open synthetic session");

        let sys_sav = synthetic_valid_save("join_sys");
        let slot_sav = synthetic_valid_save("join_slot1");
        let zip_bytes = save_transfer::write_zip_entries(&[
            ("System.sav".to_owned(), sys_sav.clone()),
            ("SaveData01.sav".to_owned(), slot_sav.clone()),
        ])
        .expect("write import zip");
        let staged_zip = cfg_dir.join(SAF_IMPORT_STAGING_FILENAME);
        fs::write(&staged_zip, &zip_bytes).expect("write staged zip");
        session.handle_saf_import_result(SafImportResult {
            display_name: "backup.zip".to_owned(),
            staged_path: Some(staged_zip.clone()),
            error: None,
        });
        assert!(matches!(
            session.overlay.modal.as_ref().map(|m| &m.kind),
            Some(ModalKind::ConfirmSaveImport { .. })
        ));
        assert!(!session.handle_modal_decision(ModalDecision::Confirm));
        assert!(session.has_pending_save_import());

        session.shutdown_clean_with_reason("quit_requested");
        assert!(!session.has_pending_save_import());
        assert!(session.shutdown_done);
        assert!(session.restart_required);
        assert!(!staged_zip.exists());
        assert_eq!(
            fs::read(session.save_dir.join("System.sav")).unwrap(),
            sys_sav
        );
        assert_eq!(
            fs::read(session.save_dir.join("SaveData01.sav")).unwrap(),
            slot_sav
        );
        session.shutdown_clean_with_reason("quit_requested");
        assert!(!session.has_pending_save_import());
        drop(session);

        let (tx, rx) = mpsc::channel::<Result<save_transfer::TransferReport, String>>();
        let handle = thread::spawn(move || {
            drop(tx);
            panic!("simulated import worker panic");
        });
        let panicking = PendingSaveImport {
            rx,
            handle: Some(handle),
        };
        panicking.join();

        let finished = Arc::new(AtomicBool::new(false));
        let finished_in_worker = Arc::clone(&finished);
        let (tx2, rx2) = mpsc::channel();
        let handle2 = thread::spawn(move || {
            thread::sleep(std::time::Duration::from_millis(40));
            let _ = tx2.send(Ok(save_transfer::TransferReport::default()));
            finished_in_worker.store(true, Ordering::SeqCst);
        });
        let drop_fallback = PendingSaveImport {
            rx: rx2,
            handle: Some(handle2),
        };
        drop(drop_fallback);
        assert!(finished.load(Ordering::SeqCst));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn session_export_paths_reuse_held_save_lock_without_reacquiring() {
        let root = create_synthetic_bootable_data_root("session_export_holds_lock");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        let save_dir = root.join("Save");
        fs::create_dir_all(&save_dir).expect("create save dir");
        fs::write(
            save_dir.join("System.sav"),
            synthetic_valid_save("held_sys"),
        )
        .unwrap();
        fs::write(
            save_dir.join("SaveData01.sav"),
            synthetic_valid_save("held_slot"),
        )
        .unwrap();
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(save_dir.clone()),
            config_dir: Some(cfg_dir.clone()),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, false).expect("open non-headless session");
        assert!(
            session.save_lock.is_some(),
            "non-headless session holds SaveDirLock"
        );

        let dest_zip = root.join("exported.zip");
        let lock_err =
            save_transfer::export_save_zip_bounded(&save_dir, &dest_zip, MAX_SAF_TRANSFER_BYTES)
                .expect_err("public bounded export must conflict with session lock");
        assert!(lock_err.contains("存档目录"), "{lock_err}");
        assert!(!dest_zip.exists());

        let (staged_path, count) = session
            .stage_export_save_zip()
            .expect("SAF staging export must reuse session save_lock");
        assert_eq!(count, 2);
        assert_eq!(save_transfer::inspect_save_zip(&staged_path), Ok(2));

        let err = stage_export_save_zip_in_with_lock_state(
            &session.save_dir,
            &cfg_dir,
            32,
            session.save_lock.is_some(),
        )
        .expect_err("bounded staging under held lock still enforces max_bytes");
        assert!(err.contains("exceeds maximum allowed size"), "{err}");
        assert!(!cfg_dir.join(SAF_EXPORT_STAGING_FILENAME).exists());

        session.export_saves_to_zip_path(&dest_zip);
        assert!(matches!(
            session.overlay.modal.as_ref().map(|m| &m.kind),
            Some(ModalKind::SaveTransferDone { .. })
        ));
        assert_eq!(save_transfer::inspect_save_zip(&dest_zip), Ok(2));

        session.shutdown_clean_with_reason("quit_requested");
        assert!(session.save_lock.is_none());
        drop(session);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn android_back_and_escape_handle_one_layer_without_leaking_input() {
        let root = create_synthetic_bootable_data_root("back_navigation");
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(root.join("cfg")),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open synthetic session");
        session.overlay.modal = Some(ModalState::new(ModalKind::ConfirmReturnToTitle));
        session.overlay.quick_settings.open();
        session.overlay.backlog.open_with(&["line".to_owned()]);
        session.overlay.clean_view = true;
        assert_eq!(
            session.dispatch_android_back(true),
            AndroidBackOutcome::CloseModal
        );

        assert!(session.overlay.modal.is_none());
        assert_eq!(
            session.dispatch_android_back(true),
            AndroidBackOutcome::CloseQuickSettings
        );
        assert!(!session.overlay.quick_settings.open);

        assert_eq!(
            session.dispatch_android_back(true),
            AndroidBackOutcome::CloseBacklog
        );
        assert!(!session.overlay.backlog.open);

        assert_eq!(
            session.dispatch_android_back(true),
            AndroidBackOutcome::ExitCleanView
        );
        assert!(!session.overlay.clean_view);

        assert_eq!(
            session.dispatch_android_back(true),
            AndroidBackOutcome::ConfirmQuit
        );
        assert!(matches!(
            session.overlay.modal.as_ref().map(|m| &m.kind),
            Some(ModalKind::ConfirmQuit)
        ));
        assert!(session.overwrite_guard.release_guard);

        assert_eq!(
            session.handle_android_back(),
            AndroidBackOutcome::CloseModal
        );
        session.overwrite_guard.release_guard = false;
        assert_eq!(
            session.dispatch_android_back(false),
            AndroidBackOutcome::ForwardCancelToGame
        );
        assert!(session.overlay.modal.is_none());
        let snap = session.input.consume_logic_frame_input();
        assert_ne!(snap.key_bits & key::CANCEL, 0);

        let map = session.game.current_map.clone().expect("boot map");
        let _ = session.game.start_pages(&map, None);
        assert!(!session.game.in_submenu() && !session.game.on_title_screen());
        let mut panel = wolf_game::Picture::new(320);
        panel.opacity = 255;
        session.game.screen.insert(panel);
        assert!(session.game.any_side_panel_open());
        session.overlay.quick_settings.open();
        assert_eq!(
            session.handle_android_back(),
            AndroidBackOutcome::CloseQuickSettings
        );
        assert_eq!(
            session.handle_android_back(),
            AndroidBackOutcome::CloseSidePanel
        );
        assert!(session.overlay.modal.is_none());
        session.game.screen.get_mut(320).unwrap().x = -305;
        assert_eq!(
            session.handle_android_back(),
            AndroidBackOutcome::ConfirmReturnToTitle
        );
        let modal = session.overlay.modal.as_ref().unwrap();
        assert!(matches!(modal.kind, ModalKind::ConfirmReturnToTitle));
        assert_eq!(modal.confirm_selected(), ModalDecision::Cancel);
        assert_eq!(
            session.handle_android_back(),
            AndroidBackOutcome::CloseModal
        );
        assert!(!session.game.on_title_screen());
        assert_eq!(session.handle_escape(), EscapeAction::ConfirmReturnToTitle);
        assert_eq!(
            session.overlay.modal.as_ref().unwrap().confirm_selected(),
            ModalDecision::Cancel
        );
        assert_eq!(session.handle_escape(), EscapeAction::CloseModal);
        assert!(!session.overlay.any_blocking_overlay());
        let frame = session.input.consume_logic_frame_input();
        assert_eq!((frame.key_bits, frame.mouse_buttons), (0, 0));
        assert!(frame.raw_keys.is_empty());

        let mut grid = wolf_vm::program::Program::from_slots(131, "grid", Vec::new());
        grid.self_base = wolf_vm::program::COMMON_SELF_BASE;
        session
            .game
            .vm
            .start_program(Arc::new(grid))
            .expect("open grid");
        assert!(session.game.save_grid_open());
        assert_eq!(
            session.handle_android_back(),
            AndroidBackOutcome::ForwardCancelToGame
        );
        assert_ne!(
            session.input.consume_logic_frame_input().key_bits & key::CANCEL,
            0
        );
        assert_eq!(session.handle_escape(), EscapeAction::ForwardCancelToGame);
        assert_ne!(
            session.input.consume_logic_frame_input().key_bits & key::CANCEL,
            0
        );
        assert!(!session.overlay.any_blocking_overlay());
        drop(session);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn install_fallback_font_path_into_works_on_offscreen_renderer() {
        let Some(font_path) = font_loader::discover_desktop_font(Path::new(".")) else {
            eprintln!("skipping fallback font test: no host system font found");
            return;
        };
        let Ok(mut renderer) = Renderer::new_offscreen() else {
            eprintln!("skipping fallback font test: offscreen renderer unavailable");
            return;
        };

        let primary = font_loader::load_font_source(&font_path).expect("load primary font");
        renderer
            .set_font_source(primary)
            .expect("install primary font");

        let mut fallbacks: Vec<SharedFontBytes> = Vec::new();
        let mut installed_paths: Vec<PathBuf> = Vec::new();
        let missing = Path::new("definitely_missing_fallback_font_file.ttf");
        assert!(install_fallback_font_path_into(
            &mut renderer,
            &mut fallbacks,
            &mut installed_paths,
            missing,
        )
        .is_err());
        assert!(fallbacks.is_empty());
        assert!(installed_paths.is_empty());

        assert_eq!(
            install_fallback_font_path_into(
                &mut renderer,
                &mut fallbacks,
                &mut installed_paths,
                &font_path,
            ),
            Ok(true)
        );
        assert_eq!(fallbacks.len(), 1);
        assert_eq!(installed_paths.len(), 1);

        // Second call with the same path is a no-op once installed.
        assert_eq!(
            install_fallback_font_path_into(
                &mut renderer,
                &mut fallbacks,
                &mut installed_paths,
                &font_path,
            ),
            Ok(false)
        );
        assert_eq!(fallbacks.len(), 1);
    }

    /// Builds a minimal valid TrueType font (accepted by both `ttf-parser` and `fontdb`)
    /// mapping each `(char, advance_units)` pair in a BMP `cmap` format-4 table.
    fn synthetic_ttf_with_name(family: &str, units_per_em: u16, glyphs: &[(char, u16)]) -> Vec<u8> {
        let mut entries: Vec<(u16, u16, u16)> = glyphs
            .iter()
            .enumerate()
            .map(|(i, &(ch, adv))| {
                let cp = u16::try_from(u32::from(ch)).expect("BMP char");
                (cp, u16::try_from(i + 1).expect("gid fits u16"), adv)
            })
            .collect();
        entries.sort_by_key(|&(cp, _, _)| cp);

        let num_glyphs = u16::try_from(entries.len() + 1).expect("num_glyphs fits u16");
        let max_adv = entries
            .iter()
            .map(|&(_, _, adv)| adv)
            .max()
            .unwrap_or(units_per_em)
            .max(units_per_em / 2);

        // `cmap` format 4.
        let seg_count = entries.len() + 1;
        let seg_count_x2 = u16::try_from(seg_count * 2).expect("segCountX2");
        let entry_selector = (seg_count as u32).ilog2() as u16;
        let search_range = 2u16 << entry_selector;
        let range_shift = seg_count_x2.saturating_sub(search_range);
        let subtable_len = u16::try_from(16 + seg_count * 8).expect("subtable_len");

        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&12u32.to_be_bytes());
        cmap.extend_from_slice(&4u16.to_be_bytes());
        cmap.extend_from_slice(&subtable_len.to_be_bytes());
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&seg_count_x2.to_be_bytes());
        cmap.extend_from_slice(&search_range.to_be_bytes());
        cmap.extend_from_slice(&entry_selector.to_be_bytes());
        cmap.extend_from_slice(&range_shift.to_be_bytes());
        for &(cp, _, _) in &entries {
            cmap.extend_from_slice(&cp.to_be_bytes());
        }
        cmap.extend_from_slice(&0xFFFFu16.to_be_bytes());
        cmap.extend_from_slice(&0u16.to_be_bytes());
        for &(cp, _, _) in &entries {
            cmap.extend_from_slice(&cp.to_be_bytes());
        }
        cmap.extend_from_slice(&0xFFFFu16.to_be_bytes());
        for &(cp, gid, _) in &entries {
            cmap.extend_from_slice(&(gid.wrapping_sub(cp) as i16).to_be_bytes());
        }
        cmap.extend_from_slice(&1i16.to_be_bytes());
        for _ in 0..seg_count {
            cmap.extend_from_slice(&0u16.to_be_bytes());
        }

        // `head` (54 bytes).
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[4..8].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&units_per_em.to_be_bytes());

        // `hhea` (36 bytes).
        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
        hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
        hhea[10..12].copy_from_slice(&max_adv.to_be_bytes());
        hhea[18..20].copy_from_slice(&1i16.to_be_bytes());
        hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());

        // `hmtx`.
        let mut adv_by_gid = vec![units_per_em / 2; usize::from(num_glyphs)];
        for &(_, gid, adv) in &entries {
            adv_by_gid[usize::from(gid)] = adv;
        }
        let mut hmtx = Vec::with_capacity(usize::from(num_glyphs) * 4);
        for adv in adv_by_gid {
            hmtx.extend_from_slice(&adv.to_be_bytes());
            hmtx.extend_from_slice(&0i16.to_be_bytes());
        }

        // `maxp` (32 bytes).
        let mut maxp = vec![0u8; 32];
        maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());

        // `name` (nameID 1 = family, nameID 2 = "Regular", nameID 6 = PostScript name).
        let fam_utf16: Vec<u8> = family.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let sub_utf16: Vec<u8> = "Regular"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        let mut name = Vec::new();
        name.extend_from_slice(&0u16.to_be_bytes()); // format 0
        name.extend_from_slice(&3u16.to_be_bytes()); // count = 3
        name.extend_from_slice(&(6u16 + 3 * 12).to_be_bytes()); // stringOffset
        for (name_id, offset, bytes) in [
            (1u16, 0u16, fam_utf16.as_slice()),
            (2u16, fam_utf16.len() as u16, sub_utf16.as_slice()),
            (6u16, 0u16, fam_utf16.as_slice()),
        ] {
            name.extend_from_slice(&3u16.to_be_bytes()); // Windows
            name.extend_from_slice(&1u16.to_be_bytes()); // Unicode BMP
            name.extend_from_slice(&0x0409u16.to_be_bytes()); // en-US
            name.extend_from_slice(&name_id.to_be_bytes());
            name.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
            name.extend_from_slice(&offset.to_be_bytes());
        }
        name.extend_from_slice(&fam_utf16);
        name.extend_from_slice(&sub_utf16);

        // `OS/2` (78 bytes, version 0, Regular weight 400).
        let mut os2 = vec![0u8; 78];
        os2[4..6].copy_from_slice(&400u16.to_be_bytes()); // usWeightClass
        os2[6..8].copy_from_slice(&5u16.to_be_bytes()); // usWidthClass
        os2[62..64].copy_from_slice(&0x0040u16.to_be_bytes()); // fsSelection = REGULAR

        // `post` (32 bytes, version 3.0).
        let mut post = vec![0u8; 32];
        post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());

        // Tables must be sorted alphabetically by ASCII tag.
        let tables: [([u8; 4], Vec<u8>); 8] = [
            (*b"OS/2", os2),
            (*b"cmap", cmap),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"hmtx", hmtx),
            (*b"maxp", maxp),
            (*b"name", name),
            (*b"post", post),
        ];

        let num_tables = tables.len() as u16;
        let entry_sel = (tables.len() as u32).ilog2() as u16;
        let search_rng = 16u16 << entry_sel;
        let rng_shift = num_tables * 16 - search_rng;

        let mut out = Vec::new();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&num_tables.to_be_bytes());
        out.extend_from_slice(&search_rng.to_be_bytes());
        out.extend_from_slice(&entry_sel.to_be_bytes());
        out.extend_from_slice(&rng_shift.to_be_bytes());

        let mut offset = 12usize + tables.len() * 16;
        for (tag, data) in &tables {
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    /// Creates a minimal synthetic WOLF `data_root` with an empty `CommonEvent.dat` and a
    /// bootable `MapData/TitleMap.mps` containing `BOOT_EVENT` (event ID 2).
    pub(super) fn create_synthetic_bootable_data_root(tag: &str) -> PathBuf {
        use wolf_format::commonevent::CommonEventData;
        use wolf_format::mps::Map;

        let dir =
            std::env::temp_dir().join(format!("wolf_shell_session_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("BasicData")).expect("create BasicData");
        fs::create_dir_all(dir.join("MapData")).expect("create MapData");
        fs::create_dir_all(dir.join("Save")).expect("create Save");

        let mut empty_ce = Vec::with_capacity(16);
        empty_ce.extend_from_slice(&CommonEventData::MAGIC);
        empty_ce.push(0x00);
        empty_ce.extend_from_slice(&CommonEventData::MAGIC_TYPE);
        empty_ce.push(0x8F);
        empty_ce.extend_from_slice(&0u32.to_le_bytes());
        empty_ce.push(0x8F);
        fs::write(dir.join("BasicData").join("CommonEvent.dat"), &empty_ce)
            .expect("write CommonEvent.dat");

        // Minimal TitleMap.mps containing BOOT_EVENT (id = 2) with one page.
        let mut mps = Vec::new();
        mps.extend_from_slice(&Map::MAGIC);
        mps.push(0x55);
        mps.extend_from_slice(&Map::MAGIC2);
        mps.extend_from_slice(&Map::UNKNOWN1.to_le_bytes());
        mps.push(0x66);
        mps.extend_from_slice(&0u32.to_le_bytes());
        mps.extend_from_slice(&0u32.to_le_bytes());
        mps.extend_from_slice(&16u32.to_le_bytes());
        mps.extend_from_slice(&16u32.to_le_bytes());
        mps.extend_from_slice(&1u32.to_le_bytes()); // 1 event
        mps.extend_from_slice(&Map::EMPTY_TILE.to_le_bytes());
        mps.push(Map::EVENT_MAGIC);
        mps.extend_from_slice(&Map::EVENT_MAGIC2.to_le_bytes());
        mps.extend_from_slice(&2u32.to_le_bytes()); // BOOT_EVENT = 2
        mps.extend_from_slice(&5u32.to_le_bytes()); // "boot\0"
        mps.extend_from_slice(b"boot\0");
        mps.extend_from_slice(&0u32.to_le_bytes());
        mps.extend_from_slice(&0u32.to_le_bytes());
        mps.extend_from_slice(&1u32.to_le_bytes());
        mps.extend_from_slice(&Map::EVENT_SEPARATOR.to_le_bytes());
        mps.push(Map::PAGE_MAGIC);
        mps.extend_from_slice(&u32::MAX.to_le_bytes());
        mps.extend_from_slice(&0u32.to_le_bytes());
        mps.extend_from_slice(&[2, 1, 255, 0]);
        mps.push(0); // trigger
        mps.extend_from_slice(&[0u8; 4]);
        mps.extend_from_slice(&[0u8; 16]);
        mps.extend_from_slice(&[0u8; 16]);
        mps.extend_from_slice(&[0u8; 6]);
        mps.extend_from_slice(&0u32.to_le_bytes());
        mps.extend_from_slice(&1u32.to_le_bytes());
        mps.extend_from_slice(&[0u8, 0, 0]);
        mps.extend_from_slice(&3u32.to_le_bytes());
        mps.extend_from_slice(&[0, 0, 0]);
        mps.push(Map::PAGE_FOOTER);
        mps.push(Map::EVENT_FOOTER);
        mps.push(Map::FOOTER);
        fs::write(dir.join("MapData").join("TitleMap.mps"), &mps).expect("write TitleMap.mps");

        dir
    }

    #[test]
    fn backlog_keeps_message_events_across_load_title_and_game_rebuild_only_in_session() {
        use wolf_format::command::{Command, Slot, Tail};
        use wolf_vm::program::Program;

        fn say(session: &mut ShellSession, text: &str) {
            let slot = Slot::Command(Box::new(Command {
                param_count: 1,
                opcode: 101,
                params: vec![],
                branch_depth: 0,
                strings: vec![text.to_owned()],
                tail: Tail::None,
            }));
            let program = Program::from_slots(800, "dialogue", vec![slot]);
            let id = session.game.vm.start_program(Arc::new(program)).unwrap();
            session.step_logic_only(false);
            assert_eq!(session.game.message_history().last().unwrap().text, text);
            session.game.vm.stop_instance(id);
            session.game.messages.clear();
        }

        let root = create_synthetic_bootable_data_root("backlog_reload");
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(root.join("cfg")),
            no_audio: true,
            ..LaunchOptions::default()
        };
        let slot = root.join("Save/SaveData01.sav");
        fs::write(&slot, synthetic_valid_save("backlog")).unwrap();
        let mut session = ShellSession::open(&opts, true).unwrap();
        say(&mut session, "before");
        say(&mut session, "same");
        session.game.request_load(&slot).unwrap();
        session.step_logic_only(false);
        assert!(session.game.message_history().is_empty());
        assert!(session.game.take_load_failure().is_none());
        say(&mut session, "same");
        say(&mut session, "same");
        session.game.reset_to_title();
        assert!(session.game.message_history().is_empty());
        let map = session.game.current_map.clone().unwrap();
        session.game.start_pages(&map, None);
        say(&mut session, "after");
        for _ in 0..2 {
            session.open_backlog();
            assert_eq!(
                session.overlay.backlog.entries,
                ["before", "same", "same", "same", "after"]
            );
            session.overlay.backlog.close();
        }
        session.reload_after_save_transfer();
        session.open_backlog();
        assert_eq!(
            session.overlay.backlog.entries,
            ["before", "same", "same", "same", "after"]
        );
        session.overlay.backlog.close();
        for index in 0..=200 {
            say(&mut session, &format!("line {index}"));
        }
        session.open_backlog();
        assert_eq!(session.overlay.backlog.entries.len(), 200);
        assert_eq!(session.overlay.backlog.entries[0], "line 1");
        assert_eq!(session.overlay.backlog.entries[199], "line 200");
        session.overlay.backlog.close();
        session.game.reset_to_title();
        say(&mut session, "line 200");
        session.open_backlog();
        assert_eq!(session.overlay.backlog.entries.len(), 200);
        assert_eq!(session.overlay.backlog.entries[0], "line 2");
        assert_eq!(
            session.overlay.backlog.entries[198..],
            ["line 200", "line 200"]
        );
        drop(session);
        let mut restarted = ShellSession::open(&opts, true).unwrap();
        restarted.game.load_save(&slot).unwrap();
        restarted.open_backlog();
        assert!(restarted.overlay.backlog.entries.is_empty());
        drop(restarted);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reload_after_save_transfer_preserves_fallback_font_metrics() {
        let root = create_synthetic_bootable_data_root("reload_fallback_metrics");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");

        let primary_bytes = synthetic_ttf_with_name("PrimaryTest", 1000, &[('A', 600)]);
        let fallback_bytes =
            synthetic_ttf_with_name("FallbackTest", 1000, &[('A', 900), ('妹', 850)]);

        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open synthetic session");

        // Install synthetic primary + CJK + symbol fallback font sources and sync game metrics.
        let symbol_bytes = synthetic_ttf_with_name("SymbolTest", 1000, &[('▶', 700)]);
        let primary_arc: SharedFontBytes = Arc::new(primary_bytes);
        let fallback_arc: SharedFontBytes = Arc::new(fallback_bytes);
        let symbol_arc: SharedFontBytes = Arc::new(symbol_bytes);
        session.font_source = Some(Arc::clone(&primary_arc));
        session.fallback_font_sources = vec![Arc::clone(&fallback_arc), Arc::clone(&symbol_arc)];
        apply_session_font_metrics(
            &mut session.game,
            session.font_source.as_ref(),
            &session.fallback_font_sources,
        );

        let before = session
            .game
            .font_metrics
            .as_ref()
            .expect("font metrics installed before reload");
        assert_eq!(before.fallback_count(), 2);
        assert_eq!(before.advance('A', 20.0), 12.0);
        assert_eq!(before.advance('妹', 20.0), 17.0);
        assert_eq!(before.advance('▶', 20.0), 14.0);

        // Reload constructs a brand-new `Game` instance and must replay primary and all fallbacks.
        session.reload_after_save_transfer();
        assert!(
            session.game.on_title_screen(),
            "reload_after_save_transfer must boot fresh Game onto title screen"
        );
        let after = session
            .game
            .font_metrics
            .as_ref()
            .expect("font metrics preserved after reload");
        assert_eq!(after.fallback_count(), 2);
        assert_eq!(after.advance('A', 20.0), 12.0);
        assert_eq!(after.advance('妹', 20.0), 17.0);
        assert_eq!(after.advance('▶', 20.0), 14.0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn try_install_fallback_font_path_syncs_game_metrics_and_survives_reload() {
        let Ok(mut renderer) = Renderer::new_offscreen() else {
            eprintln!(
                "skipping try_install_fallback_font_path test: offscreen renderer unavailable"
            );
            return;
        };

        let root = create_synthetic_bootable_data_root("try_install_fallback_sync");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");

        let primary_bytes = synthetic_ttf_with_name("PrimarySync", 1000, &[('A', 600)]);
        let fallback_bytes =
            synthetic_ttf_with_name("FallbackSync", 1000, &[('A', 900), ('妹', 850)]);
        let fallback_path = root.join("fallback_sync.ttf");
        fs::write(&fallback_path, &fallback_bytes).expect("write fallback font");

        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open synthetic session");

        // Install synthetic primary font onto both session/game and renderer.
        let primary_path = root.join("primary_sync.ttf");
        fs::write(&primary_path, &primary_bytes).expect("write primary font");
        let primary_arc: SharedFontBytes = Arc::new(primary_bytes);
        session.font_source = Some(Arc::clone(&primary_arc));
        session.fallback_font_sources.clear();
        session.installed_font_paths = vec![primary_path.clone()];
        assert!(session.game.set_font_metrics_slice((*primary_arc).as_ref()));
        session.install_renderer_font(&mut renderer);

        let gen_before = session.game.font_metrics_generation();
        assert_eq!(
            session
                .game
                .font_metrics
                .as_ref()
                .expect("primary metrics")
                .advance('妹', 20.0),
            20.0
        );

        // Attempting to install the already-loaded primary font path as fallback is a no-op.
        assert_eq!(
            session.try_install_fallback_font_path(&mut renderer, &primary_path),
            Ok(false)
        );
        assert_eq!(session.game.font_metrics_generation(), gen_before);
        assert!(session.fallback_font_sources.is_empty());

        // Installing fallback via try_install_fallback_font_path must sync game metrics immediately.
        assert_eq!(
            session.try_install_fallback_font_path(&mut renderer, &fallback_path),
            Ok(true)
        );
        let gen_after = session.game.font_metrics_generation();
        assert_eq!(gen_after, gen_before.wrapping_add(1));
        let metrics = session
            .game
            .font_metrics
            .as_ref()
            .expect("primary + fallback metrics");
        assert_eq!(metrics.fallback_count(), 1);
        assert_eq!(metrics.advance('A', 20.0), 12.0);
        assert_eq!(metrics.advance('妹', 20.0), 17.0);

        // Repeat call is a no-op and does not bump generation again.
        assert_eq!(
            session.try_install_fallback_font_path(&mut renderer, &fallback_path),
            Ok(false)
        );
        assert_eq!(session.game.font_metrics_generation(), gen_after);

        // Reloading after save transfer preserves fallback metrics on the fresh Game.
        session.reload_after_save_transfer();
        let reloaded = session
            .game
            .font_metrics
            .as_ref()
            .expect("reloaded metrics");
        assert_eq!(reloaded.fallback_count(), 1);
        assert_eq!(reloaded.advance('A', 20.0), 12.0);
        assert_eq!(reloaded.advance('妹', 20.0), 17.0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn lazy_fallback_loads_cjk_before_symbol_and_skips_duplicate_primary_path() {
        let Ok(mut renderer) = Renderer::new_offscreen() else {
            eprintln!("skipping lazy fallback cascade test: offscreen renderer unavailable");
            return;
        };

        let root = create_synthetic_bootable_data_root("lazy_fallback_cascade");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");

        let primary_bytes =
            synthetic_ttf_with_name("PrimarySubset", 1000, &[('A', 600), ('妹', 850)]);
        let cjk_bytes =
            synthetic_ttf_with_name("SystemCjk", 1000, &[('A', 900), ('妹', 850), ('汉', 850)]);
        let symbol_bytes = synthetic_ttf_with_name("SystemSym", 1000, &[('▶', 700)]);

        let primary_path = root.join("Lolita.ttf");
        let cjk_path = root.join("msyhbd.ttc");
        let symbol_path = root.join("seguisym.ttf");
        fs::write(&primary_path, &primary_bytes).expect("write primary");
        fs::write(&cjk_path, &cjk_bytes).expect("write cjk");
        fs::write(&symbol_path, &symbol_bytes).expect("write symbol");

        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir.clone()),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open synthetic session");
        assert_eq!(session.installed_font_paths, vec![primary_path.clone()]);
        session.install_renderer_font(&mut renderer);

        // Bundled Japanese subsets may omit simplified Chinese glyphs.
        let empty_ui = ui_render::UiOverlayFrame::default();
        session.game.messages = vec![wolf_game::Message {
            text: "A汉".to_owned(),
            face: None,
            frames: 0,
        }];
        let _ = session
            .render_bridge
            .prepare_frame(&mut session.game, &mut renderer, false);
        renderer.present();
        assert!(
            session.render_bridge.has_missing_glyphs(&renderer),
            "primary subset font must report missing CJK glyph before fallback"
        );

        let mut symbol_probed = false;
        let _ = session.try_lazy_missing_glyph_fallbacks(
            &mut renderer,
            &empty_ui,
            || Some(cjk_path.clone()),
            || {
                symbol_probed = true;
                Some(symbol_path.clone())
            },
        );
        assert!(session.cjk_fallback_attempted);
        assert!(!session.symbol_fallback_attempted);
        assert!(
            !symbol_probed,
            "symbol fallback must stay lazy when CJK resolved all missing glyphs"
        );
        assert!(!session.render_bridge.has_missing_glyphs(&renderer));
        assert_eq!(session.fallback_font_sources.len(), 1);
        assert_eq!(
            session.installed_font_paths,
            vec![primary_path.clone(), cjk_path.clone()]
        );

        // Stage 2: a subsequent frame with missing symbol `'▶'` triggers symbol fallback
        // without re-running CJK discovery.
        session.game.messages = vec![wolf_game::Message {
            text: "A妹汉▶".to_owned(),
            face: None,
            frames: 0,
        }];
        let _ = session
            .render_bridge
            .prepare_frame(&mut session.game, &mut renderer, false);
        renderer.present();
        assert!(
            session.render_bridge.has_missing_glyphs(&renderer),
            "symbol glyph must be missing after CJK-only fallback"
        );

        let mut cjk_probed_again = false;
        let _ = session.try_lazy_missing_glyph_fallbacks(
            &mut renderer,
            &empty_ui,
            || {
                cjk_probed_again = true;
                Some(cjk_path.clone())
            },
            || Some(symbol_path.clone()),
        );
        assert!(!cjk_probed_again);
        assert!(session.symbol_fallback_attempted);
        assert!(!session.render_bridge.has_missing_glyphs(&renderer));
        assert_eq!(session.fallback_font_sources.len(), 2);
        assert_eq!(
            session.installed_font_paths,
            vec![primary_path, cjk_path.clone(), symbol_path.clone()]
        );

        // Reloading preserves both CJK and symbol fallback metrics in order.
        session.reload_after_save_transfer();
        let reloaded = session
            .game
            .font_metrics
            .as_ref()
            .expect("reloaded font metrics");
        assert_eq!(reloaded.fallback_count(), 2);
        assert_eq!(reloaded.advance('A', 20.0), 12.0);
        assert_eq!(reloaded.advance('妹', 20.0), 17.0);
        assert_eq!(reloaded.advance('汉', 20.0), 17.0);
        assert_eq!(reloaded.advance('▶', 20.0), 14.0);

        // Stage 3: when bundled font is missing and the system CJK font is already the primary
        // font, Stage 1 must skip reinstalling the primary path and fall straight through to
        // Stage 2 (symbol fallback) in the same frame.
        let mut session2 = ShellSession::open(&opts, true).expect("open second synthetic session");
        let cjk_arc: SharedFontBytes = Arc::new(cjk_bytes);
        session2.font_source = Some(Arc::clone(&cjk_arc));
        session2.fallback_font_sources.clear();
        session2.installed_font_paths = vec![cjk_path.clone()];
        assert!(session2.game.set_font_metrics_slice((*cjk_arc).as_ref()));
        session2.install_renderer_font(&mut renderer);

        session2.game.messages = vec![wolf_game::Message {
            text: "A妹▶".to_owned(),
            face: None,
            frames: 0,
        }];
        let _ = session2
            .render_bridge
            .prepare_frame(&mut session2.game, &mut renderer, false);
        renderer.present();
        assert!(session2.render_bridge.has_missing_glyphs(&renderer));

        let _ = session2.try_lazy_missing_glyph_fallbacks(
            &mut renderer,
            &empty_ui,
            || Some(cjk_path.clone()),
            || Some(symbol_path.clone()),
        );
        assert!(session2.cjk_fallback_attempted);
        assert!(session2.symbol_fallback_attempted);
        assert!(!session2.render_bridge.has_missing_glyphs(&renderer));
        assert_eq!(
            session2.fallback_font_sources.len(),
            1,
            "duplicate primary CJK path must not be installed as a fallback"
        );
        assert_eq!(session2.installed_font_paths, vec![cjk_path, symbol_path]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn quick_settings_desktop_and_touch_mode_row_3_and_auto_save_slot_persist() {
        use crate::ui_state::{QuickSettingsClick, QuickSettingsRow};

        // 1. Desktop mode (`touch_mode = false`): row 3 toggles `remember_window` without
        //    altering `dock_visible`, and auto-save slots 5..=20 persist verbatim.
        let desktop_root = create_synthetic_bootable_data_root("qs_desktop_row3");
        let desktop_cfg_dir = desktop_root.join("cfg");
        fs::create_dir_all(&desktop_cfg_dir).expect("create desktop cfg dir");
        let desktop_opts = LaunchOptions {
            data_root: Some(desktop_root.clone()),
            save_dir: Some(desktop_root.join("Save")),
            config_dir: Some(desktop_cfg_dir.clone()),
            entry: EntryMode::Boot,
            no_audio: true,
            touch_mode: false,
            ..LaunchOptions::default()
        };
        let mut desktop = ShellSession::open(&desktop_opts, true).expect("open desktop session");
        assert!(desktop.config.remember_window);
        assert!(desktop.config.dock_visible);
        assert!(!desktop.quick_dock.visible);

        assert!(desktop.toggle_quick_settings());
        assert!(!desktop.overlay.quick_settings.touch_mode);
        assert_eq!(
            desktop.overlay.quick_settings.row_kind(3),
            Some(QuickSettingsRow::RememberWindow)
        );
        assert_eq!(QuickSettingsRow::RememberWindow.label(), "记住窗口位置");

        desktop.overlay.quick_settings.cursor = 3;
        let change = desktop
            .overlay
            .quick_settings
            .step_current(1)
            .expect("row 3 desktop step must emit change");
        assert_eq!(change, QuickSettingsChange::RememberWindow(false));
        desktop.apply_quick_settings_change(change, None);
        assert!(!desktop.config.remember_window);
        assert!(desktop.config.dock_visible);

        desktop.apply_quick_settings_change(QuickSettingsChange::AutoSaveSlot(Some(20)), None);
        assert_eq!(desktop.config.auto_save_slot, Some(20));
        assert!(!desktop.toggle_quick_settings());

        let desktop_saved =
            FrontendConfig::load(&desktop_cfg_dir.join(CONFIG_FILENAME)).expect("load desktop cfg");
        assert!(!desktop_saved.remember_window);
        assert!(desktop_saved.dock_visible);
        assert_eq!(desktop_saved.auto_save_slot, Some(20));

        // 2. Touch mode (`touch_mode = true`): row 3 switches to `TouchDock` (`快捷悬浮条`),
        //    updates `config.dock_visible` + live `quick_dock.visible`, and persists across reload.
        let touch_root = create_synthetic_bootable_data_root("qs_touch_row3");
        let touch_cfg_dir = touch_root.join("cfg");
        fs::create_dir_all(&touch_cfg_dir).expect("create touch cfg dir");
        let touch_opts = LaunchOptions {
            data_root: Some(touch_root.clone()),
            save_dir: Some(touch_root.join("Save")),
            config_dir: Some(touch_cfg_dir.clone()),
            entry: EntryMode::Boot,
            no_audio: true,
            touch_mode: true,
            ..LaunchOptions::default()
        };
        let mut touch = ShellSession::open(&touch_opts, true).expect("open touch session");
        assert!(touch.config.dock_visible);
        assert!(touch.config.remember_window);
        // Touch boot starts on the title screen, where the floating dock is gated off.
        assert!(touch.game.on_title_screen());
        assert!(!touch.quick_dock.visible);
        // Entering a playable map reveals the dock.
        let map = touch
            .game
            .current_map
            .clone()
            .expect("booted touch session has a map");
        let _ = touch.game.start_pages(&map, None);
        touch.sync_quick_dock_state();
        assert!(!touch.game.on_title_screen());
        assert!(touch.quick_dock.visible);

        // Opening QuickSettings hides the floating dock while the modal panel is active,
        // and exposes row 3 as `TouchDock`.
        assert!(touch.toggle_quick_settings());
        assert!(touch.overlay.quick_settings.touch_mode);
        assert!(!touch.quick_dock.visible);
        assert_eq!(
            touch.overlay.quick_settings.row_kind(3),
            Some(QuickSettingsRow::TouchDock)
        );
        assert_eq!(QuickSettingsRow::TouchDock.label(), "快捷悬浮条");
        assert_eq!(
            QuickSettingsRow::TouchDock.segment_labels(),
            &["自动淡出", "隐藏"]
        );

        // Tap segment 1 ("隐藏") on row 3 -> emits `TouchDock(false)`.
        let ctrl3 = QuickSettingsState::control_rect(3);
        let click = touch
            .overlay
            .quick_settings
            .on_mouse_click(ctrl3.x + ctrl3.w * 0.75, ctrl3.y + ctrl3.h * 0.5);
        assert_eq!(
            click,
            QuickSettingsClick::Changed(QuickSettingsChange::TouchDock(false))
        );
        if let QuickSettingsClick::Changed(change) = click {
            touch.apply_quick_settings_change(change, None);
        }
        assert!(!touch.config.dock_visible);
        assert!(touch.config.remember_window);
        assert!(!touch.quick_dock.visible);

        // Closing QuickSettings keeps `quick_dock.visible == false` because `dock_visible == false`.
        assert!(!touch.toggle_quick_settings());
        assert!(!touch.quick_dock.visible);

        // Persisted `frontend.cfg` preserves `dock_visible=false` across session reload.
        let touch_saved =
            FrontendConfig::load(&touch_cfg_dir.join(CONFIG_FILENAME)).expect("load touch cfg");
        assert!(!touch_saved.dock_visible);
        assert!(touch_saved.remember_window);

        let mut reloaded_touch =
            ShellSession::open(&touch_opts, true).expect("reopen touch session");
        assert!(!reloaded_touch.config.dock_visible);
        assert!(!reloaded_touch.quick_dock.visible);
        let map = reloaded_touch
            .game
            .current_map
            .clone()
            .expect("reopened touch session has a map");
        let _ = reloaded_touch.game.start_pages(&map, None);

        // Re-open QuickSettings via toggle and restore `TouchDock(true)` ("自动淡出").
        assert!(reloaded_touch.toggle_quick_settings());
        assert!(!reloaded_touch.overlay.quick_settings.dock_visible);
        let click_restore = reloaded_touch
            .overlay
            .quick_settings
            .on_mouse_click(ctrl3.x + ctrl3.w * 0.25, ctrl3.y + ctrl3.h * 0.5);
        assert_eq!(
            click_restore,
            QuickSettingsClick::Changed(QuickSettingsChange::TouchDock(true))
        );
        if let QuickSettingsClick::Changed(change) = click_restore {
            reloaded_touch.apply_quick_settings_change(change, None);
        }
        assert!(reloaded_touch.config.dock_visible);
        // Once QuickSettings closes, the floating quick-dock becomes visible again immediately.
        assert!(!reloaded_touch.toggle_quick_settings());
        assert!(reloaded_touch.quick_dock.visible);
        let restored_cfg =
            FrontendConfig::load(&touch_cfg_dir.join(CONFIG_FILENAME)).expect("load restored cfg");
        assert!(restored_cfg.dock_visible);

        let _ = fs::remove_dir_all(&desktop_root);
        let _ = fs::remove_dir_all(&touch_root);
    }

    #[test]
    fn classify_bench_phase_transitions_boot_title_save_grid_gameplay() {
        // Boot splash before root title menu or choices become active.
        assert_eq!(classify_bench_phase(true, false, false), "boot");
        // Root title menu or choices active.
        assert_eq!(classify_bench_phase(true, true, false), "title");
        // Save/load grid open from title takes precedence over title_menu_ready.
        assert_eq!(classify_bench_phase(true, true, true), "save_grid");
        assert_eq!(classify_bench_phase(true, false, true), "save_grid");
        // Once out of title screen, gameplay takes precedence over all title flags.
        assert_eq!(classify_bench_phase(false, false, false), "gameplay");
        assert_eq!(classify_bench_phase(false, true, false), "gameplay");
        assert_eq!(classify_bench_phase(false, true, true), "gameplay");
    }

    #[test]
    fn format_bench_state_json_produces_valid_single_line_json() {
        let json = format_bench_state_json("title", 42, true, 1850, 1);
        assert_eq!(
            json,
            "{\"phase\": \"title\", \"frame_index\": 42, \"on_title\": true, \"elapsed_ms\": 1850, \"scene_epoch\": 1}\n"
        );
        assert_eq!(json.lines().count(), 1);
        assert!(json.ends_with('\n'));

        let gameplay = format_bench_state_json("gameplay", 300, false, 9500, 4);
        assert_eq!(
            gameplay,
            "{\"phase\": \"gameplay\", \"frame_index\": 300, \"on_title\": false, \"elapsed_ms\": 9500, \"scene_epoch\": 4}\n"
        );
    }

    fn free_map_snapshot_session(tag: &str) -> (PathBuf, ShellSession) {
        let root = create_synthetic_bootable_data_root(tag);
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(root.join("cfg")),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, false).unwrap();
        let map = session.game.current_map.clone().unwrap();
        session.game.start_pages(&map, None);
        let mut template = wolf_save::SaveFile::parse(&recovery_slot_bytes(0)).unwrap();
        // An empty object table makes save_to capture this map instead of the fixture's map.
        template.part1.objects.clear();
        session.game.base_save = Some(template);
        (root, session)
    }

    #[test]
    fn free_map_return_prompt_preserves_progress_across_background_kill() {
        let (root, mut session) = free_map_snapshot_session("return_prompt_resume");
        let snapshot = session.save_dir.join(BG_RESUME_FILENAME);
        session.game.vm.vars.set(1, 12345);
        assert_eq!(
            session.handle_android_back(),
            AndroidBackOutcome::ConfirmReturnToTitle
        );
        session.on_focus_lost(true);
        assert!(snapshot.is_file());
        session.on_focus_gained();
        assert!(!snapshot.exists());
        let modal = session.overlay.modal.as_ref().unwrap();
        assert_eq!(modal.kind, ModalKind::ConfirmReturnToTitle);
        assert_eq!(modal.confirm_selected(), ModalDecision::Cancel);

        session.on_focus_lost(true);
        let opts = session.opts.clone();
        drop(session);
        let mut resumed = ShellSession::open(&opts, false).unwrap();
        assert!(matches!(
            resumed.overlay.modal.as_ref().map(|m| &m.kind),
            Some(ModalKind::RecoverBgResume { path }) if path == &snapshot
        ));
        assert!(!resumed.handle_modal_decision(ModalDecision::Confirm));
        assert!(snapshot.is_file());
        resumed.step_logic_only(false);
        assert_eq!(resumed.game.vm.vars.get(1), 12345);
        assert!(!resumed.game.on_title_screen());
        assert!(resumed.overlay.modal.is_none());
        assert!(!snapshot.exists());

        assert_eq!(resumed.handle_escape(), EscapeAction::ConfirmReturnToTitle);
        resumed.on_focus_lost(true);
        assert!(snapshot.is_file());
        assert!(!resumed.handle_modal_decision(ModalDecision::Confirm));
        assert!(!snapshot.exists());
        drop(resumed);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn save_modals_pending_operations_and_save_grid_keep_existing_snapshot() {
        let (root, mut session) = free_map_snapshot_session("return_prompt_guards");
        let snapshot = session.save_dir.join(BG_RESUME_FILENAME);
        session.on_focus_lost(true);
        let original = fs::read(&snapshot).unwrap();
        session.game.vm.vars.set(1, 9876);
        let assert_preserved = |session: &mut ShellSession| {
            session.on_focus_lost(true);
            assert_eq!(fs::read(&snapshot).unwrap(), original);
        };
        for kind in [
            ModalKind::RecoverBgResume {
                path: snapshot.clone(),
            },
            ModalKind::RecoverSaveSlot { slot: 1 },
            ModalKind::OverwriteSave {
                slot: 1,
                label: String::new(),
            },
            ModalKind::ConfirmDeleteSave { slot: 1 },
            ModalKind::ConfirmSaveImport {
                source_path: root.join("import.zip"),
                checksum_warning: false,
                file_count: 1,
                summary: String::new(),
            },
        ] {
            session.overlay.modal = Some(ModalState::new(kind));
            assert_preserved(&mut session);
        }

        session.overlay.modal = None;
        assert_eq!(session.handle_escape(), EscapeAction::ConfirmReturnToTitle);
        session.overlay.bg_resume.pending_delete = true;
        assert_preserved(&mut session);
        session.overlay.bg_resume.pending_delete = false;
        session.retrying_slot = Some(session.save_dir.join("SaveData01.sav"));
        assert_preserved(&mut session);
        session.retrying_slot = None;
        session.overwrite_guard.confirmed_overwrite_click = Some([100, 100]);
        assert_preserved(&mut session);
        session.overwrite_guard.confirmed_overwrite_click = None;
        assert_eq!(session.handle_escape(), EscapeAction::CloseModal);

        for event in [131, 132] {
            let mut menu = wolf_vm::program::Program::from_slots(event, "menu", Vec::new());
            menu.self_base = wolf_vm::program::COMMON_SELF_BASE;
            let id = session.game.vm.start_program(Arc::new(menu)).unwrap();
            assert!(session.game.in_submenu());
            assert_eq!(session.save_return_button_visible(), event == 131);
            session.open_return_to_title_modal();
            assert_preserved(&mut session);
            assert_eq!(session.handle_escape(), EscapeAction::CloseModal);
            session.game.vm.stop_instance(id);
        }
        drop(session);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unprobed_boot_focus_keeps_snapshot_available_for_title_validation() {
        let root = create_synthetic_bootable_data_root("boot_snapshot_probe");
        let save_dir = root.join("Save");
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(save_dir.clone()),
            config_dir: Some(root.join("cfg")),
            entry: EntryMode::Boot,
            frames: Some(1),
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut previous = ShellSession::open(&opts, false).expect("previous session");
        let snapshot = save_dir.join(BG_RESUME_FILENAME);
        let bytes = crate::save_transfer::save_fixture::synthetic_valid_save("progress");
        fs::write(&snapshot, &bytes).expect("snapshot");
        previous.shutdown_clean_with_reason("device_lost_exhausted");
        drop(previous);
        let mut next = ShellSession::open(&opts, false).expect("boot session");
        assert!(!next.overlay.bg_resume.checked);
        next.on_focus_gained_deferred_audio();
        assert_eq!(fs::read(&snapshot).expect("unprobed snapshot"), bytes);
        probe_bg_resume_with_validation(&mut next.overlay, &mut next.flight, &save_dir);
        assert!(next.overlay.bg_resume.checked);
        assert!(matches!(
            next.overlay.modal.as_ref().map(|m| &m.kind),
            Some(ModalKind::RecoverBgResume { .. })
        ));
        next.on_focus_gained_deferred_audio();
        assert_eq!(fs::read(&snapshot).expect("offered snapshot"), bytes);
        next.shutdown_clean_with_reason("device_lost_exhausted");
        drop(next);
        fs::remove_dir_all(root).expect("cleanup");
    }

    fn assert_offscreen_completion(
        tag: &str,
        frames: Option<u64>,
        expected_frames: u64,
        reason: &str,
        run: impl FnOnce(&LaunchOptions) -> HeadlessReport,
    ) {
        let root = create_synthetic_bootable_data_root(tag);
        let report = root.join("bench.json");
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(root.join("cfg")),
            bench_json: Some(report.clone()),
            frames,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let result = run(&opts);
        assert_eq!(result.frames_run, expected_frames);
        assert_eq!(result.bench_json_path.as_ref(), Some(&report));
        let json = fs::read_to_string(report).expect("final report");
        assert!(json.contains(&format!(r#""frames_run": {expected_frames},"#)));
        assert!(json.contains(&format!(r#""exit_reason": "{reason}""#)));
        let flight = fs::read_to_string(root.join("cfg/flight_recorder.log")).expect("flight log");
        assert_eq!(
            flight.matches("first_frame_done").count(),
            usize::from(expected_frames > 0)
        );
        let reasons: Vec<_> = flight
            .lines()
            .filter_map(|line| line.split_once("shutdown reason=").map(|(_, value)| value))
            .collect();
        assert_eq!(reasons, [reason]);
        assert!(flight.lines().last().unwrap().contains("[clean_exit]"));
        fs::remove_dir_all(root).expect("cleanup synthetic root");
    }

    #[test]
    fn offscreen_reports_distinguish_explicit_frame_limits_from_default_completion() {
        for (frames, quit_at, expected_frames, reason) in [
            (None, None, 120, "clean_exit"),
            (None, Some(1), 1, "quit_requested"),
            (Some(0), None, 0, "frames_limit"),
            (Some(2), None, 2, "frames_limit"),
            (Some(120), None, 120, "frames_limit"),
            (Some(5), Some(2), 2, "quit_requested"),
            (Some(2), Some(2), 2, "quit_requested"),
        ] {
            assert_offscreen_completion(
                "offscreen_completion",
                frames,
                expected_frames,
                reason,
                |opts| {
                    let mut session = ShellSession::open(opts, true).expect("synthetic session");
                    let completion_reason = session.run_headless_frames(|session| {
                        assert_eq!(
                            session
                                .flight
                                .entries()
                                .iter()
                                .any(|line| line.ends_with(" first_frame_done")),
                            session.frame_index > 0
                        );
                        if quit_at == Some(session.frame_index + 1) {
                            session.game.quit_requested = true;
                        }
                        session.step_logic_only(false)
                    });
                    session
                        .finish_headless(completion_reason, 0, None)
                        .expect("offscreen completion")
                },
            );
        }
    }

    #[test]
    fn offscreen_bench_write_failure_shuts_down_with_event_loop_error() {
        let root = create_synthetic_bootable_data_root("offscreen_bench_failure");
        let blocked = root.join("blocked");
        fs::write(&blocked, b"file").expect("block report directory");
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(root.join("cfg")),
            bench_json: Some(blocked.join("bench.json")),
            frames: Some(1),
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("synthetic session");
        let reason = session.run_headless_frames(|session| session.step_logic_only(false));
        let (error, _) = session
            .finish_headless(reason, 0, None)
            .expect_err("unwritable report must fail");
        assert_eq!(error, crate::lifecycle::ExitReason::EventLoopError);
        let flight = fs::read_to_string(root.join("cfg/flight_recorder.log")).expect("flight log");
        let unavailable = flight.find("diagnostic report unavailable").unwrap();
        let shutdown = flight.find("shutdown reason=event_loop_error").unwrap();
        assert!(unavailable < shutdown && shutdown < flight.find("[clean_exit]").unwrap());
        assert_eq!(flight.matches("shutdown reason=").count(), 1);
        drop(session);
        fs::remove_dir_all(root).expect("cleanup synthetic root");
    }

    #[test]
    fn offscreen_renderer_reports_completion_when_available() {
        match Renderer::new_offscreen() {
            Ok(_) => {}
            Err(wolf_render::RenderError::NoAdapter { .. }) => {
                eprintln!("skipping offscreen renderer integration: no compatible GPU adapter");
                return;
            }
            Err(err) => panic!("offscreen renderer probe failed: {err}"),
        }
        for (frames, expected_frames, reason) in
            [(None, 120, "clean_exit"), (Some(2), 2, "frames_limit")]
        {
            assert_offscreen_completion(
                "offscreen_renderer",
                frames,
                expected_frames,
                reason,
                |opts| ShellSession::run_headless_detailed(opts).expect("offscreen completion"),
            );
        }
    }

    #[test]
    fn lost_display_shutdown_preserves_snapshot_and_writes_the_actual_exit_reason() {
        let root = create_synthetic_bootable_data_root("display_shutdown");
        let save_dir = root.join("Save");
        fs::create_dir_all(&save_dir).expect("save dir");
        let report = root.join("exit.json");
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(save_dir.clone()),
            config_dir: Some(root.join("cfg")),
            bench_json: Some(report.clone()),
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, false).expect("session");
        let snapshot = save_dir.join(BG_RESUME_FILENAME);
        fs::write(&snapshot, b"isolated progress").expect("snapshot");
        session.shutdown_clean_with_reason("device_lost_exhausted");
        assert_eq!(
            fs::read(&snapshot).expect("retained snapshot"),
            b"isolated progress"
        );
        let json = fs::read_to_string(&report).expect("final report");
        assert!(
            json.contains(r#""exit_reason": "device_lost_exhausted""#),
            "{json}"
        );
        session.shutdown_clean();
        assert!(snapshot.is_file());
        assert_eq!(fs::read_to_string(report).expect("unchanged report"), json);
        drop(session);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn session_open_writes_startup_flight_markers_and_bench_state_and_shutdown_reason() {
        let root = create_synthetic_bootable_data_root("flight_and_bench_state");
        let cfg_dir = root.join("cfg");
        let state_path = root.join("bench_state.json");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");

        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir.clone()),
            entry: EntryMode::Boot,
            no_audio: true,
            bench_state_file: Some(state_path.clone()),
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open synthetic session");

        // Initial bench state file is written immediately on session open.
        let initial_state = fs::read_to_string(&state_path).expect("read initial bench state");
        assert!(initial_state.contains("\"phase\": \"boot\""));
        assert!(initial_state.contains("\"frame_index\": 0"));
        assert!(initial_state.contains("\"on_title\": true"));
        assert!(initial_state.contains("\"scene_epoch\": 0"));

        // Ticking once with unchanged state does not fail and shutdown writes reason + [clean_exit].
        let _ = session.step_logic_only(false);
        session.shutdown_clean_with_reason("quit_requested");
        // Idempotent second shutdown must not append another entry.
        session.shutdown_clean();

        let flight_log =
            fs::read_to_string(cfg_dir.join(crate::flight_recorder::FLIGHT_LOG_FILENAME))
                .expect("read flight_recorder.log");
        assert!(flight_log.contains("open entry=boot headless=true touch=false"));
        assert!(flight_log.contains("game_data_loaded"));
        assert!(flight_log.contains("font_loaded primary="));
        assert!(flight_log.contains("audio_init_done enabled=false"));
        assert!(flight_log.contains("boot_done entry=boot"));
        assert!(flight_log.contains("shutdown reason=quit_requested"));
        assert!(flight_log.contains("[clean_exit]"));
        assert!(
            flight_log.find("shutdown reason=quit_requested").unwrap()
                < flight_log.find("[clean_exit]").unwrap(),
            "shutdown reason must appear before [clean_exit]: {flight_log}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn session_open_succeeds_in_memory_only_flight_mode_when_config_dir_unwritable() {
        let root = create_synthetic_bootable_data_root("unwritable_cfg_dir");
        let blocker = root.join("cfg_blocker_file");
        fs::write(&blocker, b"not a directory").expect("create regular file blocker");
        let unwritable_cfg_dir = blocker.join("nested_cfg");

        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(unwritable_cfg_dir),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true)
            .expect("session open must degrade flight recorder instead of failing");
        assert!(!session.flight.is_persistence_enabled());

        session.flight.record("resize 1280x720");
        let _ = session.step_logic_only(false);
        session.shutdown_clean_with_reason("event_loop_error");

        let memory_log = session.flight.serialized();
        assert!(memory_log.contains("open entry=boot headless=true touch=false"));
        assert!(memory_log.contains("game_data_loaded"));
        assert!(memory_log.contains("boot_done entry=boot"));
        assert!(memory_log.contains("resize 1280x720"));
        assert!(memory_log.contains("shutdown reason=event_loop_error"));
        assert!(memory_log.contains("[clean_exit]"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_asset_cache_bytes_respects_cli_env_clamping_and_platform_defaults() {
        const MIB: usize = 1024 * 1024;

        // Platform defaults when neither CLI nor env is provided.
        assert_eq!(
            resolve_asset_cache_bytes(None, None, false),
            wolf_game::assets::DESKTOP_ASSET_CACHE_BYTES
        );
        assert_eq!(resolve_asset_cache_bytes(None, None, false), 32 * MIB);
        assert_eq!(
            resolve_asset_cache_bytes(None, None, true),
            wolf_game::assets::MOBILE_LOW_MEMORY_CACHE_BYTES
        );
        assert_eq!(resolve_asset_cache_bytes(None, None, true), 32 * MIB);

        // Env var valid values and 16..=512 MiB clamping.
        assert_eq!(resolve_asset_cache_bytes(None, Some("80"), false), 80 * MIB);
        assert_eq!(
            resolve_asset_cache_bytes(None, Some(" 128 "), true),
            128 * MIB
        );
        assert_eq!(
            resolve_asset_cache_bytes(None, Some("4"), false),
            (ASSET_CACHE_MIN_MB as usize) * MIB
        );
        assert_eq!(
            resolve_asset_cache_bytes(None, Some("0"), true),
            (ASSET_CACHE_MIN_MB as usize) * MIB
        );
        assert_eq!(
            resolve_asset_cache_bytes(None, Some("1024"), false),
            (ASSET_CACHE_MAX_MB as usize) * MIB
        );

        // Invalid / empty env strings fall back to platform defaults.
        assert_eq!(
            resolve_asset_cache_bytes(None, Some("nope"), false),
            32 * MIB
        );
        assert_eq!(resolve_asset_cache_bytes(None, Some(""), false), 32 * MIB);
        assert_eq!(
            resolve_asset_cache_bytes(None, Some("nope"), true),
            32 * MIB
        );
        assert_eq!(resolve_asset_cache_bytes(None, Some(""), true), 32 * MIB);

        // CLI override takes precedence over env var and is clamped to 16..=512 MiB.
        assert_eq!(
            resolve_asset_cache_bytes(Some(200), Some("80"), false),
            200 * MIB
        );
        assert_eq!(
            resolve_asset_cache_bytes(Some(4), Some("80"), false),
            (ASSET_CACHE_MIN_MB as usize) * MIB
        );
        assert_eq!(
            resolve_asset_cache_bytes(Some(999), Some("80"), true),
            (ASSET_CACHE_MAX_MB as usize) * MIB
        );
    }

    #[test]
    fn session_open_and_reload_apply_desktop_and_touch_memory_profiles() {
        const MIB: usize = 1024 * 1024;
        let root = create_synthetic_bootable_data_root("memory_profile");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");

        let env_mb = std::env::var("WOLF_ASSET_CACHE_MB").ok();
        let expected_desktop = resolve_asset_cache_bytes(None, env_mb.as_deref(), false);
        let expected_touch = resolve_asset_cache_bytes(None, env_mb.as_deref(), true);
        if env_mb.is_none() {
            assert_eq!(expected_desktop, 32 * MIB);
            assert_eq!(expected_touch, 32 * MIB);
        }

        // Desktop profile applies 32 MiB on open and preserves it across reload.
        let desktop_opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir.clone()),
            entry: EntryMode::Boot,
            no_audio: true,
            touch_mode: false,
            ..LaunchOptions::default()
        };
        let mut desktop = ShellSession::open(&desktop_opts, true).expect("open desktop session");
        assert_eq!(desktop.game.asset_cache_byte_limit(), expected_desktop);
        desktop.reload_after_save_transfer();
        assert_eq!(desktop.game.asset_cache_byte_limit(), expected_desktop);

        // Touch profile applies 32 MiB on open and preserves it across reload.
        let touch_opts = LaunchOptions {
            touch_mode: true,
            ..desktop_opts.clone()
        };
        let mut touch = ShellSession::open(&touch_opts, true).expect("open touch session");
        assert_eq!(touch.game.asset_cache_byte_limit(), expected_touch);
        touch.reload_after_save_transfer();
        assert_eq!(touch.game.asset_cache_byte_limit(), expected_touch);

        // Explicit CLI override takes precedence and survives reload.
        let cli_opts = LaunchOptions {
            asset_cache_mb: Some(128),
            ..desktop_opts
        };
        let mut custom = ShellSession::open(&cli_opts, true).expect("open cli-override session");
        assert_eq!(custom.game.asset_cache_byte_limit(), 128 * MIB);
        custom.reload_after_save_transfer();
        assert_eq!(custom.game.asset_cache_byte_limit(), 128 * MIB);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn overwrite_save_secondary_cancels_overwrite_holds_release_guard_and_queues_load() {
        let root = create_synthetic_bootable_data_root("overwrite_secondary_load");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");

        // Plant an existing SaveData02.sav so `Game::request_load` succeeds.
        let slot2_path = root.join("Save").join("SaveData02.sav");
        fs::write(&slot2_path, synthetic_valid_save("slot2")).expect("write SaveData02.sav");

        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open synthetic session");

        // Intercept an occupied save slot and arm a pending overwrite click.
        let modal_kind = session
            .overwrite_guard
            .begin_intercept(2, [366, 256], true, false)
            .expect("occupied non-loading slot must intercept");
        session.overlay.modal = Some(ModalState::new(modal_kind));
        session.touch_skip_active = true;
        session.input.latch_key_press(KeyCode::Enter);

        // Selecting the middle "读取此存档" button (ModalDecision::Secondary) discards
        // the pending overwrite click, keeps release_guard active, clears touch_skip,
        // records the flight event, and queues loading SaveData02.sav without error toast.
        assert!(!session.handle_modal_decision(ModalDecision::Secondary));
        assert!(session.overlay.modal.is_none());
        assert_eq!(session.overwrite_guard.pending_overwrite_center, None);
        assert_eq!(session.overwrite_guard.confirmed_overwrite_click, None);
        assert!(session.release_guard_active());
        assert!(!session.touch_skip_active());
        assert!(session.overlay.toast.is_none());
        assert!(session.flight.serialized().contains("load save_slot=02"));
        assert!(
            !session.game.can_idle_throttle(),
            "queued SaveRequest::Load must keep runtime active for next frame"
        );

        // Missing slot file still cancels overwrite, holds release_guard, and shows toast.
        let missing_modal = session
            .overwrite_guard
            .begin_intercept(4, [366, 488], true, false)
            .expect("occupied slot 4 intercept");
        session.overlay.modal = Some(ModalState::new(missing_modal));
        assert!(!session.handle_modal_decision(ModalDecision::Secondary));
        assert_eq!(session.overwrite_guard.pending_overwrite_center, None);
        assert!(session.release_guard_active());
        assert_eq!(
            session.overlay.toast.as_ref().map(|t| t.message.as_str()),
            Some("读取存档失败")
        );

        // Non-OverwriteSave modals treat Secondary safely as Cancel.
        session.overlay.modal = Some(ModalState::new(ModalKind::ConfirmReturnToTitle));
        session.overwrite_guard.release_guard = false;
        assert!(!session.handle_modal_decision(ModalDecision::Secondary));
        assert!(session.overlay.modal.is_none());
        assert!(session.release_guard_active());

        let _ = fs::remove_dir_all(&root);
    }

    fn recovery_slot_bytes(marker: u32) -> Vec<u8> {
        let mut save = wolf_save::SaveFile::parse(&synthetic_valid_save("slot")).unwrap();
        save.file_version = 0x80;
        save.part1.auto_tiles.resize(15, vec![0]);
        save.part1.tail_vars.resize(11, 0);
        save.part1.map_width = 64;
        save.part1.map_height = 36;
        save.part1.objects.push(save.part4.lead.clone());
        save.part3.var3 = 3;
        save.part3.row_counts = vec![302, 4, 7];
        save.part3.row_words.resize(313, 0);
        save.part3.row_words[1] = marker;
        let fields = [
            60, 100, 48, 100, 100, 100, 7, 1, 1, 1, 78, 100, 100, 100, 4, 60, 14, 21, 2, 11, 6, 0,
            1, 1, 1, 9, 18, 6, 1, 1,
        ];
        save.vardb.type_count = fields.len() as u32;
        save.vardb.types = fields
            .into_iter()
            .map(|field_count| wolf_save::vardb::VariableType {
                unknown: -1,
                dis: 0,
                field_count,
                config: vec![0; field_count as usize],
                row_count: 0,
                rows: Vec::new(),
            })
            .collect();
        save.to_bytes_rebuilt().unwrap()
    }

    fn recovery_session(tag: &str) -> (PathBuf, ShellSession, PathBuf, PathBuf) {
        let root = create_synthetic_bootable_data_root(tag);
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(root.join("cfg")),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let session = ShellSession::open(&opts, true).unwrap();
        let path = session.save_dir.join("SaveData20.sav");
        let previous = wolf_game::savegame::previous_save_path(&path);
        fs::write(&path, b"damaged").unwrap();
        fs::write(&previous, recovery_slot_bytes(12345)).unwrap();
        (root, session, path, previous)
    }

    #[test]
    fn slot_recovery_title_cancel_then_confirm_retries_through_game_frame() {
        let (root, mut session, path, previous) = recovery_session("recover_title");
        let backup = fs::read(&previous).unwrap();
        let bg = session.save_dir.join(BG_RESUME_FILENAME);
        fs::write(&bg, b"resume").unwrap();
        let hit = SaveSlotHit {
            slot: 20,
            occupied: true,
            loading: true,
            path: path.clone(),
            center: [366, 140],
        };
        for confirm in [false, true] {
            assert!(session.intercept_save_slot_hit(hit.clone()));
            session.handle_modal_decision(ModalDecision::Confirm);
            assert!(session.overlay.modal.is_none());
            assert!(session.overlay.bg_resume.pending_delete);
            session.step_logic_only(false);
            assert!(!session.overlay.bg_resume.pending_delete);
            assert!(session.game.on_title_screen());
            assert!(session.release_guard_active());
            let modal = session.overlay.modal.as_mut().unwrap();
            assert_eq!(modal.kind, ModalKind::RecoverSaveSlot { slot: 20 });
            assert_eq!(modal.button_labels(), ["从备份恢复", "取消"]);
            let button = modal.button_rects()[0];
            modal.on_mouse_move(button.x + 2.0, button.y + 2.0);
            assert_eq!(modal.confirm_selected(), ModalDecision::Cancel);
            let decision = if confirm {
                modal
                    .on_mouse_click(button.x + 2.0, button.y + 2.0)
                    .unwrap()
            } else {
                modal.confirm_selected()
            };
            assert_eq!(fs::read(&path).unwrap(), b"damaged");
            session.handle_modal_decision(decision);
            assert!(session.overlay.modal.is_none());
            assert_eq!(session.overlay.bg_resume.pending_delete, confirm);
            assert!(bg.is_file());
            assert_eq!(fs::read(&previous).unwrap(), backup);
            session.step_logic_only(false);
            if !confirm {
                assert!(session.game.on_title_screen());
                assert!(session.save_lock.is_none());
                assert_eq!(fs::read(&path).unwrap(), b"damaged");
                assert!(bg.is_file());
            }
        }
        assert_eq!(fs::read(&path).unwrap(), backup);
        assert_eq!(fs::read(&previous).unwrap(), backup);
        assert!(!bg.exists());
        assert!(!session.game.on_title_screen());
        assert_eq!(session.game.vm.vars.get(1), 12345);
        drop(session);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn slot_recovery_in_game_read_of_auto_save_slot_never_replays_overwrite() {
        let (root, mut session, path, previous) = recovery_session("recover_play");
        let other = session.save_dir.join("SaveData01.sav");
        fs::write(&other, recovery_slot_bytes(789)).unwrap();
        session.game.request_load(&other).unwrap();
        session.step_logic_only(false);
        assert!(!session.game.on_title_screen());
        session.game.set_auto_save_slot(Some(20));
        session.config.auto_save_slot = Some(20);
        assert!(session.intercept_save_slot_hit(SaveSlotHit {
            slot: 20,
            occupied: true,
            loading: false,
            path: path.clone(),
            center: [366, 140],
        }));
        session.handle_modal_decision(ModalDecision::Secondary);
        session.step_logic_only(false);
        assert_eq!(session.game.vm.vars.get(1), 789);
        let modal = session.overlay.modal.as_mut().unwrap();
        assert_eq!(modal.kind, ModalKind::RecoverSaveSlot { slot: 20 });
        modal.move_selection(-1);
        let confirm = modal.confirm_selected();
        session.handle_modal_decision(confirm);
        assert!(!session.overlay.bg_resume.pending_delete);
        assert_eq!(session.overwrite_guard.take_confirmed_click(), None);
        session.step_logic_only(false);
        assert_eq!(session.game.vm.vars.get(1), 12345);
        assert_eq!(fs::read(&path).unwrap(), fs::read(&previous).unwrap());
        assert_eq!(fs::read(&other).unwrap(), recovery_slot_bytes(789));
        drop(session);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn slot_recovery_rejects_missing_corrupt_incompatible_and_non_file_backups() {
        let (root, mut session, path, previous) = recovery_session("recover_invalid");
        let mut invalid_checksum = fs::read(&previous).unwrap();
        invalid_checksum[2] ^= 1;
        let mut system = wolf_save::SaveFile::parse(&invalid_checksum).unwrap();
        system.part1.objects.clear();
        system.vardb.types.clear();
        system.vardb.type_count = 0;
        fs::remove_file(&previous).unwrap();
        let mut reject = || {
            session.overlay.toast = None;
            session.game.request_load(&path).unwrap();
            session.step_logic_only(false);
            assert!(session.overlay.modal.is_none());
            assert!(session
                .overlay
                .toast
                .as_ref()
                .unwrap()
                .message
                .contains("失败"));
            assert_eq!(fs::read(&path).unwrap(), b"damaged");
        };
        reject();
        for bytes in [
            vec![],
            b"broken".to_vec(),
            invalid_checksum,
            synthetic_valid_save("unknown"),
            system.to_bytes_rebuilt().unwrap(),
        ] {
            fs::write(&previous, &bytes).unwrap();
            reject();
            assert_eq!(fs::read(&previous).unwrap(), bytes);
        }
        fs::File::create(&previous)
            .unwrap()
            .set_len(save_transfer::MAX_SAV_BYTES as u64 + 1)
            .unwrap();
        reject();
        fs::remove_file(&previous).unwrap();
        fs::create_dir(&previous).unwrap();
        reject();
        #[cfg(unix)]
        {
            fs::remove_dir(&previous).unwrap();
            let outside = root.join("outside.sav");
            fs::write(&outside, recovery_slot_bytes(100)).unwrap();
            std::os::unix::fs::symlink(&outside, &previous).unwrap();
            reject();
        }
        drop(session);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn slot_recovery_only_handles_failed_numbered_loads_in_current_save_dir() {
        let (root, mut session, path, _) = recovery_session("recover_paths");
        for name in [
            "System.sav",
            BG_RESUME_FILENAME,
            "SaveData00.sav",
            "SaveData1.sav",
            "SaveData100.sav",
            "SaveData01.sav.tmp",
            "../SaveData20.sav",
        ] {
            let other = session.save_dir.join(name);
            fs::write(&other, b"broken").unwrap();
            fs::write(
                wolf_game::savegame::previous_save_path(&other),
                recovery_slot_bytes(33),
            )
            .unwrap();
            session.game.request_load(&other).unwrap();
            session.step_logic_only(false);
            assert!(session.overlay.modal.is_none(), "{name}");
            assert_eq!(fs::read(other).unwrap(), b"broken");
        }
        let mut readable = recovery_slot_bytes(88);
        readable[2] ^= 1;
        fs::write(&path, &readable).unwrap();
        session.game.request_load(&path).unwrap();
        session.step_logic_only(false);
        assert!(session.overlay.modal.is_none());
        assert_eq!(session.game.vm.vars.get(1), 88);
        assert_eq!(fs::read(path).unwrap(), readable);
        drop(session);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn slot_recovery_rechecks_both_files_under_lock_and_preserves_changed_bytes() {
        let (root, mut session, path, previous) = recovery_session("recover_changes");
        for change_backup in [true, false] {
            session.game.request_load(&path).unwrap();
            session.step_logic_only(false);
            assert!(matches!(
                session.overlay.modal.as_ref().map(|m| &m.kind),
                Some(ModalKind::RecoverSaveSlot { slot: 20 })
            ));
            fs::write(
                if change_backup { &previous } else { &path },
                recovery_slot_bytes(42),
            )
            .unwrap();
            let before = (fs::read(&path).unwrap(), fs::read(&previous).unwrap());
            session.overlay.toast = None;
            session.handle_modal_decision(ModalDecision::Confirm);
            assert!(session
                .overlay
                .toast
                .as_ref()
                .unwrap()
                .message
                .contains("失败"));
            session.step_logic_only(false);
            assert!(session.game.on_title_screen());
            assert_eq!(
                before,
                (fs::read(&path).unwrap(), fs::read(&previous).unwrap())
            );
            assert!(!fs::read_dir(&session.save_dir).unwrap().any(|f| f
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")));
        }
        drop(session);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn slot_recovery_failed_atomic_replace_leaves_both_files_untouched() {
        use std::os::windows::fs::OpenOptionsExt;

        let (root, mut session, path, previous) = recovery_session("recover_rename");
        let backup = fs::read(&previous).unwrap();
        session.game.request_load(&path).unwrap();
        session.step_logic_only(false);
        // FILE_SHARE_READ permits revalidation while denying rename.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        session.handle_modal_decision(ModalDecision::Confirm);
        drop(held);
        assert!(session
            .overlay
            .toast
            .as_ref()
            .unwrap()
            .message
            .contains("无法替换"));
        assert_eq!(fs::read(&path).unwrap(), b"damaged");
        assert_eq!(fs::read(&previous).unwrap(), backup);
        assert!(session.retrying_slot.is_none());
        assert!(!fs::read_dir(&session.save_dir).unwrap().any(|f| f
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
        drop(session);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn slot_recovery_failed_retry_keeps_background_and_never_loops() {
        let (root, mut session, path, previous) = recovery_session("recover_retry");
        let bg = session.save_dir.join(BG_RESUME_FILENAME);
        fs::write(&bg, b"resume").unwrap();
        session.overlay.modal = Some(ModalState::new(ModalKind::TitleLoadSlot { slot: 20 }));
        session.handle_modal_decision(ModalDecision::Confirm);
        session.step_logic_only(false);
        session.handle_modal_decision(ModalDecision::Confirm);
        assert_eq!(fs::read(&path).unwrap(), fs::read(&previous).unwrap());
        fs::write(&path, b"new damage").unwrap();
        session.step_logic_only(false);
        assert!(session.overlay.modal.is_none());
        assert!(session
            .overlay
            .toast
            .as_ref()
            .unwrap()
            .message
            .contains("重新读取存档失败"));
        assert!(session.game.on_title_screen());
        assert!(bg.is_file());
        assert_eq!(fs::read(&previous).unwrap(), recovery_slot_bytes(12345));
        drop(session);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn title_load_slot_modal_handles_load_delete_confirm_and_cancel() {
        let root = create_synthetic_bootable_data_root("title_load_slot_modal");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        let save_dir = root.join("Save");
        let system_sav = save_dir.join("System.sav");
        let slot1 = save_dir.join("SaveData01.sav");
        let slot2 = save_dir.join("SaveData02.sav");
        fs::create_dir_all(&save_dir).expect("create save dir");
        fs::write(&system_sav, b"system-bytes").expect("write System.sav");
        fs::write(&slot1, b"slot1-bytes").expect("write slot1");
        fs::write(&slot2, b"slot2-bytes").expect("write slot2");
        let system_before = fs::read(&system_sav).expect("read System.sav");

        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(save_dir.clone()),
            config_dir: Some(cfg_dir),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open synthetic session");
        assert!(session.game.on_title_screen());

        // 1. Occupied slot in title load mode opens TitleLoadSlot (default focus = Cancel).
        assert!(session.intercept_save_slot_hit(SaveSlotHit {
            slot: 1,
            occupied: true,
            path: slot1.clone(),
            center: [366, 140],
            loading: true,
        }));
        assert_eq!(
            session.overlay.modal.as_ref().map(|m| &m.kind),
            Some(&ModalKind::TitleLoadSlot { slot: 1 })
        );
        assert_eq!(session.overlay.modal.as_ref().map(|m| m.selected), Some(2));
        assert!(session.release_guard_active());

        // Empty slot never opens a modal.
        session.overlay.modal = None;
        assert!(!session.intercept_save_slot_hit(SaveSlotHit {
            slot: 3,
            occupied: false,
            path: save_dir.join("SaveData03.sav"),
            center: [366, 372],
            loading: true,
        }));
        assert!(session.overlay.modal.is_none());

        // 2. Confirm ("读取存档") queues load for slot 1.
        session.overlay.modal = Some(ModalState::new(ModalKind::TitleLoadSlot { slot: 1 }));
        assert!(!session.handle_modal_decision(ModalDecision::Confirm));
        assert!(session.overlay.modal.is_none());
        assert!(session.flight.serialized().contains("load save_slot=01"));
        assert!(slot1.is_file());

        // 3. Secondary ("删除存档") opens ConfirmDeleteSave with default focus 1 ("否").
        session.overlay.modal = Some(ModalState::new(ModalKind::TitleLoadSlot { slot: 2 }));
        assert!(!session.handle_modal_decision(ModalDecision::Secondary));
        assert_eq!(
            session.overlay.modal.as_ref().map(|m| &m.kind),
            Some(&ModalKind::ConfirmDeleteSave { slot: 2 })
        );
        assert_eq!(session.overlay.modal.as_ref().map(|m| m.selected), Some(1));

        // Cancelling deletion keeps SaveData02.sav intact.
        assert!(!session.handle_modal_decision(ModalDecision::Cancel));
        assert!(session.overlay.modal.is_none());
        assert!(slot2.is_file());

        // 4. Confirming deletion removes ONLY SaveData02.sav and leaves System.sav untouched.
        session.overlay.modal = Some(ModalState::new(ModalKind::ConfirmDeleteSave { slot: 2 }));
        assert!(!session.handle_modal_decision(ModalDecision::Confirm));
        assert!(session.overlay.modal.is_none());
        assert!(!slot2.exists());
        assert!(slot1.is_file());
        assert_eq!(
            fs::read(&system_sav).expect("read System.sav after"),
            system_before
        );
        assert_eq!(
            session.overlay.toast.as_ref().map(|t| t.message.as_str()),
            Some("已删除存档槽 02")
        );
        assert!(session.flight.serialized().contains("save delete slot=02"));

        // 5. Slot 0 is strictly refused so System.sav can never be targeted.
        session.overlay.modal = Some(ModalState::new(ModalKind::ConfirmDeleteSave { slot: 0 }));
        assert!(!session.handle_modal_decision(ModalDecision::Confirm));
        assert_eq!(
            fs::read(&system_sav).expect("read System.sav slot 0"),
            system_before
        );
        assert_eq!(
            session.overlay.toast.as_ref().map(|t| t.message.as_str()),
            Some("删除存档失败")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn save_return_button_visible_only_on_ingame_save_grid_and_never_on_bedroom_or_title() {
        let root = create_synthetic_bootable_data_root("save_return_visibility");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");

        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open synthetic session");

        // 1. Title screen (even with CE131 open) must never show the in-game save-return button.
        assert!(session.game.on_title_screen());
        assert!(!session.save_return_button_visible());
        assert!(!session.set_save_return_hovered(true));
        let mut ce131_prog = wolf_vm::program::Program::from_slots(131, "save_grid", Vec::new());
        ce131_prog.self_base = wolf_vm::program::COMMON_SELF_BASE;
        let ce131 = Arc::new(ce131_prog);
        let title_ce131_id = session
            .game
            .vm
            .start_program(Arc::clone(&ce131))
            .expect("spawn CE131 on title");
        assert!(session.game.save_grid_open());
        assert!(!session.save_return_button_visible());
        session.game.vm.stop_instance(title_ce131_id);

        // 2. Switch into a playable gameplay map (bedroom): !on_title && !save_grid_open -> false.
        let map = session
            .game
            .current_map
            .clone()
            .expect("booted session has map");
        let _ = session.game.start_pages(&map, None);
        assert!(!session.game.on_title_screen());
        assert!(!session.game.save_grid_open());
        assert!(
            !session.save_return_button_visible(),
            "bedroom gameplay screen must not show floating return-to-title button"
        );
        assert!(!session.set_save_return_hovered(true));

        // 3. Open CE131 save grid in-game -> visible and hoverable.
        let _ = session
            .game
            .vm
            .start_program(ce131)
            .expect("spawn CE131 in-game");
        assert!(session.game.save_grid_open());
        assert!(session.save_return_button_visible());
        assert!(session.set_save_return_hovered(true));
        let chrome = session.chrome_context();
        assert!(chrome.save_return_hovered);
        assert!(!chrome.save_return_textured);

        // 4. Hidden under clean_view.
        session.overlay.clean_view = true;
        assert!(!session.save_return_button_visible());
        session.overlay.clean_view = false;
        assert!(session.save_return_button_visible());

        // 5. Hidden under blocking overlays (QuickSettings, Backlog, Modal).
        session.overlay.quick_settings.open();
        assert!(!session.save_return_button_visible());
        session.overlay.quick_settings.close();

        session.overlay.backlog.open_with(&["line".to_owned()]);
        assert!(!session.save_return_button_visible());
        session.overlay.backlog.close();

        session.open_return_to_title_modal();
        assert!(matches!(
            session.overlay.modal.as_ref().map(|m| &m.kind),
            Some(ModalKind::ConfirmReturnToTitle)
        ));
        assert!(!session.save_return_button_visible());
        assert!(!session.chrome_context().save_return_hovered);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn quick_dock_gated_on_title_save_grid_and_system_submenus_visible_in_gameplay() {
        let root = create_synthetic_bootable_data_root("quick_dock_gating");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir),
            entry: EntryMode::Boot,
            no_audio: true,
            touch_mode: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open touch session");

        // Title screen: hidden.
        assert!(session.game.on_title_screen());
        assert!(!session.quick_dock.visible);
        session.sync_quick_dock_state();
        assert!(!session.quick_dock.visible);

        // Gameplay: visible; ordinary message and choice prompts keep it usable.
        let map = session
            .game
            .current_map
            .clone()
            .expect("booted touch session has a map");
        let _ = session.game.start_pages(&map, None);
        assert!(!session.game.on_title_screen());
        session.sync_quick_dock_state();
        assert!(session.quick_dock.visible);

        session.game.choices = Some(wolf_game::Choices {
            options: vec!["はい".to_owned(), "いいえ".to_owned()],
            sources: vec![0, 1],
            frames: 0,
        });
        session.sync_quick_dock_state();
        assert!(
            session.quick_dock.visible,
            "ordinary dialogue choices must keep the quick dock usable"
        );
        session.game.choices = None;
        session.game.messages.push(wolf_game::Message {
            text: "你好".to_owned(),
            face: None,
            frames: 0,
        });
        session.sync_quick_dock_state();
        assert!(
            session.quick_dock.visible,
            "ordinary dialogue messages must keep the quick dock usable"
        );
        session.game.messages.clear();

        // System submenus hide and collapse the dock until they close.
        for (ce_id, name) in [
            (131u32, "CE131"),
            (132, "CE132"),
            (301, "CE301"),
            (303, "CE303"),
        ] {
            let mut prog = wolf_vm::program::Program::from_slots(ce_id, name, Vec::new());
            prog.self_base = wolf_vm::program::COMMON_SELF_BASE;
            let program = Arc::new(prog);
            let inst = session
                .game
                .vm
                .start_program(program)
                .expect("spawn system submenu CE");
            assert!(
                session.game.blocking_system_menu_active(),
                "{name} must block"
            );
            session.sync_quick_dock_state();
            assert!(
                !session.quick_dock.visible,
                "{name} must hide the quick dock"
            );
            session.quick_dock.expanded = true;
            session.sync_quick_dock_state();
            assert!(
                !session.quick_dock.expanded,
                "{name} must collapse the quick dock"
            );
            session.game.vm.stop_instance(inst);
            session.sync_quick_dock_state();
            assert!(
                session.quick_dock.visible,
                "quick dock must return after {name} closes"
            );
        }

        // Back on the title screen with the save grid open, the dock stays hidden.
        session.game.reset_to_title();
        session.sync_quick_dock_state();
        assert!(session.game.on_title_screen());
        assert!(!session.quick_dock.visible);
        let mut prog = wolf_vm::program::Program::from_slots(131, "save_grid", Vec::new());
        prog.self_base = wolf_vm::program::COMMON_SELF_BASE;
        let program = Arc::new(prog);
        let inst = session
            .game
            .vm
            .start_program(program)
            .expect("spawn CE131 on title");
        assert!(session.game.save_grid_open());
        session.sync_quick_dock_state();
        assert!(!session.quick_dock.visible);

        // A hidden dock never intercepts touch-down inside its old rectangle.
        let t0 = Instant::now();
        let (cx, cy) = (
            QuickDockState::COLLAPSED_RECT.x + 20.0,
            QuickDockState::COLLAPSED_RECT.y + 18.0,
        );
        assert_eq!(
            session.quick_dock.on_touch_down(1, cx, cy, t0),
            quick_dock::DockTouchOutcome::Ignored
        );

        session.game.vm.stop_instance(inst);
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod frame_rate_session_tests {
    use super::tests::create_synthetic_bootable_data_root;
    use super::*;
    use crate::ui_state::QuickSettingsRow;

    fn open_test_touch_session(
        tag: &str,
        extra_opts: impl FnOnce(&mut LaunchOptions),
    ) -> (PathBuf, ShellSession) {
        let root = create_synthetic_bootable_data_root(tag);
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        let mut opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        extra_opts(&mut opts);
        let session = ShellSession::open(&opts, true).expect("open session");
        (root, session)
    }

    #[test]
    fn session_quick_settings_fps_cap_row_applies_persists_and_f5_stays_synced() {
        // Note: default cfg_dir is Some in opts above, which would trigger explicit_config_dir
        // legacy fps_tier lock only if file explicitly sets fps_tier (synthetic root has no file).
        let (root, mut session) = open_test_touch_session("fps_cap_qs", |opts| {
            opts.touch_mode = true;
        });
        session.set_available_fps_tiers(vec![60, 90, 120]);
        assert_eq!(session.target_fps_tiers, vec![60, 90, 120]);
        // `opts.config_dir` was Some with an existing empty cfg? Synthetic root did not write
        // frontend.cfg, so `fps_tier_explicit_in_file` is false -> PC auto default = 120.
        assert_eq!(session.effective_target_fps, 120);
        assert_eq!(session.fps_power_saving_stride, 1);

        assert!(session.toggle_quick_settings());
        assert_eq!(
            session.overlay.quick_settings.row_kind(5),
            Some(QuickSettingsRow::FpsCap)
        );
        assert_eq!(session.overlay.quick_settings.fps_cap, 120);
        session.overlay.quick_settings.cursor = 5;
        let first = session
            .overlay
            .quick_settings
            .step_current(1)
            .expect("cycle 120 -> 60");
        assert_eq!(first, QuickSettingsChange::FpsCap(60));
        session.apply_quick_settings_change(first, None);
        assert_eq!(session.effective_target_fps, 60);
        let second = session
            .overlay
            .quick_settings
            .step_current(1)
            .expect("cycle 60 -> 90");
        assert_eq!(second, QuickSettingsChange::FpsCap(90));
        session.apply_quick_settings_change(second, None);
        assert_eq!(session.effective_target_fps, 90);
        assert_eq!(session.config.target_fps, RefreshCap::Hz90);
        assert_eq!(
            session.overlay.toast.as_ref().map(|t| t.message.as_str()),
            Some("帧率上限：90 FPS")
        );
        assert!(session.overlay.quick_settings.open);

        let saved =
            FrontendConfig::load(&root.join("cfg").join(CONFIG_FILENAME)).expect("load saved");
        assert_eq!(saved.target_fps, RefreshCap::Hz90);

        // Close panel and press F5 (cycle_fps_tier): cycles available tiers 90 -> 120 and keeps panel synced.
        assert!(!session.toggle_quick_settings());
        session.cycle_fps_tier();
        assert_eq!(session.effective_target_fps, 120);
        assert_eq!(session.config.target_fps, RefreshCap::Hz120);
        assert_eq!(session.overlay.quick_settings.fps_cap, 120);

        // Moving window to 60 Hz-only monitor clamps effective FPS without erasing preference.
        session.set_available_fps_tiers(vec![60]);
        assert_eq!(session.effective_target_fps, 60);
        assert_eq!(
            session.config.target_fps,
            RefreshCap::Hz120,
            "preference survives 60 Hz monitor"
        );
        assert!(session.toggle_quick_settings());
        assert_eq!(
            session.overlay.quick_settings.fps_cap_display_label(),
            "60 FPS（屏幕上限）"
        );
        session.overlay.quick_settings.cursor = 5;
        assert_eq!(session.overlay.quick_settings.step_current(1), None);
        session.drain_quick_settings_pending_toast();
        assert_eq!(
            session.overlay.toast.as_ref().map(|t| t.message.as_str()),
            Some("当前屏幕仅支持 60 Hz")
        );
        assert!(!session.toggle_quick_settings());

        // Plug back into high-refresh monitor restores 120 automatically.
        session.set_available_fps_tiers(vec![60, 90, 120]);
        assert_eq!(session.effective_target_fps, 120);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cli_fps_tier_60_and_high_lock_60_overriding_pc_default() {
        for cli in [Some(FpsTier::High), None] {
            let (root, mut session) = open_test_touch_session("fps_cli_lock", |opts| {
                opts.fps_tier = cli;
            });
            session.set_available_fps_tiers(vec![60, 90, 120]);
            if cli.is_some() {
                assert_eq!(session.effective_target_fps, 60);
                assert_eq!(session.fps_power_saving_stride, 1);
            }
            let _ = fs::remove_dir_all(&root);
        }

        // ImoutoBench style: `--config-dir` with legacy `fps_tier=high` locks 60 Hz.
        let bench_root = create_synthetic_bootable_data_root("imouto_bench_cfg");
        let bench_cfg = bench_root.join("cfg");
        fs::create_dir_all(&bench_cfg).expect("create bench cfg");
        fs::write(
            bench_cfg.join(CONFIG_FILENAME),
            FrontendConfig {
                fps_tier: FpsTier::High,
                idle_throttle: None,
                ..FrontendConfig::default()
            }
            .serialize()
            .replace("target_fps=auto\n", ""),
        )
        .expect("write bench frontend.cfg");
        let bench_opts = LaunchOptions {
            data_root: Some(bench_root.clone()),
            save_dir: Some(bench_root.join("Save")),
            config_dir: Some(bench_cfg.clone()),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut bench_session = ShellSession::open(&bench_opts, true).expect("open bench session");
        bench_session.set_available_fps_tiers(vec![60, 90, 120]);
        assert_eq!(
            bench_session.effective_target_fps, 60,
            "legacy fps_tier=high in --config-dir must lock 60 Hz for ImoutoBench"
        );
        let _ = fs::remove_dir_all(&bench_root);
    }

    #[test]
    fn render_only_presents_without_advancing_60hz_game_logic() {
        let Ok(mut renderer) = Renderer::new_offscreen() else {
            eprintln!("skipping render_only test: offscreen renderer unavailable");
            return;
        };
        let root = create_synthetic_bootable_data_root("render_only_no_tick");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(cfg_dir),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open session");
        session.install_renderer_font(&mut renderer);
        let viewport = ViewportTransform::identity();

        session.step_logic_only(false);
        session.step_logic_only(false);
        let idx = session.frame_index;
        let playtime = session.game.playtime_frames();
        assert_eq!(session.presented_frames, 0);

        // Ten intermediate high-refresh presents between 60 Hz ticks never step logic.
        for _ in 0..10 {
            let summary = session.render_only(&mut renderer, viewport, None);
            assert_eq!(summary.frame_index, idx);
        }
        assert_eq!(session.frame_index, idx);
        assert_eq!(session.presented_frames, 10);
        assert_eq!(session.game.playtime_frames(), playtime);
        let timings = session.build_bench_report();
        assert_eq!(timings.presentation_step.samples, 10);
        assert_eq!(timings.frames_run, idx);
        assert!(timings.presentation_step.p95_us.is_some());

        session.step_logic_only(false);
        assert_eq!(session.frame_index, idx + 1);
        assert_eq!(session.presented_frames, 10);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn platform_config_dir_returns_none_on_ios() {
        assert_eq!(platform_config_dir_for(true), None);
    }

    #[test]
    fn deferred_bg_resume_kept_when_request_load_fails_or_frame_reports_failure() {
        let root = create_synthetic_bootable_data_root("bg_resume_deferred");
        let cfg_dir = root.join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        let save_dir = root.join("Save");
        fs::create_dir_all(&save_dir).expect("create save dir");
        let bg_path = save_dir.join(BG_RESUME_FILENAME);
        fs::write(&bg_path, b"bg_placeholder").expect("write _bg_resume.sav");

        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(save_dir),
            config_dir: Some(cfg_dir),
            entry: EntryMode::Boot,
            no_audio: true,
            ..LaunchOptions::default()
        };
        let mut session = ShellSession::open(&opts, true).expect("open session");

        // TitleLoadSlot pointing to a missing slot must NOT delete `_bg_resume.sav`.
        session.overlay.modal = Some(ModalState::new(ModalKind::TitleLoadSlot { slot: 9 }));
        assert!(!session.handle_modal_decision(ModalDecision::Confirm));
        assert!(!session.overlay.bg_resume.pending_delete);
        assert!(
            bg_path.is_file(),
            "_bg_resume.sav must stay when load fails"
        );

        // OverwriteSave confirm path defers `_bg_resume.sav` deletion until manual_saved commits.
        session.overwrite_guard.pending_overwrite_center = Some([100, 100]);
        session.overlay.modal = Some(ModalState::new(ModalKind::OverwriteSave {
            slot: 1,
            label: "存档槽 01".to_owned(),
        }));
        assert!(!session.handle_modal_decision(ModalDecision::Confirm));
        assert!(
            bg_path.is_file(),
            "_bg_resume.sav must stay until manual save commits"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
