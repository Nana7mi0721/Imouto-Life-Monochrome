//! Thread-safe lifecycle controller and dedicated GLES render thread for OHOS.
//!
//! Synchronization invariant:
//! - ArkTS / `OH_NativeXComponent` callbacks NEVER execute GLES calls directly; they
//!   send commands over an `mpsc` channel to the dedicated `"wolf-ohos-render"` thread.
//! - `OnSurfaceDestroyed` synchronously waits on a `Condvar` until the render thread
//!   calls `renderer.wait_idle()`, `renderer.detach_surface()`, and drops its
//!   `Arc<OhosWindowHandle>` reference. The render thread NEVER blocks waiting on
//!   the ArkTS thread, so there is no deadlock cycle even if `AppForeground(false)`
//!   arrives before `SurfaceDestroyed`.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use wolf_audio::{DecodedAudio, Engine};
use wolf_render::{Renderer, ScaleMode};

use super::audio::OhosAudioBackend;
use super::diag_frame::{build_diagnostic_sdf, SafeAreaPixels, TouchMarker};
use super::log;
use super::native_window::OhosWindowHandle;

const TARGET_FRAME_INTERVAL: Duration = Duration::from_millis(16);
const DESTROY_ACK_TIMEOUT: Duration = Duration::from_secs(3);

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
    Touch {
        down: bool,
        active: bool,
        id: i32,
        x: f32,
        y: f32,
    },
    SafeArea(SafeAreaPixels),
    Foreground(bool),
    TestTone(bool),
}

#[derive(Clone, Debug, Default)]
pub struct DiagnosticsSnapshot {
    pub width: u32,
    pub height: u32,
    pub frame: u64,
    pub fps: f32,
    pub adapter: String,
    pub backend: String,
    pub foreground: bool,
    pub surface_active: bool,
    pub touch_count: u64,
    pub last_touch_x: f32,
    pub last_touch_y: f32,
    pub last_touch_down: bool,
    pub safe_left: f32,
    pub safe_top: f32,
    pub safe_right: f32,
    pub safe_bottom: f32,
    pub dpi: f32,
    pub audio_active: bool,
    pub audio_sample_rate: u32,
    pub audio_channels: u16,
    pub test_tone: bool,
    pub last_error: String,
}

impl DiagnosticsSnapshot {
    pub fn to_json(&self) -> String {
        let esc = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', " ")
                .replace('\r', " ")
        };
        format!(
            "{{\"width\":{},\"height\":{},\"frame\":{},\"fps\":{:.1},\"adapter\":\"{}\",\"backend\":\"{}\",\"foreground\":{},\"surfaceActive\":{},\"touchCount\":{},\"touchX\":{:.1},\"touchY\":{:.1},\"touchDown\":{},\"safeLeft\":{:.1},\"safeTop\":{:.1},\"safeRight\":{:.1},\"safeBottom\":{:.1},\"dpi\":{:.2},\"audioActive\":{},\"audioRate\":{},\"audioCh\":{},\"testTone\":{},\"error\":\"{}\"}}",
            self.width,
            self.height,
            self.frame,
            self.fps,
            esc(&self.adapter),
            esc(&self.backend),
            self.foreground,
            self.surface_active,
            self.touch_count,
            self.last_touch_x,
            self.last_touch_y,
            self.last_touch_down,
            self.safe_left,
            self.safe_top,
            self.safe_right,
            self.safe_bottom,
            self.dpi,
            self.audio_active,
            self.audio_sample_rate,
            self.audio_channels,
            self.test_tone,
            esc(&self.last_error),
        )
    }
}

pub struct OhosHostRuntime {
    tx: Sender<HostCommand>,
    diag: Arc<Mutex<DiagnosticsSnapshot>>,
}

static HOST_RUNTIME: OnceLock<OhosHostRuntime> = OnceLock::new();

pub fn runtime() -> &'static OhosHostRuntime {
    HOST_RUNTIME.get_or_init(OhosHostRuntime::spawn)
}

impl OhosHostRuntime {
    fn spawn() -> Self {
        let (tx, rx) = mpsc::channel();
        let diag = Arc::new(Mutex::new(DiagnosticsSnapshot {
            foreground: true,
            ..DiagnosticsSnapshot::default()
        }));
        let diag_thread = Arc::clone(&diag);
        if let Err(err) = thread::Builder::new()
            .name("wolf-ohos-render".to_owned())
            .spawn(move || render_thread_main(rx, diag_thread))
        {
            log::error(&format!("failed to spawn render thread: {err}"));
        }
        Self { tx, diag }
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

    pub fn on_touch(&self, down: bool, active: bool, id: i32, x: f32, y: f32) {
        let _ = self.tx.send(HostCommand::Touch {
            down,
            active,
            id,
            x,
            y,
        });
    }

    pub fn set_safe_area(&self, safe_area: SafeAreaPixels) {
        let _ = self.tx.send(HostCommand::SafeArea(safe_area));
    }

    pub fn set_foreground(&self, active: bool) {
        log::info(&format!("AppForeground({active})"));
        let _ = self.tx.send(HostCommand::Foreground(active));
    }

    pub fn set_test_tone(&self, enabled: bool) {
        log::info(&format!("TestTone({enabled})"));
        let _ = self.tx.send(HostCommand::TestTone(enabled));
    }

    pub fn diagnostics_json(&self) -> String {
        self.diag
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .to_json()
    }
}

fn build_test_tone(sample_rate: u32, channels: u16) -> DecodedAudio {
    let rate = sample_rate.max(8_000);
    let ch = channels.max(1) as usize;
    // Exactly 440 cycles in 1.0 second at 48 kHz for a click-free loop seam.
    let frames = rate as usize;
    let freq = 440.0_f32;
    let mut samples = Vec::with_capacity(frames * ch);
    for i in 0..frames {
        let t = i as f32 / rate as f32;
        let sample = (std::f32::consts::TAU * freq * t).sin() * 0.25;
        for _ in 0..ch {
            samples.push(sample);
        }
    }
    DecodedAudio {
        sample_rate: rate,
        channels: ch as u16,
        samples,
        loop_start: None,
        loop_end: None,
    }
}

fn signal_ack(ack: &Arc<(Mutex<bool>, Condvar)>) {
    let (lock, cvar) = &**ack;
    let mut done = lock.lock().unwrap_or_else(|p| p.into_inner());
    *done = true;
    cvar.notify_all();
}

fn render_thread_main(rx: mpsc::Receiver<HostCommand>, diag: Arc<Mutex<DiagnosticsSnapshot>>) {
    let mut renderer: Option<Renderer> = None;
    let mut active_window: Option<Arc<OhosWindowHandle>> = None;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut foreground = true;
    let mut safe_area = SafeAreaPixels::default();
    let mut touch: Option<TouchMarker> = None;
    let mut touch_count = 0u64;
    let mut frame = 0u64;
    let mut fps_window_start = Instant::now();
    let mut fps_frames = 0u64;
    let mut fps = 0.0_f32;
    let mut test_tone = false;

    // Phase 2 OHAudio prototype driven through the standard wolf-audio Engine pipeline.
    let mut audio = Engine::with_backend(".", Vec::new(), None, Arc::new(OhosAudioBackend::new()));
    log::info(&format!(
        "OHAudio engine init: silent={} rate={} ch={}",
        audio.is_silent(),
        audio.sample_rate(),
        audio.channels()
    ));

    let sync_diag = |diag: &Arc<Mutex<DiagnosticsSnapshot>>,
                     renderer: &Option<Renderer>,
                     audio: &Engine,
                     width: u32,
                     height: u32,
                     frame: u64,
                     fps: f32,
                     foreground: bool,
                     surface_active: bool,
                     safe_area: SafeAreaPixels,
                     touch: Option<TouchMarker>,
                     touch_count: u64,
                     test_tone: bool,
                     err: Option<String>| {
        let mut snap = diag.lock().unwrap_or_else(|p| p.into_inner());
        snap.width = width;
        snap.height = height;
        snap.frame = frame;
        snap.fps = fps;
        snap.foreground = foreground;
        snap.surface_active = surface_active;
        snap.touch_count = touch_count;
        if let Some(m) = touch {
            snap.last_touch_x = m.x;
            snap.last_touch_y = m.y;
            snap.last_touch_down = m.down;
        }
        snap.safe_left = safe_area.left;
        snap.safe_top = safe_area.top;
        snap.safe_right = safe_area.right;
        snap.safe_bottom = safe_area.bottom;
        snap.dpi = safe_area.dpi;
        snap.audio_active = !audio.is_silent() && !audio.is_paused();
        snap.audio_sample_rate = audio.sample_rate();
        snap.audio_channels = audio.channels();
        snap.test_tone = test_tone;
        if let Some(r) = renderer.as_ref() {
            let info = r.adapter_info();
            snap.adapter = info.name.clone();
            snap.backend = format!("{:?}", info.backend);
        }
        if let Some(msg) = err {
            snap.last_error = msg;
        }
    };

    loop {
        let can_render = foreground && active_window.is_some() && width > 0 && height > 0;
        let first_cmd = if can_render {
            match rx.recv_timeout(TARGET_FRAME_INTERVAL) {
                Ok(cmd) => Some(cmd),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };

        let mut pending_err: Option<String> = None;
        let mut commands = Vec::with_capacity(8);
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
                                let info = r.adapter_info();
                                log::info(&format!(
                                    "Renderer ready: backend={:?} adapter={} surface={}x{}",
                                    info.backend, info.name, w, h
                                ));
                            }
                            active_window = Some(window);
                        }
                        Err(err) => {
                            let msg = format!("surface init failed: {err}");
                            log::error(&msg);
                            pending_err = Some(msg);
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
                    }
                }
                HostCommand::SurfaceDestroyed { ack } => {
                    if let Some(r) = renderer.as_mut() {
                        let _ = r.wait_idle();
                        r.detach_surface();
                    }
                    // Drop the retained OHNativeWindow handle only after wgpu::Surface is detached.
                    active_window = None;
                    signal_ack(&ack);
                    log::info("Renderer surface detached and window ref dropped");
                }
                HostCommand::Touch {
                    down,
                    active,
                    id,
                    x,
                    y,
                } => {
                    if active {
                        touch_count = touch_count.wrapping_add(1);
                        touch = Some(TouchMarker { x, y, down });
                        log::info(&format!("Touch id={id} down={down} pos=({x:.1},{y:.1})"));
                    } else {
                        touch = Some(TouchMarker { x, y, down: false });
                    }
                }
                HostCommand::SafeArea(sa) => {
                    safe_area = sa;
                }
                HostCommand::Foreground(is_fg) => {
                    foreground = is_fg;
                    if is_fg {
                        audio.resume();
                        if audio.needs_recovery() {
                            audio.poll_recovery();
                        }
                    } else {
                        audio.pause();
                    }
                }
                HostCommand::TestTone(enabled) => {
                    test_tone = enabled;
                    if enabled {
                        let tone = build_test_tone(audio.sample_rate(), audio.channels());
                        audio.play_bgm_audio(tone, true, 0.45);
                        if foreground && audio.is_paused() {
                            audio.resume();
                        }
                        if audio.needs_recovery() {
                            audio.poll_recovery();
                        }
                    } else {
                        audio.stop_bgm(0);
                    }
                }
            }
        }

        if foreground && audio.needs_recovery() {
            audio.poll_recovery();
        }
        audio.drain_retired_voices();

        if foreground && active_window.is_some() && width > 0 && height > 0 {
            if let Some(r) = renderer.as_mut() {
                if r.needs_surface_recreation() {
                    if let Some(win) = active_window.as_ref() {
                        if let Err(err) = r.attach_surface_target(Arc::clone(win), [width, height])
                        {
                            let msg = format!("surface reattach failed: {err}");
                            log::warn(&msg);
                            pending_err = Some(msg);
                        }
                    }
                }
                if r.has_surface() && !r.is_device_lost() {
                    let batches = build_diagnostic_sdf(width, height, frame, safe_area, touch);
                    r.set_ui_overlay(&batches, &[]);
                    r.present();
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
            }
        }

        sync_diag(
            &diag,
            &renderer,
            &audio,
            width,
            height,
            frame,
            fps,
            foreground,
            active_window.is_some(),
            safe_area,
            touch,
            touch_count,
            test_tone,
            pending_err,
        );
    }

    if let Some(r) = renderer.as_mut() {
        let _ = r.wait_idle();
        r.detach_surface();
    }
    drop(active_window);
    drop(renderer);
    drop(audio);
}
