//! Thread-safe lifecycle controller and dedicated GLES render thread for OHOS.
//!
//! Synchronization invariant:
//! - ArkTS / `OH_NativeXComponent` callbacks NEVER execute GLES calls directly; they
//!   send commands over an `mpsc` channel to the dedicated `"wolf-ohos-render"` thread.
//! - `OnSurfaceDestroyed` synchronously waits on a `Condvar` until the render thread
//!   pauses audio, persists config best-effort, calls `renderer.wait_idle()`,
//!   `renderer.detach_surface()`, and drops its `Arc<OhosWindowHandle>` reference.
//!   The render thread NEVER blocks waiting on the ArkTS thread.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use wolf_render::{fit_scale, integer_scale, Renderer, ScaleMode};

use crate::cli::{EntryMode, LaunchOptions, ScalePreset};
use crate::config::CONFIG_FILENAME;
use crate::frame_pacing::{available_fps_tiers, RefreshPlatform};
use crate::mobile_host::{
    self, MobilePickerAction, MobilePickerKind, MobilePickerOutcome, MobileStartupError,
    SafeAreaInsets,
};
use crate::mobile_touch::{self, MobileTouchController, MobileTouchPhase, ShellInput};
use crate::session::ShellSession;
use crate::ui_render::ViewportTransform;

use super::audio::OhosAudioBackend;
use super::log;
use super::native_window::OhosWindowHandle;
use super::staging::{self, NativeResMgr};
use super::vsync::OhosVsync;

const TARGET_FRAME_INTERVAL: Duration = Duration::from_millis(16);
const LOGIC_STEP_NS: u64 = 16_666_667;
const VSYNC_SNAP_NS: u64 = 500_000;
const MAX_VSYNC_DELTA_NS: u64 = 250_000_000;
const VSYNC_WATCHDOG_TIMEOUT: Duration = Duration::from_millis(100);
const DESTROY_ACK_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SAFE_AREA_PX: f32 = 8192.0;
const MAX_SAFE_AREA_DPI: f32 = 2048.0;
/// Maximum queued commands drained after the first blocking/timeout wait per frame.
const MAX_COMMANDS_PER_FRAME: usize = 64;
const ATTACH_BACKOFF_INITIAL: Duration = Duration::from_millis(50);
const ATTACH_BACKOFF_MAX: Duration = Duration::from_millis(500);
const BACK_DEDUP_WINDOW: Duration = Duration::from_millis(80);
// `AbilityConstant.MemoryLevel` values from OpenHarmony SDK `@ohos.app.ability.AbilityConstant.d.ts`:
// LOW (1) and CRITICAL (2) since API 9; BACKGROUND_LOW (5) and BACKGROUND_CRITICAL (6) since API 24.
const MEMORY_LEVEL_LOW: i32 = 1;
const MEMORY_LEVEL_CRITICAL: i32 = 2;
const MEMORY_LEVEL_BACKGROUND_LOW: i32 = 5;
const MEMORY_LEVEL_BACKGROUND_CRITICAL: i32 = 6;

fn should_trim_for_memory_level(level: i32) -> bool {
    matches!(
        level,
        MEMORY_LEVEL_LOW
            | MEMORY_LEVEL_CRITICAL
            | MEMORY_LEVEL_BACKGROUND_LOW
            | MEMORY_LEVEL_BACKGROUND_CRITICAL
    )
}

fn should_handle_back_press(last: &mut Option<Instant>, now: Instant) -> bool {
    if let Some(prev) = *last {
        if now.saturating_duration_since(prev) < BACK_DEDUP_WINDOW {
            return false;
        }
    }
    *last = Some(now);
    true
}

fn allows_system_back_state(
    on_root_title_menu: bool,
    any_blocking_overlay: bool,
    clean_view: bool,
    quick_dock_expanded: bool,
    any_side_panel_open: bool,
) -> bool {
    on_root_title_menu
        && !any_blocking_overlay
        && !clean_view
        && !quick_dock_expanded
        && !any_side_panel_open
}

fn session_allows_system_back(session: &ShellSession) -> bool {
    allows_system_back_state(
        session.game.is_on_root_title_menu(),
        session.overlay.any_blocking_overlay(),
        session.overlay.clean_view,
        session.quick_dock.expanded,
        session.game.any_side_panel_open(),
    )
}

fn dispatch_back_press(
    ready: bool,
    allow_system_back: &AtomicBool,
    enqueue_back: impl FnOnce() -> bool,
) -> bool {
    if !ready || allow_system_back.load(Ordering::Acquire) {
        return false;
    }
    enqueue_back()
}

/// Applies `target_fps` via `apply` at most once per distinct requested value
/// (recording the attempt even when the device rejects it) so unsupported tiers
/// do not retry and spam warnings on every frame.
fn sync_expected_vsync_fps(
    attempted_fps: &mut Option<u32>,
    target_fps: u32,
    apply: impl FnOnce(u32) -> bool,
) -> Option<bool> {
    if *attempted_fps == Some(target_fps) {
        return None;
    }
    *attempted_fps = Some(target_fps);
    Some(apply(target_fps))
}

/// Removes `path` only when it is a direct, non-symlink regular file child of
/// `<cache_dir>/import_tmp` and `<cache_dir>/import_tmp` itself is a non-symlink directory.
pub(crate) fn cleanup_import_tmp_file_in(cache_dir: &Path, path: &Path) -> bool {
    if !crate::platform::harmony::is_clean_sandbox_path(cache_dir)
        || !crate::platform::harmony::is_clean_sandbox_path(path)
    {
        return false;
    }
    let import_dir = cache_dir.join("import_tmp");
    if path.parent() != Some(import_dir.as_path()) {
        return false;
    }
    let Some(file_name) = path.file_name() else {
        return false;
    };
    let Ok(dir_meta) = fs::symlink_metadata(&import_dir) else {
        return false;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return false;
    }
    let target = import_dir.join(file_name);
    let Ok(meta) = fs::symlink_metadata(&target) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    fs::remove_file(&target).is_ok()
}

fn cleanup_registered_import_tmp(path: &str) {
    if path.is_empty() {
        return;
    }
    let Some(sandbox) = crate::platform::harmony::registered_sandbox() else {
        return;
    };
    let _ = cleanup_import_tmp_file_in(&sandbox.cache_dir, Path::new(path));
}

fn attach_backoff_duration(consecutive_failures: u32) -> Option<Duration> {
    if consecutive_failures == 0 {
        return None;
    }
    let shift = consecutive_failures.saturating_sub(1).min(4);
    let ms = ATTACH_BACKOFF_INITIAL
        .as_millis()
        .saturating_mul(1u128 << shift)
        .min(ATTACH_BACKOFF_MAX.as_millis());
    Some(Duration::from_millis(ms as u64))
}

fn sanitize_safe_area_px(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, MAX_SAFE_AREA_PX)
    } else {
        0.0
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct FrameStepClock {
    acc_ns: u64,
    last_vsync_ts: Option<i64>,
    last_wall: Option<Instant>,
    initialized: bool,
}

impl FrameStepClock {
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Advances the fixed 60 Hz logic accumulator using hardware VSync timestamp
    /// deltas when valid (falling back to monotonic `Instant` deltas) and returns
    /// the number of logic ticks due for this display frame (`0..=MAX_LOGIC_CATCHUP_TICKS`).
    ///
    /// Returning `0` signals the caller to invoke `render_only` rather than dropping
    /// the frame, preserving smooth 90/120 Hz presentation while keeping game logic at 60 Hz.
    fn advance_and_due_ticks(&mut self, now: Instant, vsync_ts_ns: Option<i64>) -> u32 {
        let valid_ts = vsync_ts_ns.filter(|&ts| ts > 0);
        if !self.initialized {
            self.initialized = true;
            self.last_vsync_ts = valid_ts;
            self.last_wall = Some(now);
            self.acc_ns = 0;
            return 1;
        }

        let wall_delta = self.last_wall.map_or(0, |prev| {
            now.saturating_duration_since(prev)
                .as_nanos()
                .min(u128::from(MAX_VSYNC_DELTA_NS)) as u64
        });
        let delta_ns = if let (Some(prev_ts), Some(ts)) = (self.last_vsync_ts, valid_ts) {
            let d = ts.saturating_sub(prev_ts);
            if d > 0 && (d as u64) <= MAX_VSYNC_DELTA_NS {
                d as u64
            } else {
                wall_delta
            }
        } else {
            wall_delta
        };

        if valid_ts.is_some() {
            self.last_vsync_ts = valid_ts;
        }
        self.last_wall = Some(now);
        self.acc_ns = self.acc_ns.saturating_add(delta_ns);

        let max_ticks = crate::frame_pacing::MAX_LOGIC_CATCHUP_TICKS;
        let max_acc = LOGIC_STEP_NS * u64::from(max_ticks);
        if self.acc_ns > max_acc {
            self.acc_ns = 0;
            return max_ticks;
        }

        let mut ticks = 0u32;
        while self.acc_ns >= LOGIC_STEP_NS && ticks < max_ticks {
            self.acc_ns -= LOGIC_STEP_NS;
            ticks += 1;
        }
        // Snap sub-0.5 ms phase jitter so exact 60.000 Hz panels never alternate 0/2 ticks.
        if ticks < max_ticks
            && self.acc_ns > 0
            && self.acc_ns.saturating_add(VSYNC_SNAP_NS) >= LOGIC_STEP_NS
        {
            self.acc_ns = 0;
            ticks += 1;
        }
        ticks
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SafeAreaPixels {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub dpi: f32,
}

impl SafeAreaPixels {
    pub(crate) fn sanitized(self) -> Self {
        Self {
            left: sanitize_safe_area_px(self.left),
            top: sanitize_safe_area_px(self.top),
            right: sanitize_safe_area_px(self.right),
            bottom: sanitize_safe_area_px(self.bottom),
            dpi: if self.dpi.is_finite() {
                self.dpi.clamp(0.0, MAX_SAFE_AREA_DPI)
            } else {
                0.0
            },
        }
    }

    pub(crate) fn to_insets(self) -> SafeAreaInsets {
        let s = self.sanitized();
        SafeAreaInsets {
            left: s.left.round() as i32,
            top: s.top.round() as i32,
            right: s.right.round() as i32,
            bottom: s.bottom.round() as i32,
        }
    }
}

enum HostCommand {
    SurfaceCreated {
        window: Arc<OhosWindowHandle>,
        width: u32,
        height: u32,
    },
    SurfaceChanged {
        width: u32,
        height: u32,
    },
    SurfaceDestroyed {
        ack: Arc<(Mutex<bool>, Condvar)>,
    },
    GameReady {
        data_dir: PathBuf,
        save_dir: PathBuf,
        config_dir: PathBuf,
    },
    TouchEvent {
        phase: MobileTouchPhase,
        id: u64,
        x: f32,
        y: f32,
    },
    SafeArea(SafeAreaPixels),
    Foreground(bool),
    BackPressed,
    SetTargetFps(u32),
    Vsync {
        timestamp_ns: i64,
        generation: u64,
    },
    Wake,
}

#[derive(Clone, Debug)]
pub struct StatusSnapshot {
    pub stage: String,
    pub staged_files: usize,
    pub total_files: usize,
    pub width: u32,
    pub height: u32,
    pub frame: u64,
    pub fps: f32,
    pub adapter: String,
    pub backend: String,
    pub foreground: bool,
    pub surface_active: bool,
    pub vsync_active: bool,
    pub touch_count: u64,
    pub safe_left: f32,
    pub safe_top: f32,
    pub safe_right: f32,
    pub safe_bottom: f32,
    pub dpi: f32,
    pub audio_active: bool,
    pub audio_sample_rate: u32,
    pub audio_channels: u16,
    pub error: String,
}

impl Default for StatusSnapshot {
    fn default() -> Self {
        Self {
            stage: "init".to_owned(),
            staged_files: 0,
            total_files: 0,
            width: 0,
            height: 0,
            frame: 0,
            fps: 0.0,
            adapter: String::new(),
            backend: String::new(),
            foreground: true,
            surface_active: false,
            vsync_active: false,
            touch_count: 0,
            safe_left: 0.0,
            safe_top: 0.0,
            safe_right: 0.0,
            safe_bottom: 0.0,
            dpi: 0.0,
            audio_active: false,
            audio_sample_rate: 0,
            audio_channels: 0,
            error: String::new(),
        }
    }
}

pub(crate) fn json_escape(s: &str) -> String {
    crate::json_util::json_escape(s)
}

impl StatusSnapshot {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"stage\":\"{}\",\"stagedFiles\":{},\"totalFiles\":{},\"width\":{},\"height\":{},\"frame\":{},\"fps\":{:.1},\"adapter\":\"{}\",\"backend\":\"{}\",\"foreground\":{},\"surfaceActive\":{},\"vsyncActive\":{},\"touchCount\":{},\"safeLeft\":{:.1},\"safeTop\":{:.1},\"safeRight\":{:.1},\"safeBottom\":{:.1},\"dpi\":{:.2},\"audioActive\":{},\"audioRate\":{},\"audioCh\":{},\"error\":\"{}\"}}",
            json_escape(&self.stage),
            self.staged_files,
            self.total_files,
            self.width,
            self.height,
            self.frame,
            self.fps,
            json_escape(&self.adapter),
            json_escape(&self.backend),
            self.foreground,
            self.surface_active,
            self.vsync_active,
            self.touch_count,
            self.safe_left,
            self.safe_top,
            self.safe_right,
            self.safe_bottom,
            self.dpi,
            self.audio_active,
            self.audio_sample_rate,
            self.audio_channels,
            json_escape(&self.error),
        )
    }
}

pub struct OhosHostRuntime {
    tx: Sender<HostCommand>,
    status: Arc<Mutex<StatusSnapshot>>,
    picker_queue: Arc<Mutex<VecDeque<String>>>,
    surface_abort: Arc<AtomicBool>,
    allow_system_back: Arc<AtomicBool>,
    staging_started: AtomicBool,
}

static HOST_RUNTIME: OnceLock<OhosHostRuntime> = OnceLock::new();

pub fn runtime() -> &'static OhosHostRuntime {
    HOST_RUNTIME.get_or_init(OhosHostRuntime::spawn)
}

impl OhosHostRuntime {
    fn spawn() -> Self {
        crate::lifecycle::install_panic_hook();
        let (tx, rx) = mpsc::channel();
        let status = Arc::new(Mutex::new(StatusSnapshot::default()));
        let picker_queue = Arc::new(Mutex::new(VecDeque::new()));
        let surface_abort = Arc::new(AtomicBool::new(false));
        let allow_system_back = Arc::new(AtomicBool::new(false));
        let status_thread = Arc::clone(&status);
        let picker_thread = Arc::clone(&picker_queue);
        let surface_abort_thread = Arc::clone(&surface_abort);
        let allow_system_back_thread = Arc::clone(&allow_system_back);
        match thread::Builder::new()
            .name("wolf-ohos-render".to_owned())
            .spawn(move || {
                render_thread_main(
                    rx,
                    status_thread,
                    picker_thread,
                    surface_abort_thread,
                    allow_system_back_thread,
                )
            }) {
            Ok(handle) => drop(handle),
            Err(err) => {
                log::error(&format!("failed to spawn render thread: {err}"));
                let mut snap = status.lock().unwrap_or_else(|p| p.into_inner());
                snap.stage = "error".to_owned();
                snap.surface_active = false;
                snap.vsync_active = false;
                snap.error = format!("渲染线程启动失败，请重启应用重试。({err})");
            }
        }
        Self {
            tx,
            status,
            picker_queue,
            surface_abort,
            allow_system_back,
            staging_started: AtomicBool::new(false),
        }
    }

    pub fn on_surface_created(&self, window: Arc<OhosWindowHandle>, width: u32, height: u32) {
        log::info(&format!("SurfaceCreated {width}x{height}"));
        let _ = self.tx.send(HostCommand::SurfaceCreated {
            window,
            width,
            height,
        });
    }

    pub fn on_surface_changed(&self, width: u32, height: u32) {
        log::info(&format!("SurfaceChanged {width}x{height}"));
        let _ = self.tx.send(HostCommand::SurfaceChanged { width, height });
    }

    pub fn on_surface_destroyed_sync(&self) {
        log::info("SurfaceDestroyed begin (waiting for render thread detach)");
        // Stop render/present submissions before ArkTS tears down the native window.
        self.surface_abort.store(true, Ordering::Release);
        let ack = Arc::new((Mutex::new(false), Condvar::new()));
        if self
            .tx
            .send(HostCommand::SurfaceDestroyed {
                ack: Arc::clone(&ack),
            })
            .is_err()
        {
            log::warn("SurfaceDestroyed: render thread channel closed");
            return;
        }
        let (lock, cvar) = &*ack;
        let guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let (guard, timeout) = cvar
            .wait_timeout_while(guard, DESTROY_ACK_TIMEOUT, |done| !*done)
            .unwrap_or_else(|p| p.into_inner());
        if !*guard && timeout.timed_out() {
            self.surface_abort.store(true, Ordering::Release);
            log::error(
                "SurfaceDestroyed timed out waiting for render thread ack; surface_abort latched",
            );
        } else {
            log::info("SurfaceDestroyed ack received");
        }
    }

    pub fn on_game_ready(&self, data_dir: PathBuf, save_dir: PathBuf, config_dir: PathBuf) {
        let _ = self.tx.send(HostCommand::GameReady {
            data_dir,
            save_dir,
            config_dir,
        });
    }

    pub fn on_touch_event(&self, phase: MobileTouchPhase, id: u64, x: f32, y: f32) {
        let _ = self.tx.send(HostCommand::TouchEvent { phase, id, x, y });
    }

    pub fn set_safe_area(&self, safe_area: SafeAreaPixels) {
        let _ = self.tx.send(HostCommand::SafeArea(safe_area));
    }

    pub fn set_foreground(&self, active: bool) {
        log::info(&format!("AppForeground({active})"));
        let _ = self.tx.send(HostCommand::Foreground(active));
    }

    pub fn on_memory_level(&self, level: i32) {
        if should_trim_for_memory_level(level) {
            log::warn(&format!("MemoryLevel({level}) requesting cache trim"));
            mobile_host::lock_host_bridge().notify_memory_warning();
            let _ = self.tx.send(HostCommand::Wake);
        }
    }

    pub fn on_back_pressed(&self) -> bool {
        let ready = {
            let snap = self.status.lock().unwrap_or_else(|p| p.into_inner());
            snap.stage == "ready"
        };
        dispatch_back_press(ready, &self.allow_system_back, || {
            self.tx.send(HostCommand::BackPressed).is_ok()
        })
    }

    pub fn set_target_fps(&self, fps: u32) {
        let _ = self.tx.send(HostCommand::SetTargetFps(fps));
    }

    pub fn on_vsync(&self, timestamp_ns: i64, generation: u64) {
        let _ = self.tx.send(HostCommand::Vsync {
            timestamp_ns,
            generation,
        });
    }

    pub fn start_staging_and_game(
        &self,
        res_mgr: NativeResMgr,
        files_dir: PathBuf,
        cache_dir: PathBuf,
    ) {
        if self.staging_started.swap(true, Ordering::AcqRel) {
            log::info("startStagingAndGame ignored (already started)");
            return;
        }
        let status = Arc::clone(&self.status);
        if let Err(err) = thread::Builder::new()
            .name("wolf-ohos-staging".to_owned())
            .spawn(move || staging::run_staging_worker(res_mgr, files_dir, cache_dir, status))
        {
            log::error(&format!("failed to spawn staging thread: {err}"));
            let mut snap = self.status.lock().unwrap_or_else(|p| p.into_inner());
            snap.stage = "error".to_owned();
            snap.error = "游戏资源准备失败。请重启应用重试。".to_owned();
            self.staging_started.store(false, Ordering::Release);
        }
    }

    pub fn poll_picker_request(&self) -> String {
        self.picker_queue
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .unwrap_or_default()
    }

    pub fn deliver_picker_result(&self, request_id: u64, path: String, status: i32) {
        if status != mobile_host::IOS_PICKER_STATUS_OK {
            cleanup_registered_import_tmp(&path);
        }
        mobile_host::deliver_ios_picker_callback(request_id, path, status);
        let _ = self.tx.send(HostCommand::Wake);
    }

    pub fn status_json(&self) -> String {
        self.status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .to_json()
    }
}

fn signal_ack(ack: &Arc<(Mutex<bool>, Condvar)>) {
    let (lock, cvar) = &**ack;
    let mut done = lock.lock().unwrap_or_else(|p| p.into_inner());
    *done = true;
    cvar.notify_all();
}

fn map_screen_to_logical(width: u32, height: u32, mode: ScaleMode, x: f32, y: f32) -> [i32; 2] {
    if mode.is_fit() {
        fit_scale(width, height).game_point(f64::from(x), f64::from(y))
    } else {
        integer_scale(width, height).game_point(f64::from(x), f64::from(y))
    }
}

fn queue_picker_action(
    session: &mut ShellSession,
    picker_queue: &Arc<Mutex<VecDeque<String>>>,
    action: MobilePickerAction,
) {
    let kind = match &action {
        MobilePickerAction::Import => MobilePickerKind::Import,
        MobilePickerAction::Export { .. } => MobilePickerKind::Export,
    };
    let armed = {
        let mut bridge = mobile_host::lock_host_bridge();
        bridge.arm_ios_picker(kind)
    };
    let Some((request_id, _evicted_stale)) = armed else {
        log::warn("picker request ignored because another picker is already active");
        if let MobilePickerAction::Export { staged_path, .. } = &action {
            let _ = std::fs::remove_file(staged_path);
        }
        session.update_release_guard(false);
        session
            .overlay
            .show_toast("已有文件选择窗口打开中，请先完成当前操作。", 3.0);
        return;
    };
    let json = match action {
        MobilePickerAction::Import => {
            format!("{{\"kind\":\"import\",\"requestId\":{request_id}}}")
        }
        MobilePickerAction::Export {
            suggested_name,
            staged_path,
        } => {
            let path_str = staged_path.to_string_lossy();
            format!(
                "{{\"kind\":\"export\",\"requestId\":{request_id},\"suggestedName\":\"{}\",\"stagedPath\":\"{}\"}}",
                json_escape(&suggested_name),
                json_escape(&path_str),
            )
        }
    };
    picker_queue
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push_back(json);
}

fn render_thread_main(
    rx: mpsc::Receiver<HostCommand>,
    status: Arc<Mutex<StatusSnapshot>>,
    picker_queue: Arc<Mutex<VecDeque<String>>>,
    surface_abort: Arc<AtomicBool>,
    allow_system_back: Arc<AtomicBool>,
) {
    let mut renderer: Option<Renderer> = None;
    let mut session: Option<ShellSession> = None;
    let mut touch = MobileTouchController::new();
    let mut active_window: Option<Arc<OhosWindowHandle>> = None;
    let mut attach_failures = 0u32;
    let mut attach_retry_after: Option<Instant> = None;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut foreground = true;
    let mut safe_area = SafeAreaPixels::default();
    let mut safe_insets = SafeAreaInsets::default();
    let mut last_viewport_key: Option<(u32, u32, ScaleMode, SafeAreaInsets)> = None;
    let mut touch_count = 0u64;
    let mut frame = 0u64;
    let mut fps_window_start = Instant::now();
    let mut fps_frames = 0u64;
    let mut fps = 0.0_f32;
    let mut had_input = false;
    let mut pending_vsync = false;
    let mut pending_vsync_ts: Option<i64> = None;
    let mut step_clock = FrameStepClock::default();
    let mut last_back_handled_at: Option<Instant> = None;
    let mut active_import_tmp: Option<PathBuf> = None;
    let mut attempted_vsync_fps: Option<u32> = None;
    let mut vsync_tiers_synced = false;

    let mut vsync = OhosVsync::new();
    let mut vsync_fallback = vsync.is_none();

    let arm_vsync = |vsync: &mut Option<OhosVsync>, vsync_fallback: &mut bool| {
        if *vsync_fallback {
            return;
        }
        if let Some(v) = vsync.as_mut() {
            if !v.request_frame() {
                *vsync_fallback = true;
            }
        } else {
            *vsync_fallback = true;
        }
    };

    let sync_status = |status: &Arc<Mutex<StatusSnapshot>>,
                       renderer: &Option<Renderer>,
                       session: &Option<ShellSession>,
                       width: u32,
                       height: u32,
                       frame: u64,
                       fps: f32,
                       foreground: bool,
                       surface_active: bool,
                       vsync_active: bool,
                       safe_area: SafeAreaPixels,
                       touch_count: u64| {
        let mut snap = status.lock().unwrap_or_else(|p| p.into_inner());
        snap.width = width;
        snap.height = height;
        snap.frame = frame;
        snap.fps = fps;
        snap.foreground = foreground;
        snap.surface_active = surface_active;
        snap.vsync_active = vsync_active;
        snap.touch_count = touch_count;
        snap.safe_left = safe_area.left;
        snap.safe_top = safe_area.top;
        snap.safe_right = safe_area.right;
        snap.safe_bottom = safe_area.bottom;
        snap.dpi = safe_area.dpi;
        if let Some(r) = renderer.as_ref() {
            let info = r.adapter_info();
            snap.adapter = info.name.clone();
            snap.backend = format!("{:?}", info.backend);
        }
        if let Some(s) = session.as_ref() {
            snap.audio_active = !s.audio_bridge.is_silent() && !s.audio_bridge.is_paused();
            if let Some(engine) = s.audio_bridge.engine() {
                snap.audio_sample_rate = engine.sample_rate();
                snap.audio_channels = engine.channels();
            }
        }
    };

    loop {
        let can_render = !surface_abort.load(Ordering::Acquire)
            && foreground
            && active_window.is_some()
            && width > 0
            && height > 0
            && session.is_some();
        let first_cmd = if can_render {
            let base_timeout = if vsync_fallback {
                TARGET_FRAME_INTERVAL
            } else {
                arm_vsync(&mut vsync, &mut vsync_fallback);
                VSYNC_WATCHDOG_TIMEOUT
            };
            let timeout = match attach_retry_after {
                Some(deadline)
                    if renderer
                        .as_ref()
                        .is_some_and(|r| r.needs_surface_recreation()) =>
                {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    base_timeout.min(remaining.max(Duration::from_millis(5)))
                }
                _ => base_timeout,
            };
            match rx.recv_timeout(timeout) {
                Ok(cmd) => Some(cmd),
                Err(RecvTimeoutError::Timeout) => {
                    if !vsync_fallback {
                        let should_rearm =
                            vsync.as_mut().is_some_and(OhosVsync::on_watchdog_timeout);
                        if should_rearm {
                            arm_vsync(&mut vsync, &mut vsync_fallback);
                        }
                    }
                    pending_vsync = true;
                    pending_vsync_ts = None;
                    None
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };

        let mut commands = Vec::with_capacity(16);
        if let Some(cmd) = first_cmd {
            commands.push(cmd);
        }
        for _ in 0..MAX_COMMANDS_PER_FRAME {
            match rx.try_recv() {
                Ok(cmd) => commands.push(cmd),
                Err(_) => break,
            }
        }

        for cmd in commands {
            match cmd {
                HostCommand::SurfaceCreated {
                    window,
                    width: w,
                    height: h,
                } => {
                    width = w;
                    height = h;
                    // Channel FIFO guarantees any prior SurfaceDestroyed already detached
                    // the old surface before this new binding clears the abort flag.
                    surface_abort.store(false, Ordering::Release);
                    attach_failures = 0;
                    attach_retry_after = None;
                    let init_res = if surface_abort.load(Ordering::Acquire) {
                        None
                    } else {
                        Some(if let Some(r) = renderer.as_mut() {
                            if r.is_device_lost() {
                                log::warn("device lost on SurfaceCreated; rebuilding Renderer");
                                renderer = None;
                                Renderer::new_with_surface_target(Arc::clone(&window), [w, h])
                                    .map(|new_r| renderer = Some(new_r))
                            } else {
                                r.attach_surface_target(Arc::clone(&window), [w, h])
                            }
                        } else {
                            Renderer::new_with_surface_target(Arc::clone(&window), [w, h])
                                .map(|new_r| renderer = Some(new_r))
                        })
                    };
                    match init_res {
                        Some(Ok(())) if !surface_abort.load(Ordering::Acquire) => {
                            if let Some(r) = renderer.as_mut() {
                                r.set_scale_mode(ScaleMode::FitLinear);
                                if let Some(s) = session.as_ref() {
                                    s.install_renderer_font(r);
                                }
                                let info = r.adapter_info();
                                log::info(&format!(
                                    "Renderer ready: backend={:?} adapter={} surface={}x{}",
                                    info.backend, info.name, w, h
                                ));
                            }
                            active_window = Some(window);
                            last_viewport_key = None;
                            step_clock.reset();
                            if foreground && session.is_some() {
                                arm_vsync(&mut vsync, &mut vsync_fallback);
                                pending_vsync = true;
                            }
                        }
                        Some(Ok(())) | None => {
                            if let Some(r) = renderer.as_mut() {
                                r.detach_surface();
                            }
                            active_window = None;
                        }
                        Some(Err(err)) => {
                            attach_failures = 1;
                            let backoff = attach_backoff_duration(attach_failures)
                                .unwrap_or(ATTACH_BACKOFF_INITIAL);
                            attach_retry_after = Some(Instant::now() + backoff);
                            log::error(&format!("surface init failed: {err}"));
                            active_window = None;
                        }
                    }
                }
                HostCommand::SurfaceChanged {
                    width: w,
                    height: h,
                } => {
                    if w > 0 && h > 0 {
                        width = w;
                        height = h;
                        if !surface_abort.load(Ordering::Acquire) {
                            if let Some(r) = renderer.as_mut() {
                                r.resize_surface([w, h]);
                            }
                        }
                        last_viewport_key = None;
                        if foreground
                            && session.is_some()
                            && active_window.is_some()
                            && !surface_abort.load(Ordering::Acquire)
                        {
                            pending_vsync = true;
                        }
                    }
                }
                HostCommand::SurfaceDestroyed { ack } => {
                    surface_abort.store(true, Ordering::Release);
                    attach_failures = 0;
                    attach_retry_after = None;
                    if let Some(v) = vsync.as_mut() {
                        v.disarm();
                    }
                    pending_vsync = false;
                    pending_vsync_ts = None;
                    step_clock.reset();
                    if let Some(s) = session.as_mut() {
                        s.audio_bridge.pause();
                        s.save_config_best_effort();
                    }
                    touch.reset();
                    if let Some(r) = renderer.as_mut() {
                        let _ = r.wait_idle();
                        r.detach_surface();
                    }
                    active_window = None;
                    signal_ack(&ack);
                    log::info("Renderer surface detached and window ref dropped");
                }
                HostCommand::GameReady {
                    data_dir,
                    save_dir,
                    config_dir,
                } => {
                    let config_existed = config_dir.join(CONFIG_FILENAME).is_file();
                    let opts = LaunchOptions {
                        data_root: Some(data_dir),
                        save_dir: Some(save_dir),
                        config_dir: Some(config_dir),
                        touch_mode: true,
                        entry: EntryMode::Boot,
                        ..LaunchOptions::default()
                    };
                    let backend = Arc::new(OhosAudioBackend::new());
                    match ShellSession::open_with_media_audio_pack_and_backend(
                        &opts,
                        false,
                        None,
                        None,
                        Some(backend),
                    ) {
                        Ok(mut new_session) => {
                            if !config_existed {
                                new_session.config.scale_mode = ScalePreset::FitLinear;
                            }
                            let insets = mobile_host::lock_host_bridge().safe_area_insets();
                            safe_insets = insets;
                            new_session.set_safe_area_insets(insets);
                            if let Some(r) = renderer.as_mut() {
                                new_session.install_renderer_font(r);
                            }
                            if !foreground || mobile_host::lock_host_bridge().should_pause_audio() {
                                new_session.audio_bridge.pause();
                            }
                            session = Some(new_session);
                            last_viewport_key = None;
                            attempted_vsync_fps = None;
                            vsync_tiers_synced = false;
                            {
                                let mut snap = status.lock().unwrap_or_else(|p| p.into_inner());
                                snap.stage = "ready".to_owned();
                                snap.error.clear();
                            }
                            log::info("ShellSession ready");
                            if foreground && active_window.is_some() && width > 0 && height > 0 {
                                arm_vsync(&mut vsync, &mut vsync_fallback);
                                pending_vsync = true;
                            }
                        }
                        Err(err) => {
                            log::error(&format!("ShellSession open failed: {err}"));
                            let mut snap = status.lock().unwrap_or_else(|p| p.into_inner());
                            snap.stage = "error".to_owned();
                            snap.error = MobileStartupError::session(&err).message().to_owned();
                        }
                    }
                }
                HostCommand::TouchEvent { phase, id, x, y } => {
                    if phase == MobileTouchPhase::Started {
                        touch_count = touch_count.wrapping_add(1);
                    }
                    let Some(s) = session.as_mut() else {
                        continue;
                    };
                    if width == 0 || height == 0 {
                        continue;
                    }
                    let mode = s.config.scale_mode.to_render_mode();
                    let viewport = ViewportTransform::from_surface_and_mode([width, height], mode);
                    let key = (width, height, mode, safe_insets);
                    if last_viewport_key != Some(key) {
                        touch.sync_safe_area(s, viewport);
                        last_viewport_key = Some(key);
                    }
                    let location_finite = x.is_finite() && y.is_finite();
                    let logical = if location_finite {
                        Some(map_screen_to_logical(width, height, mode, x, y))
                    } else {
                        None
                    };
                    let exit_noop = || {};
                    let mut shell_input = ShellInput {
                        session: s,
                        renderer: if surface_abort.load(Ordering::Acquire) {
                            None
                        } else {
                            renderer.as_mut()
                        },
                        owner_hwnd: None,
                        exit: &exit_noop,
                    };
                    let outcome = touch.handle_touch_event(
                        &mut shell_input,
                        id,
                        phase,
                        location_finite,
                        logical,
                        Instant::now(),
                        false,
                    );
                    if outcome.had_input {
                        had_input = true;
                    }
                    if outcome.maybe_resume_audio {
                        let should_resume = {
                            let mut bridge = mobile_host::lock_host_bridge();
                            let cleared = bridge.request_resume_after_noisy()
                                | bridge.request_resume_after_interruption();
                            cleared && !bridge.should_pause_audio()
                        };
                        if should_resume {
                            s.audio_bridge.resume();
                        }
                    }
                }
                HostCommand::SafeArea(sa) => {
                    let sanitized = sa.sanitized();
                    safe_area = sanitized;
                    let insets = sanitized.to_insets();
                    safe_insets = insets;
                    mobile_host::lock_host_bridge().set_safe_area_insets(insets);
                    if let Some(s) = session.as_mut() {
                        s.set_safe_area_insets(insets);
                    }
                    last_viewport_key = None;
                }
                HostCommand::Foreground(is_fg) => {
                    foreground = is_fg;
                    let should_pause_audio = {
                        let mut bridge = mobile_host::lock_host_bridge();
                        bridge.set_activity_paused(!is_fg);
                        bridge.should_pause_audio()
                    };
                    if let Some(s) = session.as_mut() {
                        if is_fg && !should_pause_audio {
                            s.audio_bridge.resume();
                            if let Some(engine) = s.audio_bridge.engine_mut() {
                                if engine.needs_recovery() {
                                    engine.poll_recovery();
                                }
                            }
                        } else if !is_fg {
                            s.audio_bridge.pause();
                            s.save_config_best_effort();
                            touch.reset();
                        }
                    }
                    if is_fg {
                        if active_window.is_some() && width > 0 && height > 0 && session.is_some() {
                            step_clock.reset();
                            arm_vsync(&mut vsync, &mut vsync_fallback);
                            pending_vsync = true;
                            pending_vsync_ts = None;
                        }
                    } else {
                        if let Some(v) = vsync.as_mut() {
                            v.disarm();
                        }
                        pending_vsync = false;
                        pending_vsync_ts = None;
                        step_clock.reset();
                    }
                }
                HostCommand::BackPressed => {
                    if let Some(s) = session.as_mut() {
                        if should_handle_back_press(&mut last_back_handled_at, Instant::now()) {
                            let _outcome = s.handle_android_back();
                            had_input = true;
                        }
                    }
                }
                HostCommand::SetTargetFps(fps) => {
                    if let Some(v) = vsync.as_mut() {
                        let _ = sync_expected_vsync_fps(&mut attempted_vsync_fps, fps, |rate| {
                            v.set_expected_frame_rate(rate)
                        });
                    }
                }
                HostCommand::Vsync {
                    timestamp_ns,
                    generation,
                } => {
                    let accepted = if vsync_fallback {
                        false
                    } else {
                        vsync.as_mut().is_some_and(|v| v.mark_fired(generation))
                    };
                    if accepted && foreground && active_window.is_some() && session.is_some() {
                        if !vsync_tiers_synced {
                            if let (Some(v), Some(s)) = (vsync.as_mut(), session.as_mut()) {
                                if let Some(hz) = v.period_hz() {
                                    let tiers =
                                        available_fps_tiers(RefreshPlatform::Harmony, &[hz]);
                                    s.set_available_fps_tiers(tiers);
                                    attempted_vsync_fps = None;
                                    vsync_tiers_synced = true;
                                }
                            }
                        }
                        pending_vsync = true;
                        pending_vsync_ts = Some(timestamp_ns);
                    }
                }
                HostCommand::Wake => {}
            }
        }

        // Poll host bridge events (picker outcomes, memory warnings, queued picker actions).
        if let Some(s) = session.as_mut() {
            let (picker_outcomes, trim_mem) = {
                let mut bridge = mobile_host::lock_host_bridge();
                let trim = bridge.take_trim_memory_level().is_some() | bridge.take_memory_warning();
                (bridge.take_mobile_picker_outcomes(), trim)
            };
            if trim_mem {
                s.trim_memory_caches();
                if let Some(r) = renderer.as_mut() {
                    r.trim_text_atlas();
                }
            }
            for outcome in picker_outcomes {
                match outcome {
                    MobilePickerOutcome::Import(res) => {
                        let staged_path = res.staged_path.clone();
                        if let Some(prev) = active_import_tmp.take() {
                            if staged_path.as_ref() != Some(&prev) {
                                cleanup_registered_import_tmp(&prev.to_string_lossy());
                            }
                        }
                        s.handle_saf_import_result(res);
                        if let Some(path) = staged_path {
                            if s.overlay.modal.is_some() {
                                active_import_tmp = Some(path);
                            } else {
                                cleanup_registered_import_tmp(&path.to_string_lossy());
                            }
                        }
                    }
                    MobilePickerOutcome::Export(res) => s.handle_saf_export_result(res),
                }
                had_input = true;
            }
            if let Some(path) = active_import_tmp.as_ref() {
                if s.overlay.modal.is_none() {
                    let path_str = path.to_string_lossy().into_owned();
                    active_import_tmp = None;
                    cleanup_registered_import_tmp(&path_str);
                }
            }
            if !vsync_fallback {
                let target_fps = s.effective_target_fps;
                if let Some(v) = vsync.as_mut() {
                    let _ = sync_expected_vsync_fps(&mut attempted_vsync_fps, target_fps, |rate| {
                        v.set_expected_frame_rate(rate)
                    });
                }
            }
            if let Some(action) = s.take_pending_saf_action() {
                queue_picker_action(s, &picker_queue, action);
            }
        }

        if surface_abort.load(Ordering::Acquire) {
            if let Some(v) = vsync.as_mut() {
                v.disarm();
            }
            pending_vsync = false;
            pending_vsync_ts = None;
            if let Some(r) = renderer.as_mut() {
                if r.has_surface() {
                    r.detach_surface();
                }
            }
            if active_window.is_some() {
                active_window = None;
            }
        }

        if !surface_abort.load(Ordering::Acquire)
            && pending_vsync
            && foreground
            && active_window.is_some()
            && width > 0
            && height > 0
        {
            if let (Some(r), Some(s)) = (renderer.as_mut(), session.as_mut()) {
                if r.needs_surface_recreation() && !surface_abort.load(Ordering::Acquire) {
                    let retry_due = match attach_retry_after {
                        Some(deadline) => Instant::now() >= deadline,
                        None => true,
                    };
                    if retry_due {
                        if let Some(win) = active_window.as_ref() {
                            if !surface_abort.load(Ordering::Acquire) {
                                match r.attach_surface_target(Arc::clone(win), [width, height]) {
                                    Ok(()) => {
                                        if attach_failures > 0 {
                                            log::info(&format!(
                                                "surface reattach recovered after {attach_failures} consecutive failure(s)"
                                            ));
                                        }
                                        attach_failures = 0;
                                        attach_retry_after = None;
                                        step_clock.reset();
                                    }
                                    Err(err) => {
                                        attach_failures = attach_failures.saturating_add(1);
                                        let backoff = attach_backoff_duration(attach_failures)
                                            .unwrap_or(ATTACH_BACKOFF_INITIAL);
                                        attach_retry_after = Some(Instant::now() + backoff);
                                        pending_vsync = false;
                                        log::warn(&format!(
                                            "surface reattach failed (consecutive={attach_failures}, backoff={}ms): {err}",
                                            backoff.as_millis()
                                        ));
                                    }
                                }
                            }
                        }
                    } else {
                        // Inside attach backoff window: leave surface unpresented this tick;
                        // `recv_timeout` above still wakes immediately on destroy commands.
                        pending_vsync = false;
                    }
                }
                if !surface_abort.load(Ordering::Acquire)
                    && pending_vsync
                    && r.has_surface()
                    && !r.is_device_lost()
                {
                    let now = Instant::now();
                    let due_ticks = step_clock.advance_and_due_ticks(now, pending_vsync_ts.take());
                    let mode = s.config.scale_mode.to_render_mode();
                    let viewport = ViewportTransform::from_surface_and_mode([width, height], mode);
                    let key = (width, height, mode, safe_insets);
                    if last_viewport_key != Some(key) {
                        touch.sync_safe_area(s, viewport);
                        last_viewport_key = Some(key);
                    }
                    touch.prune_orphan_contacts(s, now);
                    touch.edge_swipe.prune_orphan(now);
                    let touch_overlay_open =
                        s.overlay.any_blocking_overlay() || s.quick_dock.expanded;
                    let dialogue_or_transition = s.game.dialogue_or_transition_active();
                    s.input.update_touch_hold(
                        now,
                        s.game.choices_active(),
                        dialogue_or_transition,
                        touch_overlay_open,
                    );
                    if !mobile_touch::allow_touch_double_tap_back(s) {
                        s.input.clear_double_tap_history();
                    }
                    s.sync_quick_dock_state();
                    let ripple = touch.current_ripple(now);
                    if due_ticks == 0 {
                        // Present intermediate high-refresh frames (e.g. 90/120 Hz) without
                        // advancing 60 Hz gameplay logic or dropping frames.
                        let _summary = s.render_only(r, viewport, ripple);
                    } else {
                        for tick in 0..due_ticks {
                            let tick_input = had_input && tick == 0;
                            if tick + 1 < due_ticks {
                                let _summary = s.step_logic_only(tick_input);
                            } else {
                                let _summary = s.step_and_render(r, tick_input, viewport, ripple);
                            }
                        }
                        had_input = false;
                    }
                    if let Some(action) = s.take_pending_saf_action() {
                        queue_picker_action(s, &picker_queue, action);
                    }
                    if r.last_present_succeeded() {
                        frame = frame.wrapping_add(1);
                        fps_frames += 1;
                        let elapsed = fps_window_start.elapsed();
                        if elapsed >= Duration::from_secs(1) {
                            fps = fps_frames as f32 / elapsed.as_secs_f32();
                            fps_frames = 0;
                            fps_window_start = Instant::now();
                        }
                    }
                    pending_vsync = false;
                }
            }
            if !surface_abort.load(Ordering::Acquire)
                && !vsync_fallback
                && foreground
                && active_window.is_some()
                && session.is_some()
            {
                arm_vsync(&mut vsync, &mut vsync_fallback);
            }
        }

        allow_system_back.store(
            session.as_ref().is_some_and(session_allows_system_back),
            Ordering::Release,
        );
        let vsync_active = !vsync_fallback && vsync.as_ref().is_some_and(OhosVsync::is_armed);
        sync_status(
            &status,
            &renderer,
            &session,
            width,
            height,
            frame,
            fps,
            foreground,
            active_window.is_some(),
            vsync_active,
            safe_area,
            touch_count,
        );
    }

    allow_system_back.store(false, Ordering::Release);
    if let Some(path) = active_import_tmp.take() {
        cleanup_registered_import_tmp(&path.to_string_lossy());
    }
    if let Some(s) = session.as_mut() {
        s.save_config_best_effort();
    }
    if let Some(r) = renderer.as_mut() {
        let _ = r.wait_idle();
        r.detach_surface();
    }
    drop(active_window);
    drop(renderer);
    drop(session);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_area_sanitizes_non_finite_negative_and_oversized_values() {
        let sa = SafeAreaPixels {
            left: f32::NAN,
            top: f32::INFINITY,
            right: f32::NEG_INFINITY,
            bottom: -42.5,
            dpi: f32::INFINITY,
        };
        let sanitized = sa.sanitized();
        assert_eq!(sanitized.left, 0.0);
        assert_eq!(sanitized.top, 0.0);
        assert_eq!(sanitized.right, 0.0);
        assert_eq!(sanitized.bottom, 0.0);
        assert_eq!(sanitized.dpi, 0.0);
        assert_eq!(
            sa.to_insets(),
            SafeAreaInsets {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            }
        );

        let oversized = SafeAreaPixels {
            left: 1e20,
            top: 99_999.0,
            right: 48.6,
            bottom: 32.4,
            dpi: 9999.0,
        };
        assert_eq!(oversized.sanitized().dpi, MAX_SAFE_AREA_DPI);
        assert_eq!(
            oversized.to_insets(),
            SafeAreaInsets {
                left: MAX_SAFE_AREA_PX as i32,
                top: MAX_SAFE_AREA_PX as i32,
                right: 49,
                bottom: 32,
            }
        );
    }

    #[test]
    fn frame_step_clock_keeps_60hz_logic_without_dropping_90_or_120hz_frames() {
        let base = Instant::now();

        // 60.000 Hz: 1 tick every VSync, zero 0/2 alternation.
        let mut c60 = FrameStepClock::default();
        let mut total_60 = 0u32;
        for i in 0..60 {
            let ts = 1_000_000_000i64 + i * 16_666_667;
            let ticks = c60.advance_and_due_ticks(base + Duration::from_nanos(ts as u64), Some(ts));
            assert_eq!(ticks, 1);
            total_60 += ticks;
        }
        assert_eq!(total_60, 60);

        // 90 Hz: 90 frames rendered, ~60 logic ticks (no drop to 45 Hz).
        let mut c90 = FrameStepClock::default();
        let mut total_90 = 0u32;
        let mut zero_tick_frames_90 = 0u32;
        for i in 0..91 {
            let ts = 1_000_000_000i64 + i * 11_111_111;
            let ticks = c90.advance_and_due_ticks(base + Duration::from_nanos(ts as u64), Some(ts));
            assert!(ticks <= 1);
            if ticks == 0 {
                zero_tick_frames_90 += 1;
            }
            total_90 += ticks;
        }
        assert_eq!(total_90, 61);
        assert_eq!(zero_tick_frames_90, 30);

        // 120 Hz: 120 frames rendered, ~60 logic ticks.
        let mut c120 = FrameStepClock::default();
        let mut total_120 = 0u32;
        let mut zero_tick_frames_120 = 0u32;
        for i in 0..121 {
            let ts = 1_000_000_000i64 + i * 8_333_333;
            let ticks =
                c120.advance_and_due_ticks(base + Duration::from_nanos(ts as u64), Some(ts));
            assert!(ticks <= 1);
            if ticks == 0 {
                zero_tick_frames_120 += 1;
            }
            total_120 += ticks;
        }
        assert_eq!(total_120, 61);
        assert_eq!(zero_tick_frames_120, 60);

        // Stall is capped at MAX_LOGIC_CATCHUP_TICKS.
        let ticks = c60.advance_and_due_ticks(base + Duration::from_secs(3), Some(3_000_000_000));
        assert_eq!(ticks, crate::frame_pacing::MAX_LOGIC_CATCHUP_TICKS);

        // Reset starts cleanly with 1 tick.
        c60.reset();
        assert_eq!(c60.advance_and_due_ticks(base, Some(5_000_000_000)), 1);
    }

    #[test]
    fn attach_backoff_doubles_from_50ms_and_caps_at_500ms() {
        assert_eq!(attach_backoff_duration(0), None);
        assert_eq!(attach_backoff_duration(1), Some(Duration::from_millis(50)));
        assert_eq!(attach_backoff_duration(2), Some(Duration::from_millis(100)));
        assert_eq!(attach_backoff_duration(3), Some(Duration::from_millis(200)));
        assert_eq!(attach_backoff_duration(4), Some(Duration::from_millis(400)));
        assert_eq!(attach_backoff_duration(5), Some(Duration::from_millis(500)));
        assert_eq!(
            attach_backoff_duration(20),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            attach_backoff_duration(u32::MAX),
            Some(Duration::from_millis(500))
        );
    }

    #[test]
    fn json_escape_delegates_to_strict_control_char_escaping() {
        assert_eq!(json_escape("a\0b\x01\x1fc"), "a\\u0000b\\u0001\\u001fc");
        assert_eq!(json_escape("\"\n\\"), "\\\"\\n\\\\");
        assert!(StatusSnapshot::to_json(&StatusSnapshot {
            error: "bad\x00path".to_owned(),
            ..StatusSnapshot::default()
        })
        .contains("\\u0000"));
    }

    #[test]
    fn should_trim_for_memory_level_matches_low_and_critical_levels() {
        assert!(!should_trim_for_memory_level(0)); // MODERATE
        assert!(should_trim_for_memory_level(MEMORY_LEVEL_LOW));
        assert!(should_trim_for_memory_level(MEMORY_LEVEL_CRITICAL));
        assert!(!should_trim_for_memory_level(3)); // UI_HIDDEN
        assert!(!should_trim_for_memory_level(4)); // BACKGROUND_MODERATE
        assert!(should_trim_for_memory_level(MEMORY_LEVEL_BACKGROUND_LOW));
        assert!(should_trim_for_memory_level(
            MEMORY_LEVEL_BACKGROUND_CRITICAL
        ));
    }

    #[test]
    fn should_handle_back_press_deduplicates_within_window() {
        let mut last = None;
        let t0 = Instant::now();
        assert!(should_handle_back_press(&mut last, t0));
        assert!(!should_handle_back_press(
            &mut last,
            t0 + Duration::from_millis(30)
        ));
        assert!(should_handle_back_press(&mut last, t0 + BACK_DEDUP_WINDOW));
    }

    #[test]
    fn dispatch_back_press_routes_ready_and_system_back_flag() {
        let allow_system_back = AtomicBool::new(false);
        let mut queued = 0u32;

        // Not ready -> pass through to OS without queuing.
        assert!(!dispatch_back_press(false, &allow_system_back, || {
            queued += 1;
            true
        }));
        assert_eq!(queued, 0);

        // Ready + title root without overlays -> pass through to OS without queuing.
        allow_system_back.store(true, Ordering::Release);
        assert!(!dispatch_back_press(true, &allow_system_back, || {
            queued += 1;
            true
        }));
        assert_eq!(queued, 0);

        // Ready + non-root or overlay open -> consume and enqueue back command.
        allow_system_back.store(false, Ordering::Release);
        assert!(dispatch_back_press(true, &allow_system_back, || {
            queued += 1;
            true
        }));
        assert_eq!(queued, 1);

        // Ready + channel disconnected -> returns false.
        assert!(!dispatch_back_press(true, &allow_system_back, || false));
    }

    #[test]
    fn allows_system_back_state_requires_root_title_without_any_overlay() {
        assert!(allows_system_back_state(true, false, false, false, false));
        assert!(!allows_system_back_state(false, false, false, false, false));
        assert!(!allows_system_back_state(true, true, false, false, false));
        assert!(!allows_system_back_state(true, false, true, false, false));
        assert!(!allows_system_back_state(true, false, false, true, false));
        assert!(!allows_system_back_state(true, false, false, false, true));
    }

    #[test]
    fn sync_expected_vsync_fps_records_rejected_tier_and_retries_on_change_or_reset() {
        let mut attempted = None;
        let mut calls = Vec::new();

        // Rejected tier still records attempt so subsequent frames do not retry/spam warnings.
        assert_eq!(
            sync_expected_vsync_fps(&mut attempted, 90, |fps| {
                calls.push(fps);
                false
            }),
            Some(false)
        );
        assert_eq!(attempted, Some(90));
        assert_eq!(calls, vec![90]);

        assert_eq!(
            sync_expected_vsync_fps(&mut attempted, 90, |fps| {
                calls.push(fps);
                true
            }),
            None
        );
        assert_eq!(calls, vec![90]);

        // Changing target_fps triggers a new attempt.
        assert_eq!(
            sync_expected_vsync_fps(&mut attempted, 60, |fps| {
                calls.push(fps);
                true
            }),
            Some(true)
        );
        assert_eq!(attempted, Some(60));
        assert_eq!(calls, vec![90, 60]);

        // Same accepted target_fps is deduplicated.
        assert_eq!(
            sync_expected_vsync_fps(&mut attempted, 60, |fps| {
                calls.push(fps);
                true
            }),
            None
        );
        assert_eq!(calls, vec![90, 60]);

        // Resetting tracked attempt (e.g. VSync recreate or tier resync) retries cleanly.
        attempted = None;
        assert_eq!(
            sync_expected_vsync_fps(&mut attempted, 60, |fps| {
                calls.push(fps);
                true
            }),
            Some(true)
        );
        assert_eq!(calls, vec![90, 60, 60]);
    }

    #[test]
    fn cleanup_import_tmp_file_in_enforces_prefix_and_no_symlink() {
        let root = std::env::temp_dir().join(format!(
            "wolf_ohos_import_cleanup_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&root);
        let cache_dir = root.join("cache");
        let import_dir = cache_dir.join("import_tmp");
        let outside_dir = root.join("outside");
        fs::create_dir_all(&import_dir).expect("create import_tmp");
        fs::create_dir_all(&outside_dir).expect("create outside");

        let valid_file = import_dir.join("1_123_save.sav");
        let outside_file = outside_dir.join("keep.sav");
        let sibling_dir = cache_dir.join("import_tmp_evil");
        fs::create_dir_all(&sibling_dir).expect("create sibling");
        let sibling_file = sibling_dir.join("keep.sav");
        fs::write(&valid_file, b"tmp").expect("write valid");
        fs::write(&outside_file, b"keep").expect("write outside");
        fs::write(&sibling_file, b"keep").expect("write sibling");

        assert!(!cleanup_import_tmp_file_in(&cache_dir, &outside_file));
        assert!(!cleanup_import_tmp_file_in(&cache_dir, &sibling_file));
        assert!(!cleanup_import_tmp_file_in(
            &cache_dir,
            &import_dir.join("../outside/keep.sav")
        ));
        assert!(outside_file.is_file());
        assert!(sibling_file.is_file());

        #[cfg(unix)]
        {
            let link_path = import_dir.join("link.sav");
            std::os::unix::fs::symlink(&outside_file, &link_path).expect("create symlink");
            assert!(!cleanup_import_tmp_file_in(&cache_dir, &link_path));
            assert!(outside_file.is_file());
            assert!(link_path.symlink_metadata().is_ok());
        }

        assert!(cleanup_import_tmp_file_in(&cache_dir, &valid_file));
        assert!(!valid_file.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
