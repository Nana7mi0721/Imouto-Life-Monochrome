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
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use wolf_render::{fit_scale, integer_scale, Renderer, ScaleMode};

use crate::cli::{EntryMode, LaunchOptions, ScalePreset};
use crate::config::CONFIG_FILENAME;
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
const LOGIC_STEP_MIN_INTERVAL: Duration = Duration::from_nanos(14_000_000);
const VSYNC_WATCHDOG_TIMEOUT: Duration = Duration::from_millis(100);
const DESTROY_ACK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default)]
pub struct SafeAreaPixels {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub dpi: f32,
}

impl SafeAreaPixels {
    fn to_insets(self) -> SafeAreaInsets {
        SafeAreaInsets {
            left: self.left.max(0.0).round() as i32,
            top: self.top.max(0.0).round() as i32,
            right: self.right.max(0.0).round() as i32,
            bottom: self.bottom.max(0.0).round() as i32,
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
    Vsync,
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
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push(' ');
            }
            c => out.push(c),
        }
    }
    out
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
    staging_started: AtomicBool,
}

static HOST_RUNTIME: OnceLock<OhosHostRuntime> = OnceLock::new();

pub fn runtime() -> &'static OhosHostRuntime {
    HOST_RUNTIME.get_or_init(OhosHostRuntime::spawn)
}

impl OhosHostRuntime {
    fn spawn() -> Self {
        let (tx, rx) = mpsc::channel();
        let status = Arc::new(Mutex::new(StatusSnapshot::default()));
        let picker_queue = Arc::new(Mutex::new(VecDeque::new()));
        let status_thread = Arc::clone(&status);
        let picker_thread = Arc::clone(&picker_queue);
        if let Err(err) = thread::Builder::new()
            .name("wolf-ohos-render".to_owned())
            .spawn(move || render_thread_main(rx, status_thread, picker_thread))
        {
            log::error(&format!("failed to spawn render thread: {err}"));
        }
        Self {
            tx,
            status,
            picker_queue,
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
            log::error("SurfaceDestroyed timed out waiting for render thread ack");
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

    pub fn on_vsync(&self, _timestamp_ns: i64) {
        let _ = self.tx.send(HostCommand::Vsync);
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
) {
    let mut renderer: Option<Renderer> = None;
    let mut session: Option<ShellSession> = None;
    let mut touch = MobileTouchController::new();
    let mut active_window: Option<Arc<OhosWindowHandle>> = None;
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
    let mut last_step_at: Option<Instant> = None;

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
        let can_render =
            foreground && active_window.is_some() && width > 0 && height > 0 && session.is_some();
        let first_cmd = if can_render {
            let timeout = if vsync_fallback {
                TARGET_FRAME_INTERVAL
            } else {
                arm_vsync(&mut vsync, &mut vsync_fallback);
                VSYNC_WATCHDOG_TIMEOUT
            };
            match rx.recv_timeout(timeout) {
                Ok(cmd) => Some(cmd),
                Err(RecvTimeoutError::Timeout) => {
                    if !vsync_fallback {
                        if let Some(v) = vsync.as_mut() {
                            v.disarm();
                        }
                        arm_vsync(&mut vsync, &mut vsync_fallback);
                    }
                    pending_vsync = true;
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
        while let Ok(cmd) = rx.try_recv() {
            commands.push(cmd);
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
                    let init_res = if let Some(r) = renderer.as_mut() {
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
                    };
                    match init_res {
                        Ok(()) => {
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
                            if foreground && session.is_some() {
                                arm_vsync(&mut vsync, &mut vsync_fallback);
                                pending_vsync = true;
                            }
                        }
                        Err(err) => {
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
                        if let Some(r) = renderer.as_mut() {
                            r.resize_surface([w, h]);
                        }
                        last_viewport_key = None;
                        if foreground && session.is_some() && active_window.is_some() {
                            pending_vsync = true;
                        }
                    }
                }
                HostCommand::SurfaceDestroyed { ack } => {
                    if let Some(v) = vsync.as_mut() {
                        v.disarm();
                    }
                    pending_vsync = false;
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
                        renderer: renderer.as_mut(),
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
                    safe_area = sa;
                    let insets = sa.to_insets();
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
                            arm_vsync(&mut vsync, &mut vsync_fallback);
                            pending_vsync = true;
                        }
                    } else {
                        if let Some(v) = vsync.as_mut() {
                            v.disarm();
                        }
                        pending_vsync = false;
                    }
                }
                HostCommand::Vsync => {
                    if let Some(v) = vsync.as_mut() {
                        v.mark_fired();
                    }
                    if foreground && active_window.is_some() && session.is_some() {
                        pending_vsync = true;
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
                    MobilePickerOutcome::Import(res) => s.handle_saf_import_result(res),
                    MobilePickerOutcome::Export(res) => s.handle_saf_export_result(res),
                }
                had_input = true;
            }
            if let Some(action) = s.take_pending_saf_action() {
                queue_picker_action(s, &picker_queue, action);
            }
        }

        if pending_vsync && foreground && active_window.is_some() && width > 0 && height > 0 {
            if let (Some(r), Some(s)) = (renderer.as_mut(), session.as_mut()) {
                if r.needs_surface_recreation() {
                    if let Some(win) = active_window.as_ref() {
                        if let Err(err) = r.attach_surface_target(Arc::clone(win), [width, height])
                        {
                            log::warn(&format!("surface reattach failed: {err}"));
                        }
                    }
                }
                if r.has_surface() && !r.is_device_lost() {
                    let now = Instant::now();
                    // Cap logic stepping near 60 Hz so 90/120 Hz displays never speed up gameplay.
                    let ready_to_step = last_step_at.is_none_or(|prev| {
                        now.saturating_duration_since(prev) >= LOGIC_STEP_MIN_INTERVAL
                    });
                    if ready_to_step {
                        last_step_at = Some(now);
                        let mode = s.config.scale_mode.to_render_mode();
                        let viewport =
                            ViewportTransform::from_surface_and_mode([width, height], mode);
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
                        let _summary = s.step_and_render(r, had_input, viewport, ripple);
                        had_input = false;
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
                    }
                    pending_vsync = false;
                }
            }
            if !vsync_fallback && foreground && active_window.is_some() && session.is_some() {
                arm_vsync(&mut vsync, &mut vsync_fallback);
            }
        }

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
