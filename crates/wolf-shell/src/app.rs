//! Desktop interactive `winit 0.30` event loop (`ApplicationHandler`) for `wolf-shell`.
//!
//! Drives a fixed 60 Hz logic accumulator over [`ShellSession`] decoupled from
//! the `effective_target_fps` presentation cadence, and respects static-scene
//! idle throttling, restores/saves
//! window geometry, loads a DPI-appropriate titlebar icon, and routes keyboard, mouse,
//! scroll wheel, and touch inputs cleanly across overlays and the WOLF runtime.

use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowId};
use wolf_render::{window_surface_size, Renderer, LOGICAL_H, LOGICAL_W};

use crate::cli::LaunchOptions;
use crate::config::WindowRect;
use crate::frame_pacing::{
    advance_deadline_no_burst_ns, available_fps_tiers, effective_spin_lead, host_refresh_platform,
    logic_ticks_due_ns, pace_spin_duration_from_env, plan_frame_wake, render_interval_for_fps,
    spin_until, HighResTimerGuard, RefreshPlatform, WakePlan,
};
use crate::gamepad::{GamepadRouter, NativeGamepadPoller};
use crate::input::{
    is_clean_view_key, is_clean_view_mouse, keycode_to_wolf_bit, mouse_button_mask, route_wheel,
    valid_pointer_position, TouchGesture, WheelAction,
};
use crate::lifecycle::ExitReason;
#[cfg(any(target_os = "android", target_os = "ios", test))]
use crate::mobile_host::MobileStartupError;
use crate::platform::macos::{command_for_press, DesktopCommand};
use crate::platform::{CurrentPlatform, PlatformServices};
use crate::quick_dock::{self, DockTouchOutcome, EdgeSwipeAction, EdgeSwipeTracker};
use crate::recovery::{redraw_after_resume, restore_renderer, DisplayRecovery, Recovery};
use crate::session::{ShellSession, StepSummary};
use crate::ui_render::{ViewportTransform, BACKLOG_CLOSE_RECT, BACKLOG_PANEL_RECT};
use crate::ui_state::{
    BacklogPointer, ModalDecision, ModalKind, QuickSettingsClick, SAVE_EXPORT_RECT,
    SAVE_IMPORT_RECT, SAVE_RETURN_RECT,
};
#[cfg(not(target_os = "ios"))]
use crate::window_polish::{
    clamp_window_rect_to_monitors, load_embedded_platform_window_icon, MonitorBounds,
};
use crate::window_polish::{next_display_step, usable_bounds, DisplayStep};

/// Base window title matching the retail game.
const BASE_WINDOW_TITLE: &str = "妹！生活 ～単色～";

/// Whether this build targets a mobile host (`Android` or `iOS`).
pub const IS_MOBILE: bool = CurrentPlatform::IS_MOBILE;

/// Fixed 60 Hz logic frame period (`1 / 60 s`).
const LOGIC_FRAME_TIME: Duration = Duration::from_micros(16_667);

/// Wake interval used when static-scene idle throttling is engaged (~30 Hz).
const IDLE_THROTTLE_WAIT: Duration = Duration::from_millis(33);

/// Touch ripple animation duration.
const TOUCH_RIPPLE_DURATION: Duration = Duration::from_millis(280);

/// Deduplication window preventing a single Android back gesture from firing both
/// `GameActivity` `NamedKey::GoBack` and `OnBackPressedCallback` back-to-back.
const BACK_DEDUP_WINDOW: Duration = Duration::from_millis(80);

/// Returns `true` when an Android back press at `now` is outside [`BACK_DEDUP_WINDOW`]
/// from the previously handled back press, updating `last` when accepted.
#[must_use]
fn should_handle_back_press(last: &mut Option<Instant>, now: Instant) -> bool {
    if let Some(prev) = *last {
        if now.saturating_duration_since(prev) < BACK_DEDUP_WINDOW {
            return false;
        }
    }
    *last = Some(now);
    true
}

/// A fresh desktop window starts at the first display step (100%).
#[must_use]
pub fn window_size_for(monitor: Option<PhysicalSize<u32>>) -> PhysicalSize<u32> {
    let base = PhysicalSize::new(LOGICAL_W, LOGICAL_H);
    monitor
        .filter(|s| s.width > 0 && s.height > 0)
        .map_or(base, |s| {
            PhysicalSize::new(s.width.min(LOGICAL_W), s.height.min(LOGICAL_H))
        })
}

/// Host shell hotkey actions intercepted before forwarding keys to the WOLF runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellHotkey {
    ToggleQuickSettings,
    CycleWindowSize,
    CycleFpsTier,
    ToggleFpsTitle,
    ToggleFullscreen,
    AndroidBack,
    Escape,
    ToggleBacklog,
    ToggleCleanView,
}

// winit may synthesize presses on focus gain. A held key must not confirm
// a replacement modal or produce a new action after its original panel closes.
fn accept_key_press(key: PhysicalKey, synthetic: bool, repeat: bool) -> bool {
    !synthetic
        && (!repeat
            || matches!(
                key,
                PhysicalKey::Code(
                    KeyCode::ArrowUp
                        | KeyCode::ArrowDown
                        | KeyCode::ArrowLeft
                        | KeyCode::ArrowRight
                        | KeyCode::PageUp
                        | KeyCode::PageDown
                )
            ))
}

/// Classifies a key press into a host shell hotkey, or returns `None` to let
/// active overlays or the WOLF runtime handle the key.
#[must_use]
fn classify_shell_hotkey(
    code: KeyCode,
    modifiers: ModifiersState,
    repeat: bool,
    show_fps_title: bool,
    can_toggle_backlog: bool,
    can_toggle_clean_view: bool,
) -> Option<ShellHotkey> {
    if repeat {
        return None;
    }

    if code == KeyCode::Enter
        && modifiers.alt_key()
        && !modifiers.control_key()
        && !modifiers.super_key()
    {
        return Some(ShellHotkey::ToggleFullscreen);
    }

    let has_modifier = modifiers.control_key() || modifiers.alt_key() || modifiers.super_key();
    if has_modifier {
        return None;
    }

    match code {
        KeyCode::F2 => Some(ShellHotkey::ToggleQuickSettings),
        KeyCode::F4 if !IS_MOBILE => Some(ShellHotkey::CycleWindowSize),
        KeyCode::F5 => Some(ShellHotkey::CycleFpsTier),
        KeyCode::KeyW if show_fps_title => Some(ShellHotkey::CycleFpsTier),
        KeyCode::F8 => Some(ShellHotkey::ToggleFpsTitle),
        KeyCode::F11 => Some(ShellHotkey::ToggleFullscreen),
        KeyCode::BrowserBack => Some(ShellHotkey::AndroidBack),
        KeyCode::Escape => Some(ShellHotkey::Escape),
        KeyCode::KeyL if can_toggle_backlog => Some(ShellHotkey::ToggleBacklog),
        _ if is_clean_view_key(code) && can_toggle_clean_view => Some(ShellHotkey::ToggleCleanView),
        _ => None,
    }
}

/// Determines whether audio playback should be paused based on platform and
/// host lifecycle state.
///
/// On mobile (`IS_MOBILE`: Android and iOS), focus loss, surface detachment, or host
/// audio-focus / interruption / Activity pause pauses audio immediately. On desktop,
/// Alt+Tab focus loss keeps audio playing and only OS suspension or surface
/// detachment pauses playback.
#[must_use]
const fn should_pause_audio(
    is_mobile: bool,
    window_focused: bool,
    surface_attached: bool,
    app_suspended: bool,
    host_pause: bool,
) -> bool {
    if is_mobile {
        !window_focused || !surface_attached || app_suspended || host_pause
    } else {
        app_suspended || !surface_attached
    }
}

/// Deduplicates consecutive identical `WindowEvent::Resized` dimensions before
/// recording them to `flight_recorder.log`.
#[must_use]
fn should_record_resize(last: &mut Option<(u32, u32)>, width: u32, height: u32) -> bool {
    let next = (width, height);
    if *last == Some(next) {
        return false;
    }
    *last = Some(next);
    true
}

/// Gate for iOS `RedrawRequested` / `Resized` to block Metal surface mutations
/// and command-buffer submissions whenever the host bridge already signalled
/// suspension or activity pause ahead of `about_to_wait`.
#[cfg(test)]
#[must_use]
fn should_block_ios_gpu_work(
    rendering_suspended: bool,
    bridge_app_suspended: bool,
    bridge_activity_paused: bool,
) -> bool {
    crate::platform::ios::IosPlatform::should_block_gpu_work(
        rendering_suspended,
        bridge_app_suspended,
        bridge_activity_paused,
    )
}

/// Gate for `resume_ios_existing_surface` so `resumed` never clears suspension
/// prematurely while `UIApplication` still reports `activity_paused == true`.
#[cfg(any(target_os = "ios", test))]
#[must_use]
const fn should_defer_ios_resume(bridge_activity_paused: bool) -> bool {
    bridge_activity_paused
}

/// Only rebuild the iOS audio output stream on resume when audio was interrupted,
/// route changed, became noisy, or the underlying engine reported a stream error /
/// pending rebuild.
#[cfg(any(target_os = "ios", test))]
#[must_use]
const fn should_rebuild_ios_audio_on_resume(
    interruption_paused: bool,
    noisy_paused: bool,
    route_changed: bool,
    engine_needs_recovery: bool,
) -> bool {
    interruption_paused || noisy_paused || route_changed || engine_needs_recovery
}

/// Context check for mobile context-aware single-finger double-tap back.
#[must_use]
const fn allow_double_tap_back_in_context(
    touch_mode: bool,
    message_active: bool,
    transition_active: bool,
    choices_active: bool,
    on_root_title_menu: bool,
    overlay_open: bool,
    hold_skip_active: bool,
) -> bool {
    touch_mode
        && !message_active
        && !transition_active
        && !choices_active
        && !on_root_title_menu
        && !overlay_open
        && !hold_skip_active
}

/// Structured desktop event-loop failure carrying its [`ExitReason`] classification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppExitError {
    /// Machine-readable exit reason for `--exit-reason-file`.
    pub reason: crate::lifecycle::ExitReason,
    /// Human-readable error description for stderr and optional GUI dialog.
    pub message: String,
}

impl AppExitError {
    #[must_use]
    pub fn new(reason: crate::lifecycle::ExitReason, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }
}

/// Runs the interactive desktop `winit` event loop until closed or `--frames` elapses,
/// returning a structured [`AppExitError`] classification on failure.
pub fn run_windowed_detailed(opts: LaunchOptions) -> Result<(), AppExitError> {
    let mut session = ShellSession::open(&opts, false)
        .map_err(|err| AppExitError::new(ExitReason::SessionOpenError, err))?;
    let event_loop = match EventLoop::new() {
        Ok(el) => el,
        Err(err) => {
            session.shutdown_clean_with_reason("event_loop_error");
            return Err(AppExitError::new(
                ExitReason::EventLoopError,
                format!("cannot create winit event loop: {err}"),
            ));
        }
    };
    let mut app = DesktopApp::new(session);
    if let Err(err) = event_loop.run_app(&mut app) {
        app.session.shutdown_clean_with_reason("event_loop_error");
        return Err(AppExitError::new(
            ExitReason::EventLoopError,
            format!("event loop failed: {err}"),
        ));
    }
    if let Some(err) = app.exit_error {
        app.session.shutdown_clean_with_reason(err.reason.as_str());
        return Err(err);
    }
    app.session.shutdown_clean_with_reason("clean_exit");
    Ok(())
}

/// Runs the interactive desktop `winit` event loop until closed or `--frames` elapses.
pub fn run_windowed(opts: LaunchOptions) -> Result<(), String> {
    run_windowed_detailed(opts).map_err(|err| err.message)
}

#[must_use]
pub fn handle_macos_key_press(
    session: &mut ShellSession,
    key: &Key,
    modifiers: ModifiersState,
    repeat: bool,
    request_exit: impl FnOnce(),
) -> bool {
    match command_for_press(key, modifiers, repeat, &session.overlay) {
        Some(DesktopCommand::OpenSettings) => {
            session.toggle_quick_settings();
        }
        Some(DesktopCommand::Quit) => request_exit(),
        Some(DesktopCommand::Consume) => {}
        None => return false,
    }
    true
}

// AppKit's terminate: can end the process without returning from run_app.
pub fn finish_macos_exit(
    session: &mut ShellSession,
    renderer: &mut Option<Renderer>,
    error: Option<&AppExitError>,
) {
    if !session.is_shutdown() {
        if let Some(error) = error {
            session.shutdown_clean_with_reason(error.reason.as_str());
        } else {
            let _ = session.write_bench_json_if_requested();
            session.shutdown_clean_with_reason("quit_requested");
        }
    }
    if let Some(mut renderer) = renderer.take() {
        if let Err(err) = renderer.wait_idle() {
            eprintln!("[wolf-shell] macOS wait_idle failed: {err}");
        }
        renderer.detach_surface();
    }
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
fn open_mobile_session(
    opts: &LaunchOptions,
    media_pack: Option<wolf_format::media_pack::MediaPack>,
    audio_pack_source: Option<(String, Box<dyn wolf_format::media_pack::PackSource + Send>)>,
) -> Result<ShellSession, MobileStartupError> {
    let session =
        ShellSession::open_with_media_and_audio_pack(opts, false, media_pack, audio_pack_source)
            .map_err(|err| MobileStartupError::session(&err));
    // JNI can queue Back while the native thread is blocked opening the session.
    // Neither the first game frame nor a newly opened error page owns those presses.
    #[cfg(target_os = "android")]
    let _ = crate::mobile_host::lock_host_bridge().take_back_presses();
    session
}

/// Runs the interactive `winit` event loop on iOS on the main thread.
///
/// `winit` owns `UIApplicationMain` inside `EventLoop::run_app`; neither
/// `wolf_shell_ios_main` nor `main.m` may call `UIApplicationMain` beforehand.
#[cfg(target_os = "ios")]
pub fn run_ios(opts: LaunchOptions) -> Result<(), String> {
    let session = match open_mobile_session(&opts, None, None) {
        Ok(session) => session,
        Err(error) => {
            return crate::ios_entry::show_startup_error(error, opts.config_dir.as_deref())
        }
    };
    let event_loop =
        EventLoop::new().map_err(|err| format!("cannot create iOS winit event loop: {err}"))?;
    let mut app = DesktopApp::new(session);
    if let Err(err) = event_loop.run_app(&mut app) {
        app.session.shutdown_clean_with_reason("event_loop_error");
        return Err(format!("iOS event loop failed: {err}"));
    }
    if let Some(err) = app.exit_error {
        app.session.shutdown_clean_with_reason(err.reason.as_str());
        return Err(err.message);
    }
    app.session.shutdown_clean_with_reason("clean_exit");
    Ok(())
}

/// Runs the interactive `winit` event loop driven by Android `GameActivity`.
#[cfg(target_os = "android")]
pub fn run_android(
    android_app: android_activity::AndroidApp,
    opts: LaunchOptions,
) -> Result<(), String> {
    run_android_with_media_and_audio(android_app, opts, None, None)
}

/// Runs the interactive `winit` event loop driven by Android `GameActivity`
/// with an optional host-provided zero-copy [`wolf_format::media_pack::MediaPack`].
#[cfg(target_os = "android")]
pub fn run_android_with_media(
    android_app: android_activity::AndroidApp,
    opts: LaunchOptions,
    media_pack: Option<wolf_format::media_pack::MediaPack>,
) -> Result<(), String> {
    run_android_with_media_and_audio(android_app, opts, media_pack, None)
}

/// Runs the interactive `winit` event loop driven by Android `GameActivity`
/// with optional zero-copy visual [`wolf_format::media_pack::MediaPack`] and
/// audio [`wolf_format::media_pack::PackSource`].
#[cfg(target_os = "android")]
pub fn run_android_with_media_and_audio(
    android_app: android_activity::AndroidApp,
    opts: LaunchOptions,
    media_pack: Option<wolf_format::media_pack::MediaPack>,
    audio_pack_source: Option<(String, Box<dyn wolf_format::media_pack::PackSource + Send>)>,
) -> Result<(), String> {
    use winit::platform::android::EventLoopBuilderExtAndroid;

    let mut session = match open_mobile_session(&opts, media_pack, audio_pack_source) {
        Ok(session) => session,
        Err(error) => return run_android_startup_error(android_app, error),
    };
    let event_loop = match EventLoop::builder()
        .with_android_app(android_app.clone())
        .build()
    {
        Ok(el) => el,
        Err(err) => {
            session.shutdown_clean_with_reason("event_loop_error");
            return Err(format!("cannot create android winit event loop: {err}"));
        }
    };
    let mut app = DesktopApp::new(session).with_android_app(android_app);
    if let Err(err) = event_loop.run_app(&mut app) {
        app.session.shutdown_clean_with_reason("event_loop_error");
        return Err(format!("android event loop failed: {err}"));
    }
    if let Some(err) = app.exit_error {
        app.session.shutdown_clean_with_reason(err.reason.as_str());
        return Err(err.message);
    }
    app.session.shutdown_clean_with_reason("clean_exit");
    Ok(())
}

/// Runs the Android `winit` event loop with a non-blocking first-launch staging
/// progress overlay, transitioning seamlessly into the live game on the same
/// window and renderer once `worker` finishes.
#[cfg(target_os = "android")]
pub fn run_android_with_staging(
    android_app: android_activity::AndroidApp,
    opts: LaunchOptions,
    worker: crate::android_staging::StagingWorker,
) -> Result<(), String> {
    run_android_startup(
        android_app,
        AndroidStartup::Preparing {
            opts: Box::new(opts),
            worker,
            progress: Default::default(),
        },
    )
}

#[cfg(target_os = "android")]
pub(crate) fn run_android_startup_error(
    android_app: android_activity::AndroidApp,
    error: MobileStartupError,
) -> Result<(), String> {
    run_android_startup(android_app, AndroidStartup::failed(error))
}

#[cfg(target_os = "android")]
fn run_android_startup(
    android_app: android_activity::AndroidApp,
    startup: AndroidStartup,
) -> Result<(), String> {
    use winit::platform::android::EventLoopBuilderExtAndroid;

    let event_loop = EventLoop::builder()
        .with_android_app(android_app.clone())
        .build()
        .map_err(|err| format!("cannot create android winit event loop: {err}"))?;
    let mut host = AndroidHost::Staging(Box::new(AndroidStagingState {
        android_app,
        startup,
        window: None,
        renderer: None,
        next_poll: Instant::now(),
        window_focused: false,
        surface_attached: false,
        recovery: DisplayRecovery::default(),
        recovering_display: false,
    }));
    if let Err(err) = event_loop.run_app(&mut host) {
        if let AndroidHost::Running(mut app) = host {
            app.session.shutdown_clean_with_reason("event_loop_error");
        }
        return Err(format!("android staging event loop failed: {err}"));
    }
    if let AndroidHost::Running(mut app) = host {
        if let Some(err) = app.exit_error {
            app.session.shutdown_clean_with_reason(err.reason.as_str());
            return Err(err.message);
        }
        app.session.shutdown_clean_with_reason("clean_exit");
    }
    Ok(())
}

#[cfg(any(target_os = "android", test))]
enum AndroidStartup {
    Preparing {
        opts: Box<LaunchOptions>,
        worker: crate::android_staging::StagingWorker,
        progress: crate::android_staging::StagingProgress,
    },
    Failed {
        error: MobileStartupError,
        pressed: Option<u64>,
    },
}

#[cfg(any(target_os = "android", test))]
impl AndroidStartup {
    fn failed(error: MobileStartupError) -> Self {
        Self::Failed {
            error,
            pressed: None,
        }
    }

    fn poll<T>(
        &mut self,
        open: impl FnOnce(&LaunchOptions) -> Result<T, MobileStartupError>,
    ) -> Option<T> {
        let Self::Preparing {
            opts,
            worker,
            progress,
        } = self
        else {
            return None;
        };
        *progress = worker.poll();
        if progress.error.is_some() {
            *self = Self::failed(MobileStartupError::Preparation);
        } else if progress.is_ok() {
            match open(opts) {
                Ok(session) => return Some(session),
                Err(error) => *self = Self::failed(error),
            }
        }
        None
    }

    fn overlay(&self, viewport: ViewportTransform) -> crate::ui_render::UiOverlayFrame {
        match self {
            Self::Preparing { progress, .. } => {
                quick_dock::build_staging_overlay_sdf(progress, viewport)
            }
            Self::Failed { error, .. } => quick_dock::build_startup_error_sdf(*error, viewport),
        }
    }

    fn take_back(&self, bridge: &mut crate::mobile_host::MobileHostBridge) -> bool {
        // Back during copying must neither interrupt the worker nor reach the next session.
        bridge.take_back_presses() > 0 && matches!(self, Self::Failed { .. })
    }

    fn exit_key(&self, logical: &Key, physical: PhysicalKey) -> bool {
        matches!(self, Self::Failed { .. })
            && (matches!(
                logical,
                Key::Named(
                    NamedKey::BrowserBack | NamedKey::GoBack | NamedKey::Escape | NamedKey::Enter
                )
            ) || physical == PhysicalKey::Code(KeyCode::BrowserBack))
    }

    fn cancel_press(&mut self) {
        if let Self::Failed { pressed, .. } = self {
            *pressed = None;
        }
    }

    fn touch(&mut self, touch: &winit::event::Touch, viewport: ViewportTransform) -> bool {
        let Self::Failed { pressed, .. } = self else {
            return false;
        };
        let [x, y, w, h] = viewport.map_rect(quick_dock::STARTUP_EXIT_RECT);
        let inside = crate::ui_state::Rect::new(x, y, w, h)
            .contains(touch.location.x as f32, touch.location.y as f32);
        match touch.phase {
            TouchPhase::Started if pressed.is_none() && inside => *pressed = Some(touch.id),
            TouchPhase::Ended if *pressed == Some(touch.id) => {
                *pressed = None;
                return inside;
            }
            TouchPhase::Cancelled if *pressed == Some(touch.id) => *pressed = None,
            TouchPhase::Moved if *pressed == Some(touch.id) && !inside => *pressed = None,
            _ => {}
        }
        false
    }
}

#[cfg(target_os = "android")]
struct AndroidStagingState {
    android_app: android_activity::AndroidApp,
    startup: AndroidStartup,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    next_poll: Instant,
    window_focused: bool,
    surface_attached: bool,
    recovery: DisplayRecovery,
    recovering_display: bool,
}

#[cfg(target_os = "android")]
impl AndroidStagingState {
    fn recover_display(&mut self, event_loop: &ActiveEventLoop, now: Instant) -> bool {
        let Some(window) = self.window.as_ref().map(Arc::clone) else {
            return false;
        };
        self.recovering_display = true;
        let outcome = self.recovery.recover(now, || {
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.detach_surface();
                if renderer.is_device_lost()
                    || renderer.attach_surface(Arc::clone(&window)).is_err()
                {
                    self.renderer = None;
                }
            }
            if self.renderer.is_none() {
                let mut renderer = Renderer::new(Arc::clone(&window))?;
                if let Some(source) = crate::font_loader::discover_android_cjk_fallback()
                    .and_then(|path| crate::font_loader::load_font_source(&path).ok())
                {
                    let _ = renderer.set_font_source(source);
                }
                self.renderer = Some(renderer);
            }
            let renderer = self
                .renderer
                .as_mut()
                .ok_or(wolf_render::RenderError::DeviceLost)?;
            renderer.present();
            if renderer.last_present_succeeded() && !renderer.needs_surface_recreation() {
                Ok(())
            } else {
                Err(wolf_render::RenderError::DeviceLost)
            }
        });
        match outcome {
            Recovery::Restored => {
                self.recovering_display = false;
                true
            }
            Recovery::RetryAt(retry) => {
                self.next_poll = retry;
                event_loop.set_control_flow(ControlFlow::WaitUntil(retry));
                false
            }
            Recovery::Exhausted => {
                eprintln!("[wolf-shell] staging display recovery exhausted");
                event_loop.exit();
                false
            }
        }
    }
}

#[cfg(target_os = "android")]
enum AndroidHost {
    Staging(Box<AndroidStagingState>),
    Running(Box<DesktopApp>),
}

#[cfg(target_os = "android")]
impl ApplicationHandler for AndroidHost {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        match self {
            Self::Running(app) => app.resumed(event_loop),
            Self::Staging(state) => {
                if state.window.is_some() {
                    return;
                }
                let attributes = Window::default_attributes().with_title(BASE_WINDOW_TITLE);
                let win = match event_loop.create_window(attributes) {
                    Ok(win) => Arc::new(win),
                    Err(err) => {
                        eprintln!("[wolf-shell] could not create staging window: {err}");
                        event_loop.exit();
                        return;
                    }
                };
                if let Some(r) = state.renderer.as_mut() {
                    if r.is_device_lost() || r.attach_surface(Arc::clone(&win)).is_err() {
                        state.renderer = None;
                    } else {
                        r.resize(win.inner_size());
                    }
                }
                if state.renderer.is_none() {
                    let mut r = match Renderer::new(Arc::clone(&win)) {
                        Ok(r) => r,
                        Err(err) => {
                            eprintln!("[wolf-shell] staging renderer init failed: {err}");
                            event_loop.exit();
                            return;
                        }
                    };
                    if let Some(src) = crate::font_loader::discover_android_cjk_fallback()
                        .and_then(|path| crate::font_loader::load_font_source(&path).ok())
                    {
                        let _ = r.set_font_source(src);
                    }
                    state.renderer = Some(r);
                }
                let activity_paused = crate::android_entry::host_bridge()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_activity_paused();
                state.window = Some(win);
                state.surface_attached = true;
                state.window_focused = !activity_paused;
                state.next_poll = Instant::now();
            }
        }
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        match self {
            Self::Running(app) => app.suspended(event_loop),
            Self::Staging(state) => {
                if let Some(r) = state.renderer.as_mut() {
                    r.detach_surface();
                }
                state.window = None;
                state.startup.cancel_press();
                state.surface_attached = false;
                state.window_focused = false;
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        match self {
            Self::Running(app) => app.window_event(event_loop, id, event),
            Self::Staging(state) if state.window.as_ref().is_none_or(|w| w.id() != id) => {}
            Self::Staging(state) => match event {
                WindowEvent::CloseRequested => event_loop.exit(),
                WindowEvent::Focused(focused) => {
                    state.window_focused = focused;
                    if !focused {
                        state.startup.cancel_press();
                    }
                }
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed
                        && !event.repeat
                        && state
                            .startup
                            .exit_key(&event.logical_key, event.physical_key) =>
                {
                    event_loop.exit();
                }
                WindowEvent::Touch(touch) if state.surface_attached && state.window_focused => {
                    if let Some(r) = state.renderer.as_ref() {
                        if state
                            .startup
                            .touch(&touch, DesktopApp::viewport_for_renderer(r))
                        {
                            event_loop.exit();
                        }
                    }
                }
                WindowEvent::Resized(size) => {
                    state.startup.cancel_press();
                    if let Some(r) = state.renderer.as_mut() {
                        r.resize(size);
                    }
                }
                WindowEvent::RedrawRequested if state.surface_attached => {
                    if let Some(r) = state.renderer.as_mut() {
                        if !r.is_device_lost()
                            && !r.needs_surface_recreation()
                            && !state.recovering_display
                        {
                            r.present();
                            if r.last_present_succeeded() {
                                state.recovery.presented(Instant::now());
                            }
                        }
                    }
                }
                _ => {}
            },
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        match self {
            Self::Running(app) => app.about_to_wait(event_loop),
            Self::Staging(state) => {
                if state
                    .startup
                    .take_back(&mut crate::mobile_host::lock_host_bridge())
                {
                    event_loop.exit();
                    return;
                }
                let now = Instant::now();
                if state.surface_attached
                    && state.window_focused
                    && (state.recovering_display
                        || state.renderer.as_ref().is_none_or(|r| {
                            r.is_device_lost() || r.needs_surface_recreation() || !r.has_surface()
                        }))
                    && !state.recover_display(event_loop, now)
                {
                    return;
                }
                if let Some(mut session) = state.startup.poll(|opts| {
                    let (media_pack, audio_pack_source) =
                        crate::android_entry::platform::open_apk_media_and_audio(
                            &state.android_app,
                        );
                    open_mobile_session(opts, media_pack, audio_pack_source)
                }) {
                    let activity_paused = crate::android_entry::host_bridge()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_activity_paused();
                    let in_foreground =
                        state.surface_attached && state.window_focused && !activity_paused;

                    let existing_window = state.window.take();
                    let mut existing_renderer = state.renderer.take();
                    if let Some(r) = existing_renderer.as_mut() {
                        session.install_renderer_font(r);
                        if in_foreground && !r.is_device_lost() {
                            let viewport = DesktopApp::viewport_for_renderer(r);
                            let _ = session.step_and_render(r, false, viewport, None);
                        }
                    }
                    if !in_foreground {
                        session.audio_bridge.pause();
                    }
                    let mut app = DesktopApp::new_with_android_surface(
                        session,
                        state.android_app.clone(),
                        existing_window,
                        existing_renderer,
                        state.surface_attached,
                        state.window_focused && !activity_paused,
                    );
                    app.sync_safe_area_to_touch_controllers();
                    app.sync_audio_lifecycle();
                    *self = Self::Running(Box::new(app));
                    if in_foreground {
                        event_loop.set_control_flow(ControlFlow::WaitUntil(
                            Instant::now() + LOGIC_FRAME_TIME,
                        ));
                    } else {
                        event_loop.set_control_flow(ControlFlow::Wait);
                    }
                    return;
                }

                if now >= state.next_poll {
                    if state.surface_attached {
                        if let Some(r) = state.renderer.as_mut() {
                            if !r.is_device_lost() && !r.needs_surface_recreation() {
                                let viewport = DesktopApp::viewport_for_renderer(r);
                                let ui = state.startup.overlay(viewport);
                                ui.submit_to_renderer(r);
                                r.present();
                                if r.last_present_succeeded() {
                                    state.recovery.presented(now);
                                }
                            }
                        }
                    }
                    state.next_poll = now + IDLE_THROTTLE_WAIT;
                }
                event_loop.set_control_flow(ControlFlow::WaitUntil(state.next_poll));
            }
        }
    }
}

struct TouchRipple {
    pos: [f32; 2],
    started_at: Instant,
}

struct TitleFps {
    since: Instant,
    start_presented: u64,
    start_logic: u64,
    screen: u32,
    inner: u32,
}

impl TitleFps {
    fn new(now: Instant, session: &ShellSession) -> Self {
        Self {
            since: now,
            start_presented: session.presented_frames,
            start_logic: session.frame_index,
            screen: 0,
            inner: 0,
        }
    }

    fn update(&mut self, now: Instant, session: &ShellSession) -> bool {
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed < Duration::from_millis(500) {
            return false;
        }
        let rate = |frames: u64| (frames as f64 / elapsed.as_secs_f64()).round() as u32;
        self.screen = rate(session.presented_frames - self.start_presented);
        self.inner = rate(session.frame_index - self.start_logic);
        self.since = now;
        self.start_presented = session.presented_frames;
        self.start_logic = session.frame_index;
        true
    }
}

struct DesktopApp {
    session: ShellSession,
    #[cfg(target_os = "android")]
    android_app: Option<android_activity::AndroidApp>,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    next_frame: Instant,
    pending_display_rect: Option<WindowRect>,
    next_wake: Instant,
    next_render: Instant,
    pacing_epoch: Instant,
    applied_frame_rate_generation: u64,
    frames_since_render: u64,
    window_focused: bool,
    surface_attached: bool,
    app_suspended: bool,
    rendering_suspended: bool,
    modifiers: ModifiersState,
    exit_error: Option<AppExitError>,
    first_frame_recorded: bool,
    last_recorded_resize: Option<(u32, u32)>,
    recovery: DisplayRecovery,
    recovering_display: bool,
    pending_focus_restore: bool,
    last_cursor: [i32; 2],
    had_input_since_step: bool,
    last_idle_throttled: bool,
    wheel_pixel_accum: f64,
    touch_ripple: Option<TouchRipple>,
    touch_target: TouchTarget,
    touch_modal_focus: Option<(TouchTarget, usize)>,
    edge_swipe: EdgeSwipeTracker,
    held_confirm_keys: Vec<KeyCode>,
    left_mouse_held: bool,
    wake_key: Option<KeyCode>,
    wake_button: Option<MouseButton>,
    wake_touches: Vec<(u64, Instant)>,
    gamepad_poller: Option<NativeGamepadPoller>,
    gamepad_router: GamepadRouter,
    title_fps: TitleFps,
    pace_spin_lead: Duration,
    _timer_guard: HighResTimerGuard,
    last_back_handled_at: Option<Instant>,
}

impl DesktopApp {
    fn new(session: ShellSession) -> Self {
        let now = Instant::now();
        let gamepad_poller = session
            .opts
            .input_mode
            .accepts_gamepad()
            .then(NativeGamepadPoller::new);
        Self {
            title_fps: TitleFps::new(now, &session),
            session,
            #[cfg(target_os = "android")]
            android_app: None,
            window: None,
            renderer: None,
            next_frame: now,
            pending_display_rect: None,
            next_wake: now,
            next_render: now,
            pacing_epoch: now,
            applied_frame_rate_generation: u64::MAX,
            frames_since_render: 0,
            window_focused: false,
            surface_attached: false,
            app_suspended: false,
            rendering_suspended: false,
            modifiers: ModifiersState::empty(),
            exit_error: None,
            first_frame_recorded: false,
            last_recorded_resize: None,
            recovery: DisplayRecovery::default(),
            recovering_display: false,
            pending_focus_restore: true,
            last_cursor: [-1, -1],
            had_input_since_step: false,
            last_idle_throttled: false,
            wheel_pixel_accum: 0.0,
            touch_ripple: None,
            touch_target: TouchTarget::Game,
            touch_modal_focus: None,
            edge_swipe: EdgeSwipeTracker::new(),
            held_confirm_keys: Vec::new(),
            left_mouse_held: false,
            wake_key: None,
            wake_button: None,
            wake_touches: Vec::new(),
            gamepad_poller,
            gamepad_router: GamepadRouter::new(),
            pace_spin_lead: pace_spin_duration_from_env(),
            _timer_guard: HighResTimerGuard::new(),
            last_back_handled_at: None,
        }
    }

    #[cfg(target_os = "android")]
    fn with_android_app(mut self, android_app: android_activity::AndroidApp) -> Self {
        self.android_app = Some(android_app);
        self
    }

    #[cfg(target_os = "android")]
    fn new_with_android_surface(
        session: ShellSession,
        android_app: android_activity::AndroidApp,
        window: Option<Arc<Window>>,
        renderer: Option<Renderer>,
        surface_attached: bool,
        window_focused: bool,
    ) -> Self {
        let mut app = Self::new(session).with_android_app(android_app);
        app.window = window;
        app.renderer = renderer;
        app.surface_attached = surface_attached;
        app.window_focused = window_focused;
        app.next_frame = Instant::now() + LOGIC_FRAME_TIME;
        app.next_wake = app.next_frame;
        app.next_render = app.next_frame;
        app
    }

    fn record_first_frame_if_needed(&mut self) {
        if !self.first_frame_recorded {
            self.first_frame_recorded = true;
            crate::lifecycle::set_stage("first_frame_done");
            self.session.flight.record("first_frame_done");
        }
    }

    fn owner_hwnd(&self) -> Option<isize> {
        #[cfg(target_os = "windows")]
        {
            use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let window = self.window.as_ref()?;
            let handle = window.window_handle().ok()?;
            match handle.as_raw() {
                RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
                _ => None,
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    }

    /// Unified audio lifecycle state machine combining window focus, surface attachment,
    /// and (on Android) Activity lifecycle, audio focus, and becoming-noisy state.
    fn sync_audio_lifecycle(&mut self) {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        let (host_pause, host_ducked) = {
            let bridge = crate::mobile_host::lock_host_bridge();
            (bridge.should_pause_audio(), bridge.is_audio_focus_ducked())
        };
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let (host_pause, host_ducked) = (false, false);

        let should_pause = should_pause_audio(
            IS_MOBILE,
            self.window_focused,
            self.surface_attached,
            self.app_suspended
                || self.rendering_suspended
                || self.recovering_display
                || self.pending_focus_restore,
            host_pause,
        );
        if should_pause {
            self.session.audio_bridge.pause();
        } else {
            self.session.audio_bridge.resume();
        }
        self.session
            .audio_bridge
            .set_ducked(!should_pause && host_ducked);
    }

    /// On mobile, clears a becoming-noisy / non-resume interruption pause when the
    /// user taps or interacts in the foreground, then re-syncs unified audio state.
    fn maybe_resume_audio_after_noisy_input(&mut self) {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            if !self.window_focused || !self.surface_attached || self.app_suspended {
                return;
            }
            let resumed = {
                let mut bridge = crate::mobile_host::lock_host_bridge();
                let noisy_cleared =
                    bridge.is_audio_noisy_paused() && bridge.request_resume_after_noisy();
                let interruption_cleared = bridge.request_resume_after_interruption();
                noisy_cleared || interruption_cleared
            };
            if resumed {
                self.sync_audio_lifecycle();
            }
        }
    }

    /// iOS foreground resume path reusing the existing window and `CAMetalLayer`
    /// surface: reconfigure surface, replay ProMotion target fps, restore audio.
    #[cfg(target_os = "ios")]
    fn resume_ios_existing_surface(&mut self, event_loop: &ActiveEventLoop) {
        let activity_paused = crate::mobile_host::lock_host_bridge().is_activity_paused();
        if should_defer_ios_resume(activity_paused) {
            self.session
                .flight
                .record("ios resume_deferred activity_paused");
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }
        crate::mobile_host::lock_host_bridge().set_app_suspended(false);
        self.app_suspended = false;
        self.rendering_suspended = false;
        self.surface_attached = true;
        self.window_focused = true;
        self.modifiers = ModifiersState::empty();

        let now = Instant::now();
        if let Some(window) = self.window.as_ref() {
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.resize(window_surface_size(window));
            }
        }
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.reconfigure_surface();
        }
        crate::ios_display::set_ios_display_link_paused(false);
        self.update_ios_refresh_modes();
        let replay_fps = crate::ios_display::last_ios_target_fps();
        crate::ios_display::apply_ios_target_fps(replay_fps);
        self.applied_frame_rate_generation = self.session.target_fps_generation();

        let should_rebuild_audio = {
            let mut bridge = crate::mobile_host::lock_host_bridge();
            let engine_needs_recovery = self
                .session
                .audio_bridge
                .engine()
                .is_some_and(|e| e.needs_recovery());
            should_rebuild_ios_audio_on_resume(
                bridge.is_audio_interruption_paused(),
                bridge.is_audio_noisy_paused(),
                bridge.take_audio_route_needs_restart(),
                engine_needs_recovery,
            )
        };
        if should_rebuild_audio {
            self.session.audio_bridge.request_stream_rebuild();
        }
        self.pending_focus_restore = true;
        self.recover_display(event_loop, now);
        if self.recovering_display || event_loop.exiting() {
            return;
        }
        self.sync_safe_area_to_touch_controllers();
        self.refresh_window_title();

        self.next_frame = now;
        self.next_wake = now;
        self.next_render = now;
        self.session
            .flight
            .record("ios resumed surface_reconfigured");
        event_loop.set_control_flow(ControlFlow::WaitUntil(now + LOGIC_FRAME_TIME));
    }

    /// Enters iOS background/inactive GPU suspension: pauses audio, persists dirty
    /// settings and `frontend.cfg`, drains Metal command buffers via `wait_idle`,
    /// and blocks all command submission while keeping the surface attached.
    #[cfg(target_os = "ios")]
    fn enter_ios_rendering_suspension(&mut self) {
        if self.rendering_suspended {
            return;
        }
        self.rendering_suspended = true;
        self.reset_window_input();
        crate::ios_display::set_ios_display_link_paused(true);
        self.session.persist_dirty_settings();
        self.session.audio_bridge.pause();
        match self.renderer.as_ref().map(Renderer::wait_idle) {
            Some(Err(err)) => {
                self.session
                    .flight
                    .record(&format!("ios wait_idle_err {err}"));
            }
            _ => {
                self.session
                    .flight
                    .record("ios rendering_suspended wait_idle");
            }
        }
    }

    /// iOS host-signal and picker queue pump. Returns `true` when suspended and the
    /// caller must skip all rendering and logic ticks for this wake.
    #[cfg(target_os = "ios")]
    fn poll_ios_host_bridge(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if let Some(action) = self.session.take_pending_saf_action() {
            let res = match &action {
                crate::session::PendingSafAction::Import => {
                    crate::ios_entry::present_import_picker()
                }
                crate::session::PendingSafAction::Export {
                    suggested_name,
                    staged_path,
                } => crate::ios_entry::present_export_picker(staged_path, suggested_name),
            };
            if let Err(err) = res {
                if let crate::session::PendingSafAction::Export { staged_path, .. } = &action {
                    let _ = std::fs::remove_file(staged_path);
                }
                self.session
                    .update_release_guard(self.any_confirm_or_left_held());
                self.session
                    .overlay
                    .show_toast(format!("无法打开系统文件管理器：{err}"), 3.5);
            }
        }

        let (
            bridge_app_suspended,
            bridge_activity_paused,
            safe_insets,
            trim_level,
            memory_warning,
            route_restart,
            noisy_notice,
            picker_outcomes,
        ) = {
            let mut bridge = crate::mobile_host::lock_host_bridge();
            (
                bridge.is_app_suspended(),
                bridge.is_activity_paused(),
                bridge.safe_area_insets(),
                bridge.take_trim_memory_level(),
                bridge.take_memory_warning(),
                bridge.take_audio_route_needs_restart(),
                bridge.take_noisy_pause_notice(),
                bridge.take_mobile_picker_outcomes(),
            )
        };

        self.session.set_safe_area_insets(safe_insets);
        self.sync_safe_area_to_touch_controllers();

        if trim_level.is_some() || memory_warning {
            self.session.trim_memory_caches();
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.trim_text_atlas();
            }
            self.session.flight.record("ios memory_warning_trim");
        }
        if route_restart {
            self.session.audio_bridge.request_stream_rebuild();
        }
        if noisy_notice {
            self.session
                .overlay
                .show_toast("音频输出已断开，已暂停声音；点击屏幕恢复播放", 4.0);
            self.had_input_since_step = true;
        }
        for outcome in picker_outcomes {
            match outcome {
                crate::mobile_host::MobilePickerOutcome::Import(res) => {
                    self.session.handle_saf_import_result(res);
                }
                crate::mobile_host::MobilePickerOutcome::Export(res) => {
                    self.session.handle_saf_export_result(res);
                }
            }
            self.had_input_since_step = true;
        }

        self.sync_audio_lifecycle();

        let host_bg = self.app_suspended || bridge_app_suspended || bridge_activity_paused;
        if host_bg {
            self.enter_ios_rendering_suspension();
            event_loop.set_control_flow(ControlFlow::Wait);
            return true;
        }

        if self.rendering_suspended {
            self.resume_ios_existing_surface(event_loop);
        }
        self.rendering_suspended
    }

    /// Synchronizes display-cutout safe-area insets to both left-edge swipe recognition
    /// and the right-edge quick dock using the current renderer viewport transform.
    fn sync_safe_area_to_touch_controllers(&mut self) {
        let Some(renderer) = self.renderer.as_ref() else {
            return;
        };
        let viewport = Self::viewport_for_renderer(renderer);
        let logical_insets =
            quick_dock::safe_area_insets_logical(self.session.safe_area_insets(), viewport);
        self.edge_swipe.set_left_inset_logical(logical_insets[0]);
        self.session
            .quick_dock
            .set_safe_area_insets_logical(logical_insets);
    }

    fn display_needs_repair(&self) -> bool {
        self.recovering_display
            || self.renderer.as_ref().is_none_or(|r| {
                r.is_device_lost() || r.needs_surface_recreation() || !r.has_surface()
            })
            || self.session.render_bridge.needs_renderer_rebuild()
    }

    fn recover_display(&mut self, event_loop: &ActiveEventLoop, now: Instant) {
        let Some(window) = self.window.as_ref().map(Arc::clone) else {
            return;
        };
        if !self.recovering_display {
            self.recovering_display = true;
            self.reset_window_input();
            self.sync_audio_lifecycle();
        }
        let outcome = self.recovery.recover(now, || {
            let result = restore_renderer(
                &mut self.session,
                &mut self.renderer,
                |r| r.attach_surface(Arc::clone(&window)),
                || Renderer::new(Arc::clone(&window)),
            )
            .and_then(|()| {
                let renderer = self
                    .renderer
                    .as_mut()
                    .ok_or(wolf_render::RenderError::DeviceLost)?;
                redraw_after_resume(&mut self.session, renderer)
            });
            if result.is_err() {
                self.session.flight.record("renderer restore_failed");
            }
            result
        });
        match outcome {
            Recovery::Restored => {
                self.recovering_display = false;
                self.sync_safe_area_to_touch_controllers();
                self.sync_target_fps_application(true);
                self.finish_focus_restore();
                self.sync_audio_lifecycle();
                self.session.flight.record("renderer display_restored");
                self.last_idle_throttled = false;
                self.next_frame = Instant::now() + LOGIC_FRAME_TIME;
                self.next_render = self.next_frame;
                self.next_wake = self.next_frame;
                event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_wake));
            }
            Recovery::RetryAt(retry) => {
                event_loop.set_control_flow(ControlFlow::WaitUntil(retry));
            }
            Recovery::Exhausted => {
                let attempts = self.recovery.attempts();
                let message = format!("display recovery exhausted after {attempts} attempts");
                eprintln!("[wolf-shell] {message}");
                self.session.flight.record(&message);
                self.exit_error = Some(AppExitError::new(ExitReason::DeviceLostExhausted, message));
                self.record_current_window_rect();
                self.session
                    .shutdown_clean_with_reason("device_lost_exhausted");
                event_loop.exit();
            }
        }
    }

    fn finish_focus_restore(&mut self) {
        if self.pending_focus_restore
            && self.window_focused
            && self.surface_attached
            && !self.app_suspended
            && !self.rendering_suspended
            && !self.display_needs_repair()
        {
            self.session.on_focus_gained_deferred_audio();
            self.pending_focus_restore = false;
        }
    }

    fn is_confirm_key(&self, code: KeyCode) -> bool {
        if matches!(
            code,
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space | KeyCode::KeyZ
        ) {
            return true;
        }
        let key_config = self.session.game.live_settings().key_config;
        (keycode_to_wolf_bit(code, &key_config) & wolf_game::key::OK) != 0
    }

    fn any_confirm_or_left_held(&self) -> bool {
        self.left_mouse_held
            || !self.held_confirm_keys.is_empty()
            || self.gamepad_router.confirm_or_left_held()
    }

    fn render_stride(&self) -> u64 {
        u64::from(self.session.fps_power_saving_stride.max(1))
    }

    fn render_interval(&self) -> Duration {
        render_interval_for_fps(self.session.effective_target_fps)
    }

    /// Applies presentation FPS changes to platform display-rate bridges and resets
    /// the render deadline. Called once per `about_to_wait` and on surface rebuild.
    fn sync_target_fps_application(&mut self, force: bool) {
        let generation = self.session.target_fps_generation();
        if !force && self.applied_frame_rate_generation == generation {
            return;
        }
        self.applied_frame_rate_generation = generation;
        self.next_render = Instant::now();
        self.title_fps = TitleFps::new(self.next_render, &self.session);
        if self.session.config.show_fps_title {
            self.refresh_window_title();
        }

        #[cfg(target_os = "android")]
        {
            let fps = self.session.effective_target_fps;
            if let Some(app) = self.android_app.as_ref() {
                if let Err(err) = crate::android_entry::apply_android_target_fps(app, fps) {
                    eprintln!("[wolf-shell] applyTargetFrameRate failed: {err}");
                }
            } else {
                CurrentPlatform::on_target_fps_changed(fps);
            }
        }
        #[cfg(target_os = "ios")]
        {
            CurrentPlatform::on_target_fps_changed(self.session.effective_target_fps);
        }
    }

    /// Probes the monitor hosting the window for `video_modes()` refresh rates and
    /// updates `session.target_fps_tiers`, clamping effective FPS without losing
    /// the saved `target_fps` preference.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn update_desktop_monitor_modes(&mut self) {
        let rates: Vec<f32> = self
            .window
            .as_ref()
            .and_then(|w| w.current_monitor())
            .map(|monitor| {
                let mut hz: Vec<f32> = monitor
                    .video_modes()
                    .map(|mode| mode.refresh_rate_millihertz() as f32 / 1000.0)
                    .filter(|r| r.is_finite() && *r > 0.0)
                    .collect();
                if hz.is_empty() {
                    if let Some(mhz) = monitor.refresh_rate_millihertz() {
                        hz.push(mhz as f32 / 1000.0);
                    }
                }
                hz
            })
            .unwrap_or_default();
        let tiers = available_fps_tiers(RefreshPlatform::Desktop, &rates);
        self.session.set_available_fps_tiers(tiers);
    }

    #[cfg(target_os = "android")]
    fn sync_android_refresh_modes(&mut self) {
        let rates = crate::android_entry::supported_refresh_rates_hz();
        let tiers = available_fps_tiers(RefreshPlatform::Android, &rates);
        self.session.set_available_fps_tiers(tiers);
    }

    #[cfg(target_os = "ios")]
    fn update_ios_refresh_modes(&mut self) {
        let max_hz = crate::ios_display::query_ios_max_refresh_hz();
        let tiers = available_fps_tiers(RefreshPlatform::Ios, &[max_hz]);
        self.session.set_available_fps_tiers(tiers);
    }

    fn render_tick_frame(
        &mut self,
        event_loop: &ActiveEventLoop,
        now: Instant,
        had_input: bool,
        ripple: Option<([f32; 2], f32)>,
    ) -> StepSummary {
        if self.rendering_suspended {
            return self.session.step_logic_only(had_input);
        }
        let renderer_ready = !self.display_needs_repair();
        if event_loop.exiting() || self.session.is_shutdown() {
            return self.session.step_logic_only(had_input);
        }
        if renderer_ready {
            if let Some(mut renderer) = self.renderer.take() {
                let viewport = Self::viewport_for_renderer(&renderer);
                let summary =
                    self.session
                        .step_and_render(&mut renderer, had_input, viewport, ripple);
                if !summary.device_lost && renderer.last_present_succeeded() {
                    self.recovery.presented(now);
                    self.frames_since_render = 0;
                    self.record_first_frame_if_needed();
                }
                self.renderer = Some(renderer);
                return summary;
            }
        }
        self.session.step_logic_only(had_input)
    }

    fn render_only_frame(
        &mut self,
        event_loop: &ActiveEventLoop,
        now: Instant,
        ripple: Option<([f32; 2], f32)>,
    ) -> Option<StepSummary> {
        if self.rendering_suspended {
            return None;
        }
        let renderer_ready = !self.display_needs_repair();
        if !renderer_ready || event_loop.exiting() || self.session.is_shutdown() {
            return None;
        }
        let mut renderer = self.renderer.take()?;
        let viewport = Self::viewport_for_renderer(&renderer);
        let summary = self.session.render_only(&mut renderer, viewport, ripple);
        if !summary.device_lost && renderer.last_present_succeeded() {
            self.recovery.presented(now);
            self.frames_since_render = 0;
            self.record_first_frame_if_needed();
        }
        self.renderer = Some(renderer);
        Some(summary)
    }

    fn current_ripple(&mut self, now: Instant) -> Option<([f32; 2], f32)> {
        let ripple = self.touch_ripple.as_ref()?;
        let elapsed = now.saturating_duration_since(ripple.started_at);
        if elapsed >= TOUCH_RIPPLE_DURATION {
            self.touch_ripple = None;
            return None;
        }
        let progress = elapsed.as_secs_f32() / TOUCH_RIPPLE_DURATION.as_secs_f32();
        Some((ripple.pos, progress.clamp(0.0, 0.999)))
    }

    fn record_current_window_rect(&mut self) {
        if !CurrentPlatform::persists_window_rect() || self.session.opts.window_size.is_some() {
            return;
        }
        let Some(window) = self.window.as_ref() else {
            return;
        };
        if window.fullscreen().is_some() {
            return;
        }
        let minimized = window.is_minimized().unwrap_or(false);
        let maximized = window.is_maximized();
        if minimized || maximized {
            return;
        }
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        let pos = window
            .outer_position()
            .unwrap_or(PhysicalPosition::new(0, 0));
        self.session.config.record_window_rect(
            WindowRect {
                x: pos.x,
                y: pos.y,
                width: size.width,
                height: size.height,
            },
            minimized,
            maximized,
        );
    }

    fn window_title_text(&self) -> String {
        if !self.session.config.show_fps_title {
            return format!("{BASE_WINDOW_TITLE}    F4:Change Display / F8:Change Info");
        }
        let target = self.session.effective_target_fps;
        let spec = match target {
            15 => "Low Spec/Rough",
            30 => "Med Spec/Normal",
            _ => "High Spec/Smooth",
        };
        format!(
            "[ScreenFPS{}/InnerFPS{}] [{spec}(Change w/ F5)] [{target} FPS]  F8:Change Info",
            self.title_fps.screen, self.title_fps.inner
        )
    }

    fn refresh_window_title(&self) {
        if let Some(window) = &self.window {
            window.set_title(&self.window_title_text());
        }
    }

    fn viewport_for_renderer(renderer: &Renderer) -> ViewportTransform {
        let size = renderer.size();
        ViewportTransform::from_surface_and_mode([size.width, size.height], renderer.scale_mode())
    }

    fn handle_system_back(&mut self, now: Instant) {
        if should_handle_back_press(&mut self.last_back_handled_at, now) {
            self.session.handle_android_back();
            self.had_input_since_step = true;
        }
    }

    fn restore_hidden_ui(&mut self) -> bool {
        if !self.session.restore_clean_view() {
            return false;
        }
        self.gamepad_router.cursor_mut().hide();
        self.wheel_pixel_accum = 0.0;
        self.edge_swipe.reset();
        self.touch_ripple = None;
        true
    }

    fn handle_key_press(
        &mut self,
        exit: &dyn Fn(),
        code: KeyCode,
        repeat: bool,
        modifiers: ModifiersState,
    ) {
        if self.wake_key == Some(code) {
            return;
        }
        if repeat
            && matches!(
                self.session.overlay.modal.as_ref().map(|m| &m.kind),
                Some(ModalKind::ConfirmReturnToTitle)
            )
        {
            return;
        }
        // Non-repeating shell hotkeys (guarded by modifier state).
        let can_toggle_backlog =
            self.session.overlay.modal.is_none() && !self.session.overlay.quick_settings.open;
        let hotkey = classify_shell_hotkey(
            code,
            modifiers,
            repeat,
            self.session.config.show_fps_title,
            can_toggle_backlog,
            is_clean_view_key(code) && self.session.can_hide_ui(),
        );
        if self.session.overlay.clean_view
            && !matches!(
                hotkey,
                Some(
                    ShellHotkey::ToggleFullscreen
                        | ShellHotkey::CycleWindowSize
                        | ShellHotkey::CycleFpsTier
                        | ShellHotkey::ToggleFpsTitle
                )
            )
        {
            if !repeat && self.restore_hidden_ui() {
                self.wake_key = Some(code);
            }
            return;
        }
        if let Some(hotkey) = hotkey {
            match hotkey {
                ShellHotkey::ToggleQuickSettings => {
                    self.session.toggle_quick_settings();
                }
                ShellHotkey::CycleWindowSize => self.cycle_window_size(),
                ShellHotkey::CycleFpsTier => {
                    self.session.cycle_fps_tier();
                }
                ShellHotkey::ToggleFpsTitle => {
                    self.session.config.show_fps_title = !self.session.config.show_fps_title;
                    self.session.overlay.show_fps_title = self.session.config.show_fps_title;
                    self.session.save_config_best_effort();
                    self.refresh_window_title();
                    let label = if self.session.config.show_fps_title {
                        "标题栏 FPS 显示：开启"
                    } else {
                        "标题栏 FPS 显示：关闭"
                    };
                    self.session.overlay.show_toast(label, 1.5);
                }
                ShellHotkey::ToggleFullscreen => {
                    self.toggle_fullscreen();
                }
                ShellHotkey::AndroidBack => self.handle_system_back(Instant::now()),
                ShellHotkey::Escape => {
                    if self.session.opts.touch_mode {
                        self.handle_system_back(Instant::now());
                    } else {
                        self.session.handle_escape();
                    }
                }
                ShellHotkey::ToggleBacklog => {
                    self.session.toggle_backlog();
                }
                ShellHotkey::ToggleCleanView => {
                    self.session.toggle_clean_view();
                }
            }
            return;
        }

        if self.session.overlay.any_blocking_overlay() {
            self.shell_input(exit).handle_overlay_key(code);
            return;
        }
        if !repeat && self.is_confirm_key(code) && self.session.try_intercept_save_confirm() {
            return;
        }

        if !repeat || self.session.input.key_held(code) {
            self.session.input.latch_key_press(code);
        }
    }

    fn handle_key_release(&mut self, code: KeyCode) {
        if self.wake_key == Some(code) {
            self.wake_key = None;
        }
        self.held_confirm_keys.retain(|&held| held != code);
        self.session.input.release_key(code);
        self.session
            .update_release_guard(self.any_confirm_or_left_held());
    }

    fn shell_input<'a>(&'a mut self, exit: &'a dyn Fn()) -> ShellInput<'a> {
        ShellInput {
            owner_hwnd: self.owner_hwnd(),
            session: &mut self.session,
            renderer: self.renderer.as_mut(),
            exit,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TouchTarget {
    Game,
    Settings,
    Backlog,
    Modal(std::mem::Discriminant<ModalKind>),
}

impl TouchTarget {
    #[must_use]
    pub fn current(session: &ShellSession) -> Self {
        if let Some(modal) = session.overlay.modal.as_ref() {
            Self::Modal(std::mem::discriminant(&modal.kind))
        } else if session.overlay.quick_settings.open {
            Self::Settings
        } else if session.overlay.backlog.open {
            Self::Backlog
        } else {
            Self::Game
        }
    }
}

/// Shared overlay and pointer dispatch for window events and controller snapshots.
pub struct ShellInput<'a> {
    pub session: &'a mut ShellSession,
    pub renderer: Option<&'a mut Renderer>,
    pub owner_hwnd: Option<isize>,
    pub exit: &'a dyn Fn(),
}

impl ShellInput<'_> {
    pub(crate) fn handle_overlay_key(&mut self, code: KeyCode) {
        // Route navigation keys to the active blocking overlay (modal > quick settings > backlog).
        if let Some(modal) = self.session.overlay.modal.as_mut() {
            match code {
                KeyCode::ArrowUp | KeyCode::ArrowDown => {
                    let step = if code == KeyCode::ArrowUp { -1 } else { 1 };
                    if matches!(modal.kind, ModalKind::SelectSavImportTarget { .. }) {
                        modal.cycle_import_target(step);
                    } else if modal.button_count() > 2 {
                        modal.move_selection(step);
                    }
                }
                KeyCode::ArrowLeft | KeyCode::KeyA => modal.move_selection(-1),
                KeyCode::ArrowRight | KeyCode::KeyD | KeyCode::Tab => modal.move_selection(1),
                KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space | KeyCode::KeyZ => {
                    let decision = modal.confirm_selected();
                    if self.session.handle_modal_decision(decision) {
                        (self.exit)();
                    }
                }
                KeyCode::KeyX | KeyCode::Backspace
                    if self.session.handle_modal_decision(ModalDecision::Cancel) =>
                {
                    (self.exit)();
                }
                _ => {}
            }
            return;
        }

        if self.session.overlay.quick_settings.open {
            match code {
                KeyCode::ArrowUp => self.session.overlay.quick_settings.move_cursor(-1),
                KeyCode::ArrowDown | KeyCode::Tab => {
                    self.session.overlay.quick_settings.move_cursor(1)
                }
                KeyCode::ArrowLeft => {
                    if let Some(change) = self.session.overlay.quick_settings.step_current(-1) {
                        self.session
                            .apply_quick_settings_change(change, self.renderer.as_deref_mut());
                    }
                }
                KeyCode::ArrowRight => {
                    if let Some(change) = self.session.overlay.quick_settings.step_current(1) {
                        self.session
                            .apply_quick_settings_change(change, self.renderer.as_deref_mut());
                    }
                }
                KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space | KeyCode::KeyZ => {
                    if let Some(change) = self.session.overlay.quick_settings.activate_current() {
                        self.session
                            .apply_quick_settings_change(change, self.renderer.as_deref_mut());
                    }
                }
                KeyCode::KeyX | KeyCode::Backspace => {
                    self.session.overlay.quick_settings.close();
                }
                _ => {}
            }
            self.session.drain_quick_settings_pending_toast();
            return;
        }

        if self.session.overlay.backlog.open {
            match code {
                KeyCode::ArrowUp => self.session.overlay.backlog.scroll_lines(-1),
                KeyCode::ArrowDown => self.session.overlay.backlog.scroll_lines(1),
                KeyCode::PageUp => self.session.overlay.backlog.page_up(),
                KeyCode::PageDown => self.session.overlay.backlog.page_down(),
                KeyCode::Home => self.session.overlay.backlog.scroll_to_top(),
                KeyCode::End => self.session.overlay.backlog.scroll_to_bottom(),
                KeyCode::KeyX | KeyCode::Backspace => self.session.overlay.backlog.close(),
                _ => {}
            }
        }
    }
}

impl DesktopApp {
    fn cycle_window_size(&mut self) {
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let fullscreen = window.fullscreen().is_some();
        let work = window
            .current_monitor()
            .or_else(|| window.primary_monitor())
            .as_ref()
            .map(usable_bounds)
            .unwrap_or(crate::window_polish::MonitorBounds {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            });
        match next_display_step(fullscreen, window.inner_size(), work) {
            DisplayStep::Fullscreen => self.toggle_fullscreen(),
            DisplayStep::Windowed(rect) => {
                if fullscreen {
                    self.toggle_fullscreen();
                }
                self.pending_display_rect = Some(rect);
                self.apply_pending_display_rect();
            }
        }
    }

    fn apply_pending_display_rect(&mut self) {
        let (Some(rect), Some(window)) = (self.pending_display_rect, self.window.as_ref()) else {
            return;
        };
        // Some window managers restore the previous placement asynchronously.
        if window.fullscreen().is_some() {
            return;
        }
        self.pending_display_rect = None;
        if window.is_maximized() {
            window.set_maximized(false);
        }
        let _ = window.request_inner_size(PhysicalSize::new(rect.width, rect.height));
        window.set_outer_position(PhysicalPosition::new(rect.x, rect.y));
        window.request_redraw();
    }

    fn toggle_fullscreen(&mut self) {
        self.pending_display_rect = None;
        let Some(window) = self.window.clone() else {
            return;
        };
        let entering = window.fullscreen().is_none();
        if entering {
            self.record_current_window_rect();
        }
        self.session.set_fullscreen_config(entering);
        window.set_fullscreen(entering.then_some(Fullscreen::Borderless(None)));
    }

    fn update_pointer_hover(&mut self, lx: f32, ly: f32) -> bool {
        let [lx, ly] = panel_point(&self.session, lx, ly);
        if let Some(modal) = self.session.overlay.modal.as_mut() {
            modal.on_mouse_move(lx, ly);
            let rt_changed = self.session.set_save_return_hovered(false);
            let st_changed = self.session.set_save_transfer_hover(false, false);
            return rt_changed || st_changed;
        }
        if self.session.overlay.quick_settings.open {
            self.session.overlay.quick_settings.on_mouse_move(lx, ly);
            let rt_changed = self.session.set_save_return_hovered(false);
            let st_changed = self.session.set_save_transfer_hover(false, false);
            return rt_changed || st_changed;
        }
        let rt_changed = self
            .session
            .set_save_return_hovered(SAVE_RETURN_RECT.contains(lx, ly));
        let st_changed = self.session.set_save_transfer_hover(
            SAVE_EXPORT_RECT.contains(lx, ly),
            SAVE_IMPORT_RECT.contains(lx, ly),
        );
        rt_changed || st_changed
    }

    fn poll_gamepad_tick(&mut self, event_loop: &ActiveEventLoop, now: Instant) -> bool {
        let owner_hwnd = self.owner_hwnd();
        let Some(poller) = self.gamepad_poller.as_mut() else {
            return false;
        };
        let cursor = self.gamepad_router.cursor();
        let previous = cursor.is_visible().then(|| cursor.position());
        let active = self.gamepad_router.tick(
            &mut ShellInput {
                session: &mut self.session,
                renderer: self.renderer.as_mut(),
                owner_hwnd,
                exit: &|| event_loop.exit(),
            },
            poller,
            self.window_focused,
            self.left_mouse_held || !self.held_confirm_keys.is_empty(),
            now,
        );
        let cursor = self.gamepad_router.cursor();
        if cursor.is_visible() && previous != Some(cursor.position()) {
            let [x, y] = cursor.position();
            self.update_pointer_hover(x, y);
        }
        active
    }

    fn reset_window_input(&mut self) {
        self.session.discard_pending_input();
        self.modifiers = ModifiersState::empty();
        self.held_confirm_keys.clear();
        self.left_mouse_held = false;
        self.wake_key = None;
        self.wake_button = None;
        self.wake_touches.clear();
        self.wheel_pixel_accum = 0.0;
        self.last_cursor = [-1, -1];
        self.touch_ripple = None;
        self.touch_modal_focus = None;
        self.edge_swipe.reset();
        self.gamepad_router.clear_session(&mut self.session);
        self.session.quick_dock.reset_input();
        self.session.update_release_guard(false);
        self.session.set_save_return_hovered(false);
        self.session.set_save_transfer_hover(false, false);
        self.session.overlay.quick_settings.clear_hover();
        self.session.overlay.backlog.reset_input();
        if let Some(modal) = self.session.overlay.modal.as_mut() {
            modal.hover_button = None;
        }
        self.session.input.clear_on_focus_loss();
        self.session.input.set_mouse_pos(self.last_cursor);
    }

    fn handle_edge_swipe(&mut self, touch_id: u64, action: EdgeSwipeAction) {
        match action {
            EdgeSwipeAction::None => return,
            EdgeSwipeAction::OpenStatusSidebar => {
                let _ = self.session.game.open_side_panel(0);
                self.session.input.set_mouse_pos([20, 120]);
            }
            EdgeSwipeAction::OpenItemSidebar => {
                let _ = self.session.game.open_side_panel(1);
                self.session.input.set_mouse_pos([20, 320]);
            }
            EdgeSwipeAction::CloseSidebar => {
                let _ = self.session.game.close_side_panels();
                self.session.input.set_mouse_pos([512, 288]);
            }
        }
        self.edge_swipe.reset();
        self.session.input.on_touch_cancel(touch_id);
        self.session.input.clear_double_tap_history();
    }

    fn allow_touch_double_tap_back(&self) -> bool {
        let overlay_open =
            self.session.overlay.any_blocking_overlay() || self.session.quick_dock.expanded;
        allow_double_tap_back_in_context(
            self.session.opts.touch_mode,
            self.session.game.message_active(),
            self.session.game.transition_active(),
            self.session.game.choices_active(),
            self.session.game.is_on_root_title_menu(),
            overlay_open,
            self.session.input.is_hold_skip_active(),
        )
    }
}
fn panel_point(session: &ShellSession, x: f32, y: f32) -> [f32; 2] {
    let transform = ViewportTransform::identity().for_blocking_overlay(
        &session.overlay,
        session.quick_dock.safe_area_insets_logical(),
    );
    [
        (x - transform.offset[0]) / transform.scale,
        (y - transform.offset[1]) / transform.scale,
    ]
}

impl ShellInput<'_> {
    pub fn handle_touch_end(
        &mut self,
        target: TouchTarget,
        id: u64,
        pos: [f32; 2],
        now: Instant,
        allow_double_tap: bool,
    ) -> TouchGesture {
        // An in-flight finger cannot confirm a replacement modal or tap through a dismissed panel.
        if target != TouchTarget::current(self.session) {
            self.session.input.on_touch_cancel(id);
            return TouchGesture::None;
        }
        let gesture = self
            .session
            .input
            .on_touch_end_with_context(id, pos, now, allow_double_tap);
        match gesture {
            TouchGesture::SingleTap(tap) => {
                if self.handle_shell_left_click(tap) {
                    self.session.input.clear_on_focus_loss();
                }
            }
            TouchGesture::TwoFingerCancel | TouchGesture::DoubleTapCancel => {
                if self.handle_overlay_right_click() {
                    self.session.input.clear_on_focus_loss();
                }
            }
            TouchGesture::None => {}
        }
        gesture
    }

    pub fn handle_shell_left_click(&mut self, logical: [i32; 2]) -> bool {
        if !valid_pointer_position(logical) || self.session.restore_clean_view() {
            return true;
        }
        let (lx, ly) = (logical[0] as f32, logical[1] as f32);
        if self.handle_overlay_left_click(lx, ly) {
            return true;
        }
        if self.session.save_return_button_visible() && SAVE_RETURN_RECT.contains(lx, ly) {
            self.session.open_return_to_title_modal();
            return true;
        }
        if self.session.save_transfer_buttons_visible() {
            if SAVE_EXPORT_RECT.contains(lx, ly) {
                let hwnd = self.owner_hwnd;
                self.session.trigger_save_export(hwnd);
                return true;
            }
            if SAVE_IMPORT_RECT.contains(lx, ly) {
                let hwnd = self.owner_hwnd;
                self.session.trigger_save_import(hwnd);
                return true;
            }
        }
        self.session.try_intercept_save_click(logical)
    }

    fn handle_overlay_left_click(&mut self, x: f32, y: f32) -> bool {
        let [x, y] = panel_point(self.session, x, y);
        if self.session.overlay.modal.is_some() {
            let decision = self
                .session
                .overlay
                .modal
                .as_mut()
                .and_then(|m| m.on_mouse_click(x, y));
            if let Some(d) = decision {
                if self.session.handle_modal_decision(d) {
                    (self.exit)();
                }
            }
            return true;
        }
        if self.session.overlay.quick_settings.open {
            if let QuickSettingsClick::Changed(change) =
                self.session.overlay.quick_settings.on_mouse_click(x, y)
            {
                self.session
                    .apply_quick_settings_change(change, self.renderer.as_deref_mut());
            }
            self.session.drain_quick_settings_pending_toast();
            return true;
        }
        if self.session.overlay.backlog.open {
            if BACKLOG_CLOSE_RECT.contains(x, y) || !BACKLOG_PANEL_RECT.contains(x, y) {
                self.session.overlay.backlog.close();
            }
            return true;
        }
        false
    }

    pub(crate) fn handle_overlay_right_click(&mut self) -> bool {
        if self.session.overlay.modal.is_some() {
            if self.session.handle_modal_decision(ModalDecision::Cancel) {
                (self.exit)();
            }
            return true;
        }
        if self.session.overlay.quick_settings.open {
            self.session.overlay.quick_settings.close();
            return true;
        }
        if self.session.overlay.backlog.open {
            self.session.overlay.backlog.close();
            return true;
        }
        false
    }
}
impl DesktopApp {
    fn wheel_notches_from_delta(&mut self, delta: MouseScrollDelta) -> i32 {
        match delta {
            MouseScrollDelta::LineDelta(_, y) => {
                if y > 0.0 {
                    y.ceil() as i32
                } else if y < 0.0 {
                    y.floor() as i32
                } else {
                    0
                }
            }
            MouseScrollDelta::PixelDelta(pos) => {
                self.wheel_pixel_accum += pos.y;
                let notches = (self.wheel_pixel_accum / 40.0).trunc() as i32;
                if notches != 0 {
                    self.wheel_pixel_accum -= f64::from(notches) * 40.0;
                }
                notches
            }
        }
    }
}

impl ApplicationHandler for DesktopApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "ios")]
        {
            self.app_suspended = false;
            crate::mobile_host::lock_host_bridge().set_app_suspended(false);
        }
        if self.window.is_some() {
            #[cfg(target_os = "ios")]
            if self.rendering_suspended || self.app_suspended {
                self.resume_ios_existing_surface(event_loop);
            }
            return;
        }

        #[cfg(not(target_os = "ios"))]
        let mut attributes = Window::default_attributes().with_title(BASE_WINDOW_TITLE);
        #[cfg(target_os = "ios")]
        let attributes = Window::default_attributes().with_title(BASE_WINDOW_TITLE);
        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            if let Some(taskbar_icon) = crate::window_polish::load_embedded_taskbar_icon() {
                attributes = attributes.with_taskbar_icon(Some(taskbar_icon));
            }
        }

        #[cfg(not(target_os = "ios"))]
        {
            let primary_monitor = event_loop.primary_monitor();
            let scale_factor = primary_monitor.as_ref().map_or(1.0, |m| m.scale_factor());
            if CurrentPlatform::supports_window_icon() {
                if let Some(icon) = load_embedded_platform_window_icon(scale_factor) {
                    attributes = attributes.with_window_icon(Some(icon));
                }
            }
            if let Some((w, h)) = self.session.opts.window_size {
                attributes = attributes.with_inner_size(PhysicalSize::new(w, h));
            } else if self.session.config.fullscreen {
                attributes = attributes.with_fullscreen(Some(Fullscreen::Borderless(None)));
            } else if self.session.config.remember_window {
                let restored = self
                    .session
                    .config
                    .window_rect
                    .filter(|r| r.is_valid())
                    .and_then(|saved| {
                        let monitors: Vec<MonitorBounds> = event_loop
                            .available_monitors()
                            .map(|m| {
                                let pos = m.position();
                                let size = m.size();
                                MonitorBounds {
                                    x: pos.x,
                                    y: pos.y,
                                    width: size.width,
                                    height: size.height,
                                }
                            })
                            .collect();
                        clamp_window_rect_to_monitors(saved, &monitors)
                    });
                if let Some(rect) = restored {
                    attributes = attributes
                        .with_inner_size(PhysicalSize::new(rect.width, rect.height))
                        .with_position(PhysicalPosition::new(rect.x, rect.y));
                } else {
                    attributes = attributes
                        .with_inner_size(window_size_for(primary_monitor.map(|m| m.size())));
                }
            } else {
                attributes =
                    attributes.with_inner_size(window_size_for(primary_monitor.map(|m| m.size())));
            }
        }

        let window = match event_loop.create_window(attributes) {
            Ok(win) => Arc::new(win),
            Err(err) => {
                let msg = format!("could not create window: {err}");
                eprintln!("[wolf-shell] {msg}");
                self.exit_error = Some(AppExitError::new(ExitReason::WindowCreateError, msg));
                event_loop.exit();
                return;
            }
        };

        #[cfg(target_os = "ios")]
        {
            use winit::platform::ios::{ScreenEdge, ValidOrientations, WindowExtIOS};
            window.set_valid_orientations(ValidOrientations::Landscape);
            window.set_prefers_status_bar_hidden(true);
            window.set_prefers_home_indicator_hidden(true);
            window.set_preferred_screen_edges_deferring_system_gestures(ScreenEdge::ALL);
        }

        let win_size = window_surface_size(&window);
        let win_scale = window.scale_factor();
        self.last_recorded_resize = Some((win_size.width, win_size.height));
        crate::lifecycle::set_stage("window_created");
        self.session.flight.record(&format!(
            "window_created {}x{} scale={:.2}",
            win_size.width, win_size.height, win_scale
        ));

        let restoring_window = self.renderer.is_some() || self.recovering_display;
        self.window = Some(Arc::clone(&window));
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        self.update_desktop_monitor_modes();
        #[cfg(target_os = "ios")]
        self.update_ios_refresh_modes();
        self.app_suspended = false;
        self.rendering_suspended = false;
        #[cfg(target_os = "ios")]
        crate::mobile_host::lock_host_bridge().set_app_suspended(false);
        self.surface_attached = true;
        self.window_focused = true;
        self.pending_focus_restore = true;

        if restoring_window {
            self.recover_display(event_loop, Instant::now());
            return;
        } else {
            crate::lifecycle::set_stage("renderer_init_begin");
            self.session.flight.record("renderer_init_begin");
            let mut renderer = match Renderer::new(Arc::clone(&window)) {
                Ok(r) => r,
                Err(err) => {
                    let msg = format!("renderer init failed: {err}");
                    eprintln!("[wolf-shell] {msg}");
                    self.exit_error = Some(AppExitError::new(ExitReason::RendererInitError, msg));
                    event_loop.exit();
                    return;
                }
            };
            let backend_name = renderer.adapter_info().backend.to_str();
            crate::lifecycle::set_stage("renderer_init_done");
            self.session
                .flight
                .record(&format!("renderer_init_done backend={backend_name}"));
            self.session.install_renderer_font(&mut renderer);
            self.session.render_bridge.on_renderer_rebuilt();
            if self.session.opts.frames == Some(0) {
                self.renderer = Some(renderer);
                self.record_current_window_rect();
                let _ = self.session.write_bench_json_if_requested();
                self.session.shutdown_clean_with_reason("frames_limit");
                event_loop.exit();
                return;
            }
            let viewport = Self::viewport_for_renderer(&renderer);
            let summary = self
                .session
                .step_and_render(&mut renderer, false, viewport, None);
            self.frames_since_render = 0;
            let presented =
                renderer.last_present_succeeded() && !renderer.needs_surface_recreation();
            self.renderer = Some(renderer);
            if presented {
                self.finish_focus_restore();
                self.record_first_frame_if_needed();
            } else {
                self.recover_display(event_loop, Instant::now());
                return;
            }
            if summary.quit_requested
                || self
                    .session
                    .opts
                    .frames
                    .is_some_and(|limit| self.session.frame_index >= limit)
            {
                self.record_current_window_rect();
                let _ = self.session.write_bench_json_if_requested();
                self.session
                    .shutdown_clean_with_reason(if summary.quit_requested {
                        "quit_requested"
                    } else {
                        "frames_limit"
                    });
                event_loop.exit();
                return;
            }
        }

        self.sync_audio_lifecycle();
        self.sync_safe_area_to_touch_controllers();
        self.refresh_window_title();
        let next = Instant::now() + LOGIC_FRAME_TIME;
        self.next_frame = next;
        self.next_wake = next;
        self.next_render = next;
        #[cfg(target_os = "ios")]
        crate::ios_display::set_ios_display_link_paused(false);
        self.sync_target_fps_application(true);
    }

    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        if self.app_suspended {
            return;
        }
        self.app_suspended = true;
        self.rendering_suspended = true;
        self.modifiers = ModifiersState::empty();
        if self.session.is_shutdown() {
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.detach_surface();
            }
            self.window = None;
            self.surface_attached = false;
            self.window_focused = false;
            self.sync_audio_lifecycle();
            return;
        }
        self.record_current_window_rect();
        self.reset_window_input();
        self.session.on_focus_lost(true);
        self.session.persist_dirty_settings();
        self.session.game.trim_memory_caches();
        self.session.render_bridge.shrink_scratch_pixels();
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.trim_text_atlas();
        }
        #[cfg(target_os = "ios")]
        {
            crate::mobile_host::lock_host_bridge().set_app_suspended(true);
            crate::ios_display::set_ios_display_link_paused(true);
            if let Some(Err(err)) = self.renderer.as_ref().map(Renderer::wait_idle) {
                self.session
                    .flight
                    .record(&format!("ios wait_idle_err {err}"));
            }
            self.session.audio_bridge.pause();
            self.window_focused = false;
            self.sync_audio_lifecycle();
        }
        #[cfg(not(target_os = "ios"))]
        {
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.detach_surface();
            }
            self.window = None;
            self.surface_attached = false;
            self.window_focused = false;
            self.sync_audio_lifecycle();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.window.as_ref().is_none_or(|window| window.id() != id)
            || !self.session.opts.input_mode.accepts_window_event(&event)
        {
            return;
        }
        if (!self.window_focused || self.rendering_suspended || self.recovering_display)
            && matches!(
                event,
                WindowEvent::KeyboardInput { .. }
                    | WindowEvent::ModifiersChanged(_)
                    | WindowEvent::CursorMoved { .. }
                    | WindowEvent::MouseInput { .. }
                    | WindowEvent::MouseWheel { .. }
                    | WindowEvent::Touch(_)
            )
        {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                self.record_current_window_rect();
                let _ = self.session.write_bench_json_if_requested();
                self.session.shutdown_clean_with_reason("close_requested");
                event_loop.exit();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                #[cfg(not(target_os = "ios"))]
                if CurrentPlatform::supports_window_icon() {
                    if let Some(window) = self.window.as_ref() {
                        if let Some(icon) = load_embedded_platform_window_icon(scale_factor) {
                            window.set_window_icon(Some(icon));
                        }
                    }
                }
                #[cfg(target_os = "ios")]
                let _ = scale_factor;

                #[cfg(target_os = "ios")]
                let suspended = {
                    let bridge = crate::mobile_host::lock_host_bridge();
                    CurrentPlatform::should_block_gpu_work(
                        self.rendering_suspended,
                        bridge.is_app_suspended(),
                        bridge.is_activity_paused(),
                    )
                };
                #[cfg(not(target_os = "ios"))]
                let suspended = self.rendering_suspended;

                if !suspended {
                    if let (Some(window), Some(renderer)) =
                        (self.window.as_ref(), self.renderer.as_mut())
                    {
                        renderer.resize(window_surface_size(window));
                    }
                    self.sync_safe_area_to_touch_controllers();
                }
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                self.update_desktop_monitor_modes();
            }
            WindowEvent::Resized(size) => {
                #[cfg(target_os = "ios")]
                let (host_suspended, effective_size) = {
                    let bridge = crate::mobile_host::lock_host_bridge();
                    let suspended = CurrentPlatform::should_block_gpu_work(
                        self.rendering_suspended,
                        bridge.is_app_suspended(),
                        bridge.is_activity_paused(),
                    );
                    let target_size = self
                        .window
                        .as_ref()
                        .map(|w| window_surface_size(w))
                        .unwrap_or(size);
                    (suspended, target_size)
                };
                #[cfg(not(target_os = "ios"))]
                let (host_suspended, effective_size) = (self.rendering_suspended, size);

                if host_suspended {
                    return;
                }
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.resize(effective_size);
                }
                if should_record_resize(
                    &mut self.last_recorded_resize,
                    effective_size.width,
                    effective_size.height,
                ) {
                    self.session.flight.record(&format!(
                        "resize {}x{}",
                        effective_size.width, effective_size.height
                    ));
                }
                self.sync_safe_area_to_touch_controllers();
                self.record_current_window_rect();
                #[cfg(target_os = "ios")]
                self.update_ios_refresh_modes();
                #[cfg(any(target_os = "android", target_os = "ios"))]
                self.sync_target_fps_application(true);
            }
            WindowEvent::Moved(_) => {
                self.record_current_window_rect();
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                self.update_desktop_monitor_modes();
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::Focused(false) => {
                self.window_focused = false;
                self.reset_window_input();
                self.sync_audio_lifecycle();
            }
            WindowEvent::Focused(true) => {
                self.window_focused = true;
                self.pending_focus_restore = true;
                self.sync_audio_lifecycle();
                let now = Instant::now();
                self.next_frame = now;
                self.next_wake = now;
                self.next_render = now;
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if event.state == ElementState::Pressed
                    && !accept_key_press(event.physical_key, is_synthetic, event.repeat)
                {
                    return;
                }
                self.had_input_since_step = true;
                if event.state == ElementState::Pressed {
                    self.maybe_resume_audio_after_noisy_input();
                    if cfg!(target_os = "macos")
                        && handle_macos_key_press(
                            &mut self.session,
                            &event.logical_key,
                            self.modifiers,
                            event.repeat,
                            || event_loop.exit(),
                        )
                    {
                        return;
                    }
                }
                if matches!(event.logical_key, Key::Named(NamedKey::GoBack)) {
                    if event.state == ElementState::Pressed && !event.repeat {
                        let now = Instant::now();
                        self.session.note_input_received(now);
                        self.handle_system_back(now);
                    }
                    return;
                }
                let PhysicalKey::Code(code) = event.physical_key else {
                    if event.state == ElementState::Pressed && !event.repeat {
                        self.restore_hidden_ui();
                    }
                    return;
                };
                match event.state {
                    ElementState::Pressed => {
                        let is_alt_enter = code == KeyCode::Enter
                            && self.modifiers.alt_key()
                            && !self.modifiers.control_key()
                            && !self.modifiers.super_key();
                        if !is_alt_enter && self.is_confirm_key(code) {
                            if event.repeat || self.held_confirm_keys.contains(&code) {
                                return;
                            }
                            self.held_confirm_keys.push(code);
                        }
                        self.session.note_input_received(Instant::now());
                        self.handle_key_press(
                            &|| event_loop.exit(),
                            code,
                            event.repeat,
                            self.modifiers,
                        );
                    }
                    ElementState::Released => {
                        if !is_synthetic {
                            self.session.note_input_received(Instant::now());
                        }
                        self.handle_key_release(code);
                    }
                }
            }
            WindowEvent::CursorMoved { .. }
            | WindowEvent::CursorLeft { .. }
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::Touch(_) => {
                self.route_pointer_event(event, Instant::now(), &|| event_loop.exit(), |app, p| {
                    app.renderer.as_ref().map(|r| r.window_to_game(p.x, p.y))
                });
            }
            WindowEvent::RedrawRequested if self.surface_attached && !self.rendering_suspended => {
                #[cfg(target_os = "ios")]
                {
                    let (bridge_app_suspended, bridge_activity_paused) = {
                        let bridge = crate::mobile_host::lock_host_bridge();
                        (bridge.is_app_suspended(), bridge.is_activity_paused())
                    };
                    if CurrentPlatform::should_block_gpu_work(
                        self.rendering_suspended,
                        bridge_app_suspended,
                        bridge_activity_paused,
                    ) {
                        self.enter_ios_rendering_suspension();
                        return;
                    }
                }
                if let Some(renderer) = self.renderer.as_mut() {
                    if !renderer.is_device_lost() {
                        self.session.present(renderer);
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.apply_pending_display_rect();
        self.drive_frame_loop(event_loop);
    }

    fn memory_warning(&mut self, _event_loop: &ActiveEventLoop) {
        self.session.trim_memory_caches();
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.trim_text_atlas();
        }
        self.session.flight.record("memory_warning");
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        if cfg!(target_os = "macos") {
            if !self.session.is_shutdown() && self.exit_error.is_none() {
                self.record_current_window_rect();
            }
            finish_macos_exit(
                &mut self.session,
                &mut self.renderer,
                self.exit_error.as_ref(),
            );
            // AppKit dispatches LoopExiting without setting winit's exit request flag.
            if !event_loop.exiting() && self.exit_error.is_none() {
                let reason = ExitReason::CleanExit;
                crate::lifecycle::record_exit_reason(reason, reason.default_exit_code(), "");
            }
        }
        #[cfg(target_os = "ios")]
        crate::ios_entry::cancel_picker();
    }
}

impl DesktopApp {
    fn prune_pointer_contacts(&mut self, now: Instant) {
        let removed = self.session.input.prune_orphan_touches(now);
        if removed > 0 {
            self.restore_touch_modal_focus();
        }
        if self.touch_target == TouchTarget::Backlog {
            if removed > 0 {
                self.session.overlay.backlog.reset_input();
            }
            // A held finger cannot become a game hold or confirm a replacement panel.
            if self.session.input.active_touch_count() > 0
                && TouchTarget::current(&self.session) != TouchTarget::Backlog
            {
                self.session.input.clear_on_focus_loss();
                self.session.overlay.backlog.reset_input();
            }
        }
        self.session.quick_dock.prune_orphan_touch(now);
    }

    fn clear_gamepad_pointer(&mut self) {
        // Keep the router's physical button history until the controller reports release.
        self.session.input.clear_gamepad_pointer();
        self.session.set_gamepad_cursor_overlay(None);
    }

    fn remember_touch_modal_focus(&mut self) {
        self.touch_modal_focus = match (self.touch_target, self.session.overlay.modal.as_ref()) {
            (TouchTarget::Modal(_), Some(modal)) => Some((self.touch_target, modal.selected)),
            _ => None,
        };
    }

    fn restore_touch_modal_focus(&mut self) {
        let Some((target, selected)) = self.touch_modal_focus.take() else {
            return;
        };
        if target != self.touch_target || target != TouchTarget::current(&self.session) {
            return;
        }
        if let Some(modal) = self.session.overlay.modal.as_mut() {
            modal.restore_focus(selected);
        }
    }

    fn route_pointer_event(
        &mut self,
        event: WindowEvent,
        received_at: Instant,
        exit: &dyn Fn(),
        to_logical: impl Fn(&Self, PhysicalPosition<f64>) -> Option<[i32; 2]>,
    ) {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                if !position.x.is_finite() || !position.y.is_finite() {
                    return;
                }
                let Some(logical) = to_logical(self, position) else {
                    return;
                };
                let in_game_area = valid_pointer_position(logical);
                let moved = logical != self.last_cursor;
                let delta_px = if self.last_cursor[0] >= 0 && self.last_cursor[1] >= 0 {
                    let dx = logical[0] as f32 - self.last_cursor[0] as f32;
                    let dy = logical[1] as f32 - self.last_cursor[1] as f32;
                    (dx * dx + dy * dy).sqrt()
                } else {
                    0.0
                };
                self.last_cursor = logical;
                if self.session.overlay.clean_view || self.wake_button.is_some() {
                    return;
                }
                let (lx, ly) = (logical[0] as f32, logical[1] as f32);
                if moved && in_game_area {
                    self.session.note_input_received(received_at);
                    self.had_input_since_step = true;
                }
                if self
                    .gamepad_router
                    .cursor_mut()
                    .on_mouse_motion([lx, ly], delta_px)
                {
                    self.clear_gamepad_pointer();
                    self.had_input_since_step = true;
                }
                if TouchTarget::current(&self.session) == TouchTarget::Backlog {
                    if in_game_area {
                        let [_, y] = panel_point(&self.session, lx, ly);
                        self.session
                            .overlay
                            .backlog
                            .drag_to(BacklogPointer::Mouse, y, received_at);
                    }
                    return;
                }
                self.session.input.set_mouse_pos(logical);
                self.session.input.on_mouse_move([lx, ly]);
                // A duplicate position must not override the modal default or keyboard focus.
                if (moved || self.session.overlay.modal.is_none())
                    && self.update_pointer_hover(lx, ly)
                {
                    self.had_input_since_step = true;
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if self.left_mouse_held {
                    self.session.overlay.backlog.reset_input();
                }
                self.last_cursor = [-1, -1];
                self.session.input.set_mouse_pos([-1, -1]);
                self.session.input.on_mouse_move([-1.0, -1.0]);
                self.session.overlay.quick_settings.clear_hover();
                if let Some(modal) = self.session.overlay.modal.as_mut() {
                    modal.hover_button = None;
                }
                let rt_changed = self.session.set_save_return_hovered(false);
                let st_changed = self.session.set_save_transfer_hover(false, false);
                if rt_changed || st_changed {
                    self.had_input_since_step = true;
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if self.wake_button == Some(button) {
                    if state == ElementState::Released {
                        self.wake_button = None;
                    }
                    return;
                }
                if state == ElementState::Pressed {
                    if !valid_pointer_position(self.last_cursor)
                        && (self.session.overlay.clean_view || self.session.overlay.modal.is_some())
                    {
                        return;
                    }
                    if self.restore_hidden_ui() {
                        self.wake_button = Some(button);
                        self.had_input_since_step = true;
                        self.session.note_input_received(received_at);
                        self.maybe_resume_audio_after_noisy_input();
                        return;
                    }
                }
                let mask = mouse_button_mask(button);
                if mask == 0 {
                    return;
                }
                self.had_input_since_step = true;
                match state {
                    ElementState::Pressed => {
                        if button == MouseButton::Left && !valid_pointer_position(self.last_cursor)
                        {
                            return;
                        }
                        self.maybe_resume_audio_after_noisy_input();
                        if button == MouseButton::Left {
                            if self.left_mouse_held {
                                return;
                            }
                            self.left_mouse_held = true;
                        }
                        self.session.note_input_received(received_at);
                        self.gamepad_router.cursor_mut().hide();
                        self.clear_gamepad_pointer();
                        if is_clean_view_mouse(button) {
                            if !self.session.overlay.any_blocking_overlay() {
                                self.session.toggle_clean_view();
                            }
                            return;
                        }
                        if button == MouseButton::Left && {
                            let pos = self.last_cursor;
                            if TouchTarget::current(&self.session) == TouchTarget::Backlog {
                                let point =
                                    panel_point(&self.session, pos[0] as f32, pos[1] as f32);
                                self.session.overlay.backlog.begin_drag(
                                    BacklogPointer::Mouse,
                                    point,
                                    received_at,
                                );
                            }
                            self.shell_input(exit).handle_shell_left_click(pos)
                        } {
                            return;
                        }
                        if button == MouseButton::Right
                            && self.shell_input(exit).handle_overlay_right_click()
                        {
                            return;
                        }
                        self.session.input.latch_mouse_click(mask, self.last_cursor);
                        if button == MouseButton::Left
                            && !self.session.overlay.any_blocking_overlay()
                        {
                            self.session.input.on_mouse_left_down(
                                [self.last_cursor[0] as f32, self.last_cursor[1] as f32],
                                received_at,
                            );
                        }
                    }
                    ElementState::Released => {
                        if valid_pointer_position(self.last_cursor) {
                            self.session.note_input_received(received_at);
                        }
                        if button == MouseButton::Left {
                            self.left_mouse_held = false;
                            self.session
                                .overlay
                                .backlog
                                .end_drag(BacklogPointer::Mouse, received_at);
                            self.session.input.on_mouse_left_up();
                        }
                        self.session.input.release_mouse_button(mask);
                        self.session
                            .update_release_guard(self.any_confirm_or_left_held());
                    }
                }
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                if phase == TouchPhase::Cancelled
                    && TouchTarget::current(&self.session) == TouchTarget::Backlog
                {
                    self.wheel_pixel_accum = 0.0;
                    self.session.overlay.backlog.reset_input();
                    return;
                }
                self.had_input_since_step = true;
                let notches = self.wheel_notches_from_delta(delta);
                if notches == 0 {
                    return;
                }
                if self.restore_hidden_ui() {
                    self.session.note_input_received(received_at);
                    return;
                }
                let action = route_wheel(notches, self.session.wheel_context());
                if action != WheelAction::None {
                    self.session.note_input_received(received_at);
                }
                match action {
                    WheelAction::BacklogScroll(d) => {
                        self.session.overlay.backlog.scroll_wheel(d);
                        if !self.session.overlay.backlog.open {
                            self.wheel_pixel_accum = 0.0;
                            self.session.input.clear_on_focus_loss();
                        }
                    }
                    WheelAction::OpenBacklog => {
                        self.session.open_backlog();
                    }
                    WheelAction::ChoiceMove(_) | WheelAction::SaveGridPage(_) => {
                        self.session.input.accumulate_wheel(notches);
                    }
                    WheelAction::None => {}
                }
            }
            WindowEvent::Touch(touch) => {
                self.wake_touches.retain(|&(_, last)| {
                    received_at.saturating_duration_since(last)
                        <= crate::input::ORPHAN_TOUCH_TIMEOUT
                });
                if let Some(index) = self.wake_touches.iter().position(|&(id, _)| id == touch.id) {
                    if matches!(touch.phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                        self.wake_touches.swap_remove(index);
                    } else {
                        self.wake_touches[index].1 = received_at;
                    }
                    return;
                }
                if !touch.location.x.is_finite() || !touch.location.y.is_finite() {
                    if self.touch_target == TouchTarget::Backlog
                        && self.session.input.owns_touch(touch.id)
                    {
                        self.session.overlay.backlog.reset_input();
                    }
                    self.session.quick_dock.on_touch_cancel(touch.id);
                    self.session.input.on_touch_cancel(touch.id);
                    self.edge_swipe.reset();
                    return;
                }
                #[cfg(target_os = "ios")]
                if !self.rendering_suspended {
                    if let (Some(window), Some(renderer)) =
                        (self.window.as_ref(), self.renderer.as_mut())
                    {
                        let actual = window_surface_size(window);
                        if actual.width > 0 && actual.height > 0 && actual != renderer.size() {
                            renderer.resize(actual);
                            self.sync_safe_area_to_touch_controllers();
                        }
                    }
                }
                let logical = match to_logical(self, touch.location) {
                    Some(logical) => logical,
                    None if touch.phase == TouchPhase::Cancelled => [-1, -1],
                    None => return,
                };
                let now = received_at;
                let mut phase = touch.phase;
                if phase == TouchPhase::Started {
                    if !valid_pointer_position(logical) {
                        return;
                    }
                    if !self.wake_touches.is_empty() || self.restore_hidden_ui() {
                        self.wake_touches.push((touch.id, now));
                        self.had_input_since_step = true;
                        self.session.note_input_received(received_at);
                        self.maybe_resume_audio_after_noisy_input();
                        return;
                    }
                } else if phase == TouchPhase::Ended && !valid_pointer_position(logical) {
                    phase = TouchPhase::Cancelled;
                }
                if phase != TouchPhase::Started
                    || (self.touch_target == TouchTarget::Backlog
                        && self.session.input.active_touch_count() > 0)
                {
                    self.prune_pointer_contacts(now);
                }
                if phase != TouchPhase::Started && !self.session.quick_dock.owns_touch(touch.id) {
                    if !self.session.input.owns_touch(touch.id) {
                        return;
                    }
                    if self.touch_target != TouchTarget::current(&self.session) {
                        phase = TouchPhase::Cancelled;
                    }
                }
                if phase != TouchPhase::Cancelled {
                    self.had_input_since_step = true;
                    self.gamepad_router.cursor_mut().on_touch_event();
                    self.clear_gamepad_pointer();
                    if valid_pointer_position(logical) {
                        self.session.note_input_received(received_at);
                    }
                }
                let pos = [logical[0] as f32, logical[1] as f32];
                let allow_edge_swipe = !self.session.overlay.any_blocking_overlay()
                    && !self.session.overlay.clean_view;
                let save_grid_open = self.session.game.save_grid_open();
                let sidebar_open =
                    allow_edge_swipe && !save_grid_open && self.session.game.any_side_panel_open();
                let allow_choice_drag = allow_edge_swipe
                    && self.session.game.choices_active()
                    && (self.session.game.is_on_root_title_menu()
                        || !self.session.game.blocking_system_menu_active());
                let allow_save_grid_drag = allow_edge_swipe && save_grid_open;
                if !allow_choice_drag || self.session.quick_dock.expanded {
                    self.session.input.cancel_choice_drag();
                }
                if !allow_save_grid_drag || self.session.quick_dock.expanded {
                    self.session.input.cancel_save_grid_drag();
                }
                match phase {
                    TouchPhase::Started => {
                        self.maybe_resume_audio_after_noisy_input();
                        self.session.input.prune_orphan_touches(now);
                        let first_contact = self.session.input.active_touch_count() == 0;
                        if !first_contact {
                            self.edge_swipe.reset();
                            self.session.input.cancel_choice_drag();
                            self.session.input.cancel_save_grid_drag();
                        }
                        let dock_outcome = if self.session.overlay.any_blocking_overlay() {
                            self.session.quick_dock.reset_input();
                            DockTouchOutcome::Ignored
                        } else {
                            self.session
                                .quick_dock
                                .on_touch_down(touch.id, pos[0], pos[1], now)
                        };
                        if let DockTouchOutcome::Triggered(btn) = dock_outcome {
                            self.session.handle_quick_dock_button(btn);
                        }
                        if dock_outcome.is_consumed() {
                            self.session.input.stop_hold_skip();
                            self.session.input.clear_double_tap_history();
                            return;
                        }
                        if !self.allow_touch_double_tap_back() {
                            self.session.input.clear_double_tap_history();
                        }
                        if first_contact && allow_edge_swipe {
                            self.edge_swipe.on_touch_down(
                                touch.id,
                                pos[0],
                                pos[1],
                                sidebar_open,
                                now,
                            );
                        } else {
                            self.edge_swipe.reset();
                        }
                        if first_contact {
                            self.touch_target = TouchTarget::current(&self.session);
                            self.remember_touch_modal_focus();
                            if self.session.overlay.modal.is_some() {
                                self.update_pointer_hover(pos[0], pos[1]);
                            }
                            if self.touch_target == TouchTarget::Backlog {
                                let point = panel_point(&self.session, pos[0], pos[1]);
                                self.session.overlay.backlog.begin_drag(
                                    BacklogPointer::Touch(touch.id),
                                    point,
                                    now,
                                );
                            }
                        }
                        let started_in_edge_zone =
                            allow_edge_swipe && pos[0] <= self.edge_swipe.edge_zone_end_x();
                        self.session.input.on_touch_start_with_modes(
                            touch.id,
                            pos,
                            now,
                            allow_choice_drag && valid_pointer_position(logical),
                            allow_save_grid_drag
                                && !started_in_edge_zone
                                && valid_pointer_position(logical),
                        );
                        self.touch_ripple = Some(TouchRipple {
                            pos,
                            started_at: now,
                        });
                    }
                    TouchPhase::Moved => {
                        self.session.quick_dock.on_touch_move(touch.id, now);
                        if self.session.quick_dock.owns_touch(touch.id) {
                            self.session.input.stop_hold_skip();
                            return;
                        }
                        if allow_edge_swipe {
                            let swipe = self.edge_swipe.on_touch_move(
                                touch.id,
                                pos[0],
                                pos[1],
                                sidebar_open,
                                now,
                            );
                            if swipe != EdgeSwipeAction::None {
                                self.handle_edge_swipe(touch.id, swipe);
                                return;
                            }
                        } else {
                            self.edge_swipe.reset();
                        }
                        let save_event = self
                            .session
                            .input
                            .on_touch_move_with_events(touch.id, pos, now);
                        match save_event {
                            crate::input::SaveGridDragEvent::None => {}
                            crate::input::SaveGridDragEvent::RowStep(delta) => {
                                self.session.game.step_save_grid_row(delta);
                            }
                            crate::input::SaveGridDragEvent::PageTurn(delta) => {
                                self.session.game.step_save_grid_page(delta);
                            }
                        }
                        if self.touch_target == TouchTarget::Backlog
                            && valid_pointer_position(logical)
                        {
                            let [_, y] = panel_point(&self.session, pos[0], pos[1]);
                            self.session.overlay.backlog.drag_to(
                                BacklogPointer::Touch(touch.id),
                                y,
                                now,
                            );
                        }
                        if self.session.input.choice_scrolling()
                            || self.session.input.save_grid_drag_active()
                        {
                            self.edge_swipe.reset();
                        }
                    }
                    TouchPhase::Ended => {
                        let dock_outcome = self
                            .session
                            .quick_dock
                            .on_touch_up(touch.id, pos[0], pos[1], now);
                        if dock_outcome.is_consumed() {
                            self.session.input.stop_hold_skip();
                            self.session.input.clear_double_tap_history();
                            if !self.session.overlay.any_blocking_overlay()
                                && !self.session.has_pending_saf_action()
                            {
                                self.session
                                    .update_release_guard(self.any_confirm_or_left_held());
                            }
                            return;
                        }
                        if allow_edge_swipe {
                            let swipe = self.edge_swipe.on_touch_up(
                                touch.id,
                                pos[0],
                                pos[1],
                                sidebar_open,
                                now,
                            );
                            if swipe != EdgeSwipeAction::None {
                                self.handle_edge_swipe(touch.id, swipe);
                                if !self.session.overlay.any_blocking_overlay()
                                    && !self.session.has_pending_saf_action()
                                {
                                    self.session
                                        .update_release_guard(self.any_confirm_or_left_held());
                                }
                                return;
                            }
                        } else {
                            self.edge_swipe.reset();
                        }
                        let allow_double_tap = self.allow_touch_double_tap_back();
                        let target = self.touch_target;
                        if target == TouchTarget::Backlog {
                            self.session
                                .overlay
                                .backlog
                                .end_drag(BacklogPointer::Touch(touch.id), now);
                        }
                        let gesture = self.shell_input(exit).handle_touch_end(
                            target,
                            touch.id,
                            pos,
                            now,
                            allow_double_tap,
                        );
                        if matches!(gesture, TouchGesture::None) {
                            self.restore_touch_modal_focus();
                        } else {
                            self.touch_modal_focus = None;
                        }
                        if !self.session.overlay.any_blocking_overlay()
                            && !self.session.has_pending_saf_action()
                        {
                            self.session
                                .update_release_guard(self.any_confirm_or_left_held());
                        }
                    }
                    TouchPhase::Cancelled => {
                        if self.touch_target == TouchTarget::Backlog {
                            self.session.overlay.backlog.reset_input();
                        }
                        self.session.quick_dock.on_touch_cancel(touch.id);
                        self.edge_swipe.reset();
                        self.session.input.on_touch_cancel(touch.id);
                        self.restore_touch_modal_focus();
                        if !self.session.overlay.any_blocking_overlay()
                            && !self.session.has_pending_saf_action()
                        {
                            self.session
                                .update_release_guard(self.any_confirm_or_left_held());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn drive_frame_loop(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "ios")]
        if self.poll_ios_host_bridge(event_loop) {
            return;
        }
        let now = Instant::now();
        self.prune_pointer_contacts(now);
        self.edge_swipe.prune_orphan(now);
        let touch_overlay_open =
            self.session.overlay.any_blocking_overlay() || self.session.quick_dock.expanded;
        let dialogue_or_transition = self.session.game.dialogue_or_transition_active();
        self.session.input.update_touch_hold(
            now,
            self.session.game.choices_active(),
            dialogue_or_transition,
            touch_overlay_open,
        );
        self.session.input.update_mouse_hold(
            now,
            self.session.game.choices_active(),
            dialogue_or_transition,
            self.session.overlay.any_blocking_overlay(),
        );
        if !self.allow_touch_double_tap_back() {
            self.session.input.clear_double_tap_history();
        }

        #[cfg(target_os = "android")]
        let android_activity_paused = {
            if let Some(action) = self.session.take_pending_saf_action() {
                if let Some(android_app) = self.android_app.as_ref() {
                    let res = match &action {
                        crate::session::PendingSafAction::Import => {
                            crate::android_entry::platform::call_launch_import_save_picker(
                                android_app,
                            )
                        }
                        crate::session::PendingSafAction::Export {
                            suggested_name,
                            staged_path,
                        } => crate::android_entry::platform::call_launch_export_save_picker(
                            android_app,
                            suggested_name,
                            staged_path,
                        ),
                    };
                    if let Err(err) = res {
                        if let crate::session::PendingSafAction::Export { staged_path, .. } =
                            &action
                        {
                            let _ = std::fs::remove_file(staged_path);
                        }
                        self.session
                            .update_release_guard(self.any_confirm_or_left_held());
                        self.session
                            .overlay
                            .show_toast(format!("无法打开系统文件管理器：{err}"), 3.5);
                    }
                } else {
                    if let crate::session::PendingSafAction::Export { staged_path, .. } = &action {
                        let _ = std::fs::remove_file(staged_path);
                    }
                    self.session
                        .update_release_guard(self.any_confirm_or_left_held());
                    self.session
                        .overlay
                        .show_toast("无法打开系统文件管理器：Android 上下文不可用", 3.5);
                }
            }

            let (
                activity_paused,
                noisy_notice,
                safe_insets,
                saf_import,
                saf_export,
                back_presses,
                trim_memory_level,
            ) = {
                let mut bridge = crate::android_entry::host_bridge()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (
                    bridge.is_activity_paused(),
                    bridge.take_noisy_pause_notice(),
                    bridge.safe_area_insets(),
                    bridge.take_saf_import(),
                    bridge.take_saf_export(),
                    bridge.take_back_presses(),
                    bridge.take_trim_memory_level(),
                )
            };

            self.sync_audio_lifecycle();

            self.session.set_safe_area_insets(safe_insets);
            self.sync_safe_area_to_touch_controllers();

            if let Some(level) = trim_memory_level {
                self.session.trim_memory_caches();
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.trim_text_atlas();
                }
                self.session
                    .flight
                    .record(&format!("android trim_memory level={level}"));
            }
            if back_presses > 0 {
                self.handle_system_back(Instant::now());
            }

            if noisy_notice {
                self.session
                    .overlay
                    .show_toast("音频输出已断开，已暂停声音；点击屏幕恢复播放", 4.0);
                self.had_input_since_step = true;
            }
            if let Some(import_res) = saf_import {
                self.session.handle_saf_import_result(import_res);
                self.had_input_since_step = true;
            }
            if let Some(export_res) = saf_export {
                self.session.handle_saf_export_result(export_res);
                self.had_input_since_step = true;
            }
            activity_paused
        };

        #[cfg(not(target_os = "android"))]
        let android_activity_paused = false;

        if !self.surface_attached
            || self.window.is_none()
            || android_activity_paused
            || self.rendering_suspended
        {
            self.sync_audio_lifecycle();
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }

        if self.display_needs_repair() {
            self.recover_display(event_loop, now);
            return;
        }
        if self.pending_focus_restore && self.window_focused {
            let presented = self
                .renderer
                .as_mut()
                .is_some_and(|renderer| redraw_after_resume(&mut self.session, renderer).is_ok());
            if !presented {
                self.recover_display(event_loop, now);
                return;
            }
            self.finish_focus_restore();
            self.sync_audio_lifecycle();
        }
        if self.session.audio_bridge.take_recovery_exhausted() {
            self.session.flight.record("audio recovery_exhausted");
            self.session.overlay.show_toast(
                "音频设备不可用，已静音。重新连接后可重启游戏恢复声音。",
                4.0,
            );
            self.had_input_since_step = true;
        }

        // Wake immediately from idle throttling if any fresh input arrived.
        if self.last_idle_throttled && self.had_input_since_step && now < self.next_wake {
            self.next_wake = now;
        }

        self.sync_target_fps_application(false);
        #[cfg(target_os = "android")]
        self.sync_android_refresh_modes();

        let platform = host_refresh_platform();
        let render_interval = self.render_interval();
        let interval_ns = (render_interval.as_nanos() as u64).max(1);
        let spin_lead = effective_spin_lead(
            platform,
            self.session.effective_target_fps,
            render_interval,
            self.pace_spin_lead,
        );
        let high_precision_pacing =
            !matches!(platform, RefreshPlatform::Android | RefreshPlatform::Ios)
                && !self.last_idle_throttled
                && self.session.fps_power_saving_stride == 1
                && !spin_lead.is_zero();

        let mut now = now;
        if let WakePlan::SpinThenRun { target } =
            plan_frame_wake(now, self.next_wake, spin_lead, high_precision_pacing)
        {
            spin_until(target);
            now = Instant::now();
        }

        if now >= self.next_wake {
            let stride = self.render_stride();
            let idle_catchup_all = self.last_idle_throttled && !self.had_input_since_step;
            let epoch = self.pacing_epoch;
            let now_ns = now.saturating_duration_since(epoch).as_nanos() as u64;
            let next_logic_ns = self.next_frame.saturating_duration_since(epoch).as_nanos() as u64;
            let (ticks_to_run, new_next_logic_ns) =
                logic_ticks_due_ns(now_ns, next_logic_ns, idle_catchup_all);
            self.next_frame = epoch + Duration::from_nanos(new_next_logic_ns);

            // Static scenes still need a frame when the dock folds or changes opacity.
            let dock_changed = self.session.quick_dock.tick(now);
            let render_due = if stride == 1 {
                now >= self.next_render
                    && (!self.last_idle_throttled || self.had_input_since_step || dock_changed)
            } else {
                true
            };
            if stride == 1 && render_due {
                let next_render_ns =
                    self.next_render.saturating_duration_since(epoch).as_nanos() as u64;
                let updated = advance_deadline_no_burst_ns(next_render_ns, now_ns, interval_ns);
                self.next_render = epoch + Duration::from_nanos(updated);
            }

            let mut shutdown_reason: Option<&'static str> = None;
            if ticks_to_run > 0 {
                for tick in 0..ticks_to_run {
                    let gp_active = self.poll_gamepad_tick(event_loop, now);
                    if event_loop.exiting() || self.session.is_shutdown() {
                        return;
                    }
                    let had_input = (self.had_input_since_step && tick == 0) || gp_active;
                    if tick == 0 {
                        self.had_input_since_step = false;
                    }

                    let should_render = if stride == 1 {
                        tick + 1 == ticks_to_run && render_due
                    } else {
                        self.frames_since_render = self.frames_since_render.saturating_add(1);
                        let cadence_hit = self.frames_since_render >= stride;
                        let ripple_active = self.current_ripple(now).is_some();
                        let force_render = had_input
                            || dock_changed
                            || self.session.overlay.any_blocking_overlay()
                            || self.session.overlay.toast.is_some()
                            || ripple_active
                            || self.gamepad_router.cursor().is_visible();
                        tick + 1 == ticks_to_run && (cadence_hit || force_render)
                    };
                    let ripple = self.current_ripple(now);

                    let summary = if should_render {
                        self.render_tick_frame(event_loop, now, had_input, ripple)
                    } else {
                        self.session.step_logic_only(had_input)
                    };
                    self.last_idle_throttled = summary.idle_throttled;

                    if summary.quit_requested {
                        shutdown_reason = Some("quit_requested");
                        break;
                    }
                    if self
                        .session
                        .opts
                        .frames
                        .is_some_and(|limit| self.session.frame_index >= limit)
                    {
                        shutdown_reason = Some("frames_limit");
                        break;
                    }
                }
            } else if render_due {
                // High-refresh presentation tick between 60 Hz logic deadlines:
                // updates ripple/Pass 4 motion and presents without `Game::frame()`.
                let ripple = self.current_ripple(now);
                if let Some(summary) = self.render_only_frame(event_loop, now, ripple) {
                    self.last_idle_throttled = summary.idle_throttled;
                    self.had_input_since_step = false;
                    if summary.quit_requested {
                        shutdown_reason = Some("quit_requested");
                    } else if self
                        .session
                        .opts
                        .frames
                        .is_some_and(|limit| self.session.frame_index >= limit)
                    {
                        shutdown_reason = Some("frames_limit");
                    }
                }
            }

            if let Some(reason) = shutdown_reason {
                self.record_current_window_rect();
                let _ = self.session.write_bench_json_if_requested();
                self.session.shutdown_clean_with_reason(reason);
                event_loop.exit();
                return;
            }

            if self.last_idle_throttled {
                self.next_wake = now + IDLE_THROTTLE_WAIT;
            } else {
                if self.next_frame <= now {
                    self.next_frame = now + LOGIC_FRAME_TIME;
                }
                self.next_wake = if stride == 1 {
                    self.next_frame.min(self.next_render)
                } else {
                    self.next_frame
                };
            }

            if self.title_fps.update(now, &self.session) && self.session.config.show_fps_title {
                self.refresh_window_title();
            }
        }

        let high_precision_next =
            !matches!(platform, RefreshPlatform::Android | RefreshPlatform::Ios)
                && !self.last_idle_throttled
                && self.session.fps_power_saving_stride == 1
                && !spin_lead.is_zero();
        let wake_at = match plan_frame_wake(
            Instant::now(),
            self.next_wake,
            spin_lead,
            high_precision_next,
        ) {
            WakePlan::RunNow => Instant::now(),
            WakePlan::WaitUntil(at) => at,
            WakePlan::SpinThenRun { target } => target,
        };
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake_at));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::gamepad::{GamepadPoller, GamepadSnapshot as Pad};
    use crate::input::{DesktopInputMode, MOUSE_LEFT, MOUSE_RIGHT};
    use winit::event::{DeviceId, Touch};

    fn with_pointer_app(label: &str, run: impl FnOnce(&mut DesktopApp)) {
        let root = crate::session::create_synthetic_bootable_data_root_for_tests(label);
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(root.join("Save")),
            config_dir: Some(root.join("cfg")),
            no_audio: true,
            input_mode: DesktopInputMode::KeyboardMouse,
            ..LaunchOptions::default()
        };
        let mut app = DesktopApp::new(ShellSession::open(&opts, false).expect("session"));
        app.session.opts.input_mode = DesktopInputMode::Mixed;
        app.window_focused = true;
        run(&mut app);
        app.session.shutdown_clean();
        drop(app);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    fn pointer(app: &mut DesktopApp, event: WindowEvent, at: Instant) {
        app.route_pointer_event(event, at, &|| panic!("unexpected exit"), |_, p| {
            Some([p.x as i32, p.y as i32])
        });
    }

    fn mouse(button: MouseButton, state: ElementState) -> WindowEvent {
        WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            button,
            state,
        }
    }

    fn motion(x: f64) -> WindowEvent {
        WindowEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position: PhysicalPosition::new(x, 30.0),
        }
    }

    fn touch(id: u64, phase: TouchPhase) -> WindowEvent {
        touch_at(id, phase, 512.0, 288.0)
    }

    fn touch_at(id: u64, phase: TouchPhase, x: impl Into<f64>, y: impl Into<f64>) -> WindowEvent {
        WindowEvent::Touch(Touch {
            device_id: DeviceId::dummy(),
            phase,
            location: PhysicalPosition::new(x.into(), y.into()),
            force: None,
            id,
        })
    }

    #[test]
    fn startup_exit_requires_matching_tap_in_rendered_button() {
        use TouchPhase::*;
        let mut state = AndroidStartup::failed(MobileStartupError::Storage);
        let unrelated = PhysicalKey::Code(KeyCode::Space);
        assert!(state.exit_key(&Key::Named(NamedKey::BrowserBack), unrelated));
        assert!(state.exit_key(&Key::Named(NamedKey::GoBack), unrelated));
        assert!(!state.exit_key(&Key::Named(NamedKey::Space), unrelated));
        let viewport = ViewportTransform::new([2400, 1080], [240.0, 0.0], 1.875);
        let frame = state.overlay(viewport);
        let [x, y, w, h] = frame.sdf_batches[0].primitives.last().unwrap().rect;
        let inside = PhysicalPosition::new((x + w / 2.0) as f64, (y + h / 2.0) as f64);
        let outside = PhysicalPosition::new(512.0, 346.0);
        let send = |state: &mut AndroidStartup, id, phase, location| {
            let WindowEvent::Touch(mut event) = touch(id, phase) else {
                unreachable!()
            };
            event.location = location;
            state.touch(&event, viewport)
        };
        for (id, phase, pos) in [
            (1, Started, outside),
            (1, Ended, outside),
            (2, Started, outside),
            (2, Ended, inside),
            (3, Started, inside),
            (3, Ended, outside),
            (4, Started, inside),
            (4, Moved, outside),
            (4, Ended, inside),
            (5, Started, inside),
            (5, Cancelled, inside),
            (5, Ended, inside),
            (6, Started, inside),
            (7, Ended, inside),
        ] {
            assert!(!send(&mut state, id, phase, pos));
        }
        state.cancel_press();
        assert!(!send(&mut state, 6, Ended, inside));
        assert!(!send(&mut state, 8, Started, inside));
        assert!(send(&mut state, 8, Ended, inside));
        assert!(!send(&mut state, 8, Ended, inside));
    }

    #[test]
    fn startup_staging_and_cached_session_failures_stay_visible_and_consume_back_once() {
        use crate::android_staging::{AndroidUserPaths, DirAssetSource, StagingPlan};
        use crate::mobile_host::MobileHostBridge;
        use std::fs;

        let dir = std::env::temp_dir().join(format!("wolf_startup_{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let paths = AndroidUserPaths::from_files_dir(dir.join("files"));
        let assets = dir.join("assets");
        fs::create_dir_all(assets.join("BasicData")).unwrap();
        let plan = || {
            StagingPlan::new(
                paths.clone(),
                "test",
                Arc::new(DirAssetSource::new(&assets)),
            )
        };
        let opts = crate::android_entry::android_launch_options(&paths);
        let mut bridge = MobileHostBridge::default();
        let viewport = ViewportTransform::identity();
        for expected in [
            MobileStartupError::Preparation,
            MobileStartupError::GameData,
        ] {
            if expected == MobileStartupError::GameData {
                fs::write(assets.join("BasicData/Game.dat"), b"fixture").unwrap();
                fs::create_dir_all(assets.join("Save")).unwrap();
                fs::write(assets.join("Save/System.sav"), b"fixture").unwrap();
            }
            let mut state = AndroidStartup::Preparing {
                opts: Box::new(opts.clone()),
                worker: plan().start(),
                progress: Default::default(),
            };
            bridge.push_back_press();
            assert!(!state.take_back(&mut bridge));
            assert!(!state.exit_key(
                &Key::Named(NamedKey::BrowserBack),
                PhysicalKey::Code(KeyCode::BrowserBack)
            ));
            assert_eq!(bridge.take_back_presses(), 0);
            assert!(!state
                .overlay(viewport)
                .text_items
                .iter()
                .any(|t| t.text == "退出"));
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut opened = 0;
            while matches!(state, AndroidStartup::Preparing { .. }) {
                assert!(Instant::now() < deadline);
                assert!(state
                    .poll(|opts| {
                        opened += 1;
                        open_mobile_session(opts, None, None)
                    })
                    .is_none());
                std::thread::yield_now();
            }
            assert_eq!(
                opened,
                usize::from(expected == MobileStartupError::GameData)
            );
            assert!(state
                .poll::<()>(|_| panic!("retried after failure"))
                .is_none());
            let page = state.overlay(viewport);
            assert_eq!(page.text_items[1].text, expected.message());
            assert_eq!(page.text_items[2].text, "退出");
            assert!(!state.take_back(&mut bridge));
            bridge.push_back_press();
            bridge.push_back_press();
            assert!(state.take_back(&mut bridge));
            assert!(!state.take_back(&mut bridge));
        }
        assert!(!plan().needs_staging());
        let error = open_mobile_session(&opts, None, None).err().unwrap();
        assert_eq!(error, MobileStartupError::GameData);
        let cached = AndroidStartup::failed(error);
        assert_eq!(cached.overlay(viewport).text_items[1].text, error.message());
        fs::remove_dir_all(dir).unwrap();
    }

    fn open_long_backlog(app: &mut DesktopApp) {
        let lines: Vec<_> = (0..24).map(|i| format!("line {i}")).collect();
        app.session.overlay.backlog.open_with(&lines);
        assert_eq!(app.session.overlay.backlog.scroll_offset, 12);
    }

    fn backlog_touch(id: u64, phase: TouchPhase, y: f64) -> WindowEvent {
        let mut event = touch(id, phase);
        if let WindowEvent::Touch(contact) = &mut event {
            contact.location = PhysicalPosition::new(420.0, y);
        }
        event
    }

    fn backlog_mouse(y: f64) -> WindowEvent {
        WindowEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position: PhysicalPosition::new(420.0, y),
        }
    }

    fn backlog_wheel(lines: f32) -> WindowEvent {
        WindowEvent::MouseWheel {
            device_id: DeviceId::dummy(),
            delta: MouseScrollDelta::LineDelta(0.0, lines),
            phase: TouchPhase::Moved,
        }
    }

    #[test]
    fn backlog_primary_touch_drags_and_coasts_without_forwarding_gestures() {
        with_pointer_app("backlog_touch", |app| {
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            open_long_backlog(app);
            pointer(app, backlog_touch(7, TouchPhase::Started, 200.0), at(0));
            pointer(app, backlog_touch(9, TouchPhase::Started, 200.0), at(1));
            pointer(app, backlog_touch(9, TouchPhase::Moved, 380.0), at(5));
            assert_eq!(app.session.overlay.backlog.scroll_offset, 12);
            pointer(app, backlog_touch(7, TouchPhase::Moved, 300.0), at(20));
            let offset = app.session.overlay.backlog.scroll_offset;
            assert_eq!(offset, 9);
            app.session.step_logic_only(false);
            assert_eq!(app.session.overlay.backlog.scroll_offset, offset);
            pointer(app, backlog_touch(7, TouchPhase::Ended, 300.0), at(21));
            pointer(app, backlog_touch(9, TouchPhase::Moved, 100.0), at(22));
            pointer(app, backlog_touch(9, TouchPhase::Ended, 100.0), at(23));
            assert_eq!(app.session.overlay.backlog.scroll_offset, offset);
            app.session.step_logic_only(false);
            assert!(app.session.overlay.backlog.scroll_offset < offset);
            assert!(app.session.overlay.backlog.open);
            assert_eq!(app.session.input.active_touch_count(), 0);
            assert_eq!(
                app.session.input.consume_logic_frame_input().mouse_buttons,
                0
            );
            for phase in [TouchPhase::Cancelled, TouchPhase::Ended] {
                open_long_backlog(app);
                pointer(app, backlog_touch(7, TouchPhase::Started, 200.0), at(100));
                pointer(app, backlog_touch(7, TouchPhase::Moved, 300.0), at(110));
                pointer(
                    app,
                    backlog_touch(7, phase, 300.0),
                    at(if phase == TouchPhase::Ended { 211 } else { 111 }),
                );
                pointer(app, backlog_touch(7, TouchPhase::Ended, 300.0), at(220));
                app.session.step_logic_only(false);
                assert_eq!(app.session.overlay.backlog.scroll_offset, offset);
                assert!(app.session.overlay.backlog.open);
            }
        });
    }

    #[test]
    fn backlog_mouse_capture_inertia_and_focus_reset_stay_inside_panel() {
        with_pointer_app("backlog_mouse", |app| {
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            for pause in [0, 101] {
                open_long_backlog(app);
                pointer(app, backlog_mouse(200.0), at(0));
                pointer(app, mouse(MouseButton::Left, ElementState::Pressed), at(0));
                pointer(app, backlog_mouse(300.0), at(20));
                assert_eq!(app.session.overlay.backlog.scroll_offset, 9);
                pointer(
                    app,
                    mouse(MouseButton::Left, ElementState::Released),
                    at(20 + pause),
                );
                app.session.step_logic_only(false);
                if pause == 0 {
                    assert!(app.session.overlay.backlog.scroll_offset < 9);
                } else {
                    assert_eq!(app.session.overlay.backlog.scroll_offset, 9);
                }
                assert_eq!(
                    app.session.input.consume_logic_frame_input().mouse_buttons,
                    0
                );
            }
            open_long_backlog(app);
            pointer(app, backlog_mouse(80.0), at(200));
            pointer(
                app,
                mouse(MouseButton::Left, ElementState::Pressed),
                at(201),
            );
            pointer(app, backlog_mouse(200.0), at(202));
            assert_eq!(app.session.overlay.backlog.scroll_offset, 12);
            pointer(
                app,
                mouse(MouseButton::Left, ElementState::Released),
                at(203),
            );
            pointer(
                app,
                mouse(MouseButton::Left, ElementState::Pressed),
                at(204),
            );
            pointer(app, backlog_mouse(300.0), at(205));
            app.reset_window_input();
            pointer(app, backlog_mouse(420.0), at(206));
            pointer(
                app,
                mouse(MouseButton::Left, ElementState::Released),
                at(207),
            );
            app.session.step_logic_only(false);
            assert_eq!(app.session.overlay.backlog.scroll_offset, 9);
            assert!(app.session.overlay.backlog.open);
        });
    }

    #[test]
    fn backlog_wheel_cancel_breaks_the_streak_over_clean_view() {
        with_pointer_app("backlog_cancel", |app| {
            let now = Instant::now();
            app.session.overlay.clean_view = true;
            open_long_backlog(app);
            pointer(app, backlog_wheel(1.0), now);
            assert_eq!(app.session.overlay.backlog.scroll_offset, 9);
            pointer(app, backlog_wheel(-1.0), now);
            pointer(app, backlog_wheel(-1.0), now);
            let mut cancelled = backlog_wheel(-1.0);
            if let WindowEvent::MouseWheel { phase, .. } = &mut cancelled {
                *phase = TouchPhase::Cancelled;
            }
            pointer(app, cancelled, now);
            pointer(app, backlog_wheel(-1.0), now);
            assert!(app.session.overlay.backlog.open);
            pointer(app, backlog_wheel(-1.0), now);
            assert!(!app.session.overlay.backlog.open);
            assert!(app.session.overlay.clean_view);
            assert_eq!(app.session.input.consume_logic_frame_input().wheel_delta, 0);
        });
    }

    #[test]
    fn backlog_two_extra_down_events_close_and_swallow_the_pending_touch() {
        with_pointer_app("backlog_wheel", |app| {
            let now = Instant::now();
            open_long_backlog(app);
            for lines in [-1.0, 1.0, -1.0, -3.0] {
                pointer(app, backlog_wheel(lines), now);
                assert!(app.session.overlay.backlog.open);
            }
            app.reset_window_input();
            pointer(app, backlog_wheel(-1.0), now);
            assert!(app.session.overlay.backlog.open);
            pointer(app, touch(1, TouchPhase::Started), now);
            pointer(app, backlog_wheel(-1.0), now);
            assert!(app.session.overlay.backlog.open);
            pointer(app, backlog_wheel(-1.0), now);
            assert!(!app.session.overlay.backlog.open);
            pointer(app, touch(1, TouchPhase::Ended), now);
            let input = app.session.input.consume_logic_frame_input();
            assert_eq!((input.mouse_buttons, input.wheel_delta), (0, 0));
            assert_eq!(app.session.input.active_touch_count(), 0);
        });
    }

    struct TestPoller(Pad);

    impl GamepadPoller for TestPoller {
        fn is_available(&self) -> bool {
            true
        }

        fn poll(&mut self) -> Pad {
            self.0
        }
    }

    fn pad_frame(app: &mut DesktopApp, pad: Pad) -> crate::input::FrameInputSnapshot {
        app.gamepad_router.tick(
            &mut ShellInput {
                session: &mut app.session,
                renderer: None,
                owner_hwnd: None,
                exit: &|| panic!("unexpected exit"),
            },
            &mut TestPoller(pad),
            app.window_focused,
            app.left_mouse_held,
            Instant::now(),
        );
        let frame = app.session.input.consume_logic_frame_input();
        assert_eq!(frame.key_bits, 0, "a held cursor press confirmed twice");
        frame
    }

    fn with_map(label: &str, run: impl FnOnce(&mut DesktopApp)) {
        with_pointer_app(label, |app| {
            let map = app.session.game.current_map.clone().unwrap();
            app.session.game.start_pages(&map, None);
            assert!(!app.session.game.on_title_screen());
            run(app);
        });
    }

    fn press(app: &mut DesktopApp, code: KeyCode) {
        app.handle_key_press(
            &|| panic!("unexpected exit"),
            code,
            false,
            ModifiersState::empty(),
        );
    }

    fn tap_key(app: &mut DesktopApp, code: KeyCode) {
        press(app, code);
        app.handle_key_release(code);
    }

    fn assert_quiet_tick(app: &mut DesktopApp) {
        app.session.step_logic_only(true);
        let game = &app.session.game;
        assert_eq!((game.key_bits, game.mouse_buttons, game.wheel), (0, 0, 0));
        assert!(game.raw_keys.is_empty());
        assert!(!app.session.input.is_hold_skip_active());
    }

    #[test]
    fn guard_hidden_key_release_before_tick_and_direction_repeats() {
        with_map("guard_keys", |app| {
            press(app, KeyCode::ArrowLeft);
            app.session.input.accumulate_wheel(2);
            tap_key(app, KeyCode::KeyH);
            assert!(app.session.overlay.clean_view);
            app.handle_key_press(&|| {}, KeyCode::ArrowLeft, true, ModifiersState::empty());
            assert!(app.session.overlay.clean_view);
            app.handle_key_release(KeyCode::ArrowLeft);
            tap_key(app, KeyCode::Enter);
            assert!(!app.session.overlay.clean_view);
            assert_quiet_tick(app);
            assert_quiet_tick(app);

            tap_key(app, KeyCode::KeyH);
            press(app, KeyCode::ArrowRight);
            assert!(!app.session.overlay.clean_view);
            for _ in 0..3 {
                app.handle_key_press(&|| {}, KeyCode::ArrowRight, true, ModifiersState::empty());
                assert_quiet_tick(app);
            }
            app.handle_key_release(KeyCode::ArrowRight);
            tap_key(app, KeyCode::ArrowRight);
            let frame = app.session.input.consume_logic_frame_input();
            assert_eq!(frame.key_bits, wolf_game::key::RIGHT);
            assert_eq!(frame.raw_keys.len(), 1);
        });
    }

    #[test]
    fn guard_hidden_mouse_drops_deferred_click_and_drag_until_release() {
        with_map("guard_mouse", |app| {
            let now = Instant::now();
            begin_deferred_left(app, now, false);
            pointer(app, mouse(MouseButton::Middle, ElementState::Pressed), now);
            pointer(app, mouse(MouseButton::Middle, ElementState::Released), now);
            pointer(app, motion(420.0), now);
            assert!(app.session.overlay.clean_view);
            assert_quiet_tick(app);
            assert_eq!(app.session.game.mouse, [-1, -1]);
            pointer(app, mouse(MouseButton::Left, ElementState::Pressed), now);
            assert!(!app.session.overlay.clean_view);
            pointer(app, motion(430.0), now);
            let later = now + Duration::from_secs(1);
            assert!(!app
                .session
                .input
                .update_mouse_hold(later, false, true, false));
            assert_quiet_tick(app);
            assert_eq!(app.session.game.mouse, [-1, -1]);
            pointer(app, mouse(MouseButton::Left, ElementState::Released), later);
            assert_quiet_tick(app);
            pointer(app, mouse(MouseButton::Left, ElementState::Pressed), later);
            pointer(app, mouse(MouseButton::Left, ElementState::Released), later);
            let click = app.session.input.consume_logic_frame_input();
            assert_eq!(
                (click.mouse_buttons, click.mouse_pos),
                (MOUSE_LEFT, [430, 30])
            );
            for button in [MouseButton::Right, MouseButton::Middle, MouseButton::Back] {
                tap_key(app, KeyCode::KeyH);
                pointer(app, mouse(button, ElementState::Pressed), later);
                pointer(app, mouse(button, ElementState::Released), later);
                assert!(!app.session.overlay.clean_view);
                assert_quiet_tick(app);
            }
        });
    }

    #[test]
    fn guard_hidden_touch_consumes_entire_gesture_even_across_dialogue_start() {
        with_map("guard_touch", |app| {
            let now = Instant::now();
            app.session.opts.touch_mode = true;
            app.session.config.dock_visible = true;
            app.session
                .handle_quick_dock_button(quick_dock::QuickDockButton::HideUi);
            assert!(app.session.overlay.clean_view);
            assert!(!app.session.quick_dock.visible);
            pointer(app, touch_at(1, TouchPhase::Started, -64, 288), now);
            pointer(app, touch(1, TouchPhase::Ended), now);
            assert!(app.session.overlay.clean_view);
            app.session.game.messages.push(wolf_game::Message {
                text: "still here".into(),
                face: None,
                frames: 0,
            });
            pointer(app, touch_at(2, TouchPhase::Started, 420, 210), now);
            assert!(!app.session.overlay.clean_view);
            assert_eq!(app.session.input.active_touch_count(), 0);
            assert!(app.session.quick_dock.visible);
            let later = now + Duration::from_secs(1);
            assert!(!app
                .session
                .input
                .update_touch_hold(later, false, true, false));
            pointer(app, touch_at(2, TouchPhase::Moved, -64, 210), later);
            pointer(app, touch(3, TouchPhase::Started), later);
            assert_quiet_tick(app);
            pointer(app, touch_at(2, TouchPhase::Ended, -64, 210), later);
            pointer(app, touch(3, TouchPhase::Ended), later);
            assert!(app.wake_touches.is_empty());
            assert!(!app.session.game.any_side_panel_open());
            assert_quiet_tick(app);
            assert!(app.session.game.message_active());
            for phase in [TouchPhase::Started, TouchPhase::Ended] {
                pointer(app, touch_at(2, phase, 420, 210), later);
            }
            let click = app.session.input.consume_logic_frame_input();
            assert_eq!(
                (click.mouse_buttons, click.mouse_pos),
                (MOUSE_LEFT, [420, 210])
            );
        });
    }

    #[test]
    fn guard_hidden_pad_requires_a_new_button_and_releases_skip_before_rearming() {
        with_map("guard_pad", |app| {
            let idle = Pad {
                connected: true,
                ..Pad::default()
            };
            let y = Pad { y: true, ..idle };
            pad_frame(app, y);
            pad_frame(app, y);
            let axes = Pad {
                right_stick: [1.0, 0.0],
                rt: 1.0,
                lt: 1.0,
                ..idle
            };
            pad_frame(app, axes);
            assert!(app.session.overlay.clean_view);
            assert!(!app.gamepad_router.cursor().is_visible());
            let chord = Pad {
                a: true,
                dpad_left: true,
                start: true,
                rb: true,
                ..axes
            };
            for pad in [chord, chord, axes, idle] {
                let frame = pad_frame(app, pad);
                assert_eq!(frame.mouse_buttons, 0);
                assert!(!app.session.overlay.clean_view);
                assert!(!app.session.overlay.any_blocking_overlay());
                assert!(!app.session.quick_dock.skip_active);
                assert!(!app.gamepad_router.cursor().is_visible());
                assert_quiet_tick(app);
            }
            pad_frame(app, y);
            pad_frame(app, Pad { x: true, ..idle });
            assert!(!app.session.overlay.clean_view);
            pad_frame(app, Pad { rt: 1.0, ..idle });
            assert!(app.session.quick_dock.skip_active);
        });
    }

    #[test]
    fn guard_stationary_mouse_cannot_select_yes_on_open_or_after_navigation() {
        with_map("guard_still", |app| {
            let over_yes = || WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: PhysicalPosition::new(417.0, 370.0),
            };
            let now = Instant::now();
            pointer(app, over_yes(), now);
            app.session.open_return_to_title_modal();
            pointer(app, over_yes(), now);
            tap_key(app, KeyCode::Enter);
            assert!(app.session.overlay.modal.is_none());
            assert_quiet_tick(app);
            assert!(
                !app.session.game.on_title_screen(),
                "mouse already over yes"
            );

            app.session.open_return_to_title_modal();
            pointer(app, motion(100.0), now);
            pointer(app, over_yes(), now);
            assert_eq!(app.session.overlay.modal.as_ref().unwrap().selected, 0);
            tap_key(app, KeyCode::ArrowRight);
            pointer(app, over_yes(), now);
            tap_key(app, KeyCode::Enter);
            assert!(app.session.overlay.modal.is_none());
            assert_quiet_tick(app);
            assert!(!app.session.game.on_title_screen(), "keyboard chose no");
        });
    }

    #[test]
    fn guard_held_direction_cannot_reselect_yes_but_settings_still_repeat() {
        with_map("guard_repeat", |app| {
            app.session.overlay.quick_settings.open();
            press(app, KeyCode::ArrowDown);
            let row = app.session.overlay.quick_settings.cursor;
            app.handle_key_press(&|| {}, KeyCode::ArrowDown, true, ModifiersState::empty());
            assert_ne!(app.session.overlay.quick_settings.cursor, row);
            app.handle_key_release(KeyCode::ArrowDown);
            app.session.overlay.quick_settings.close();

            app.session.open_return_to_title_modal();
            tap_key(app, KeyCode::ArrowLeft);
            press(app, KeyCode::ArrowRight);
            assert_eq!(app.session.overlay.modal.as_ref().unwrap().selected, 1);
            app.handle_key_press(&|| {}, KeyCode::ArrowRight, true, ModifiersState::empty());
            tap_key(app, KeyCode::Enter);
            app.handle_key_release(KeyCode::ArrowRight);
            assert!(app.session.overlay.modal.is_none());
            assert_quiet_tick(app);
            assert!(!app.session.game.on_title_screen());
        });
    }

    #[test]
    fn guard_existing_pad_cursor_waits_for_center_before_modal_navigation() {
        with_map("guard_pad_modal", |app| {
            let idle = Pad {
                connected: true,
                ..Pad::default()
            };
            let aim = Pad {
                right_stick: [1.0, 0.0],
                ..idle
            };
            app.gamepad_router
                .cursor_mut()
                .seed_position([405.0, 370.0]);
            pad_frame(app, aim);
            let cursor = app.gamepad_router.cursor();
            let [x, y] = cursor.position();
            assert!(cursor.is_visible());
            app.session.open_return_to_title_modal();
            assert!(app.session.overlay.modal.as_ref().unwrap().button_rects()[0].contains(x, y));
            for pad in [aim, aim, idle] {
                pad_frame(app, pad);
                assert!(!app.gamepad_router.cursor().is_visible());
                assert_eq!(app.session.overlay.modal.as_ref().unwrap().selected, 1);
            }
            let left = Pad {
                dpad_left: true,
                ..idle
            };
            pad_frame(app, left);
            assert_eq!(app.session.overlay.modal.as_ref().unwrap().selected, 0);
            let right = Pad {
                dpad_right: true,
                ..idle
            };
            pad_frame(app, right);
            tap_key(app, KeyCode::Enter);
            assert!(app.session.overlay.modal.is_none());
            assert_quiet_tick(app);
            assert!(!app.session.game.on_title_screen());
        });
    }

    #[test]
    fn guard_return_to_title_hover_no_then_enter_stays_on_map() {
        with_map("guard_modal", |app| {
            app.session.open_return_to_title_modal();
            for code in [KeyCode::ArrowUp, KeyCode::ArrowDown] {
                tap_key(app, code);
                assert_eq!(
                    app.session
                        .overlay
                        .modal
                        .as_ref()
                        .unwrap()
                        .confirm_selected(),
                    ModalDecision::Cancel
                );
            }
            tap_key(app, KeyCode::ArrowLeft);
            assert_eq!(
                app.session
                    .overlay
                    .modal
                    .as_ref()
                    .unwrap()
                    .confirm_selected(),
                ModalDecision::Confirm
            );
            pointer(
                app,
                WindowEvent::CursorMoved {
                    device_id: DeviceId::dummy(),
                    position: PhysicalPosition::new(607.0, 370.0),
                },
                Instant::now(),
            );
            assert_eq!(
                app.session
                    .overlay
                    .modal
                    .as_ref()
                    .unwrap()
                    .confirm_selected(),
                ModalDecision::Cancel
            );
            tap_key(app, KeyCode::Enter);
            assert!(app.session.overlay.modal.is_none());
            assert_quiet_tick(app);
            assert!(!app.session.game.on_title_screen());
            app.session.open_return_to_title_modal();
            tap_key(app, KeyCode::ArrowRight);
            tap_key(app, KeyCode::Enter);
            app.session.step_logic_only(true);
            assert!(app.session.game.on_title_screen());
        });
    }

    #[test]
    fn guard_modal_ignores_black_bars_and_activates_touch_only_on_valid_tap() {
        with_map("guard_modal_touch", |app| {
            let now = Instant::now();
            app.session.open_return_to_title_modal();
            for (x, y) in [(-64, 288), (1024, 288), (512, -1), (512, 576)] {
                pointer(app, touch_at(1, TouchPhase::Started, x, y), now);
                pointer(app, touch_at(1, TouchPhase::Ended, x, y), now);
                assert!(app.session.overlay.modal.is_some());
                assert_eq!(app.session.input.active_touch_count(), 0);
            }
            pointer(app, touch_at(1, TouchPhase::Started, 0, 20), now);
            pointer(app, touch_at(1, TouchPhase::Ended, -2, 20), now);
            pointer(app, touch_at(2, TouchPhase::Started, 417, 370), now);
            assert_eq!(app.session.overlay.modal.as_ref().unwrap().selected, 0);
            pointer(app, touch_at(2, TouchPhase::Moved, 510, 370), now);
            pointer(app, touch_at(2, TouchPhase::Ended, 417, 370), now);
            assert!(app.session.overlay.modal.is_some());
            pointer(app, touch_at(3, TouchPhase::Started, 607, 370), now);
            assert_eq!(app.session.overlay.modal.as_ref().unwrap().selected, 1);
            pointer(app, touch_at(3, TouchPhase::Ended, 607, 370), now);
            assert!(app.session.overlay.modal.is_none());
            assert_quiet_tick(app);
            assert!(!app.session.game.on_title_screen());
        });
    }

    #[test]
    fn cancelled_or_dragged_modal_touch_restores_keyboard_focus() {
        with_map("guard_modal_touch_focus", |app| {
            let now = Instant::now();
            app.session.open_return_to_title_modal();
            pointer(app, touch_at(1, TouchPhase::Started, 417, 370), now);
            assert_eq!(app.session.overlay.modal.as_ref().unwrap().selected, 0);
            pointer(app, touch_at(1, TouchPhase::Cancelled, 417, 370), now);
            let modal = app.session.overlay.modal.as_ref().unwrap();
            assert_eq!(modal.selected, 1);
            assert_eq!(modal.hover_button, Some(0));
            assert_eq!(modal.confirm_selected(), ModalDecision::Cancel);

            pointer(app, touch_at(2, TouchPhase::Started, 417, 370), now);
            pointer(app, touch_at(2, TouchPhase::Moved, 700, 370), now);
            pointer(app, touch_at(2, TouchPhase::Ended, 700, 370), now);
            let modal = app.session.overlay.modal.as_ref().unwrap();
            assert_eq!(modal.selected, 1);
            assert_eq!(modal.confirm_selected(), ModalDecision::Cancel);
        });
    }

    #[test]
    fn guard_modal_keeps_three_button_navigation_and_target_selection() {
        use crate::ui_state::ModalState;
        with_pointer_app("guard_more_buttons", |app| {
            app.session.overlay.modal = Some(ModalState::new(ModalKind::TitleLoadSlot { slot: 1 }));
            tap_key(app, KeyCode::ArrowUp);
            assert_eq!(
                app.session
                    .overlay
                    .modal
                    .as_ref()
                    .unwrap()
                    .confirm_selected(),
                ModalDecision::Secondary
            );
            tap_key(app, KeyCode::ArrowRight);
            assert_eq!(
                app.session
                    .overlay
                    .modal
                    .as_ref()
                    .unwrap()
                    .confirm_selected(),
                ModalDecision::Cancel
            );
            app.session.overlay.modal = Some(ModalState::new(ModalKind::SelectSavImportTarget {
                source_path: "test.sav".into(),
                target_index: 0,
            }));
            tap_key(app, KeyCode::ArrowDown);
            let modal = app.session.overlay.modal.as_ref().unwrap();
            assert_eq!(modal.confirm_selected(), ModalDecision::Cancel);
            assert!(matches!(
                modal.kind,
                ModalKind::SelectSavImportTarget {
                    target_index: 1,
                    ..
                }
            ));
        });
    }

    #[test]
    fn mixed_pointer_takeover_releases_virtual_buttons_until_lift() {
        use wolf_game::key;
        with_pointer_app("mixed_pointer", |app| {
            let idle = Pad {
                connected: true,
                ..Pad::default()
            };
            let at = Instant::now();
            for (held, button, mask, edge) in [
                (
                    Pad { a: true, ..idle },
                    MouseButton::Left,
                    MOUSE_LEFT,
                    key::OK,
                ),
                (
                    Pad { rb: true, ..idle },
                    MouseButton::Left,
                    MOUSE_LEFT,
                    key::OK,
                ),
                (
                    Pad { lt: 1.0, ..idle },
                    MouseButton::Right,
                    MOUSE_RIGHT,
                    key::CANCEL,
                ),
            ] {
                let aim = Pad {
                    right_stick: [1.0, 0.0],
                    ..held
                };
                pointer(app, motion(55.0), at);
                assert_eq!(pad_frame(app, aim).mouse_buttons, mask);
                assert_eq!(pad_frame(app, held).mouse_buttons, mask);
                pointer(app, motion(70.0), at);
                let released = pad_frame(app, held);
                assert!(!app.gamepad_router.cursor().is_visible());
                assert_eq!(released.mouse_pos, [70, 30]);
                assert_eq!(released.mouse_buttons, 0);
                pointer(app, mouse(button, ElementState::Pressed), at);
                let click = pad_frame(app, held);
                assert_eq!(click.mouse_pos, [70, 30]);
                assert_eq!(
                    key::mouse_bits(click.mouse_buttons, released.mouse_buttons),
                    edge
                );
                pointer(app, mouse(button, ElementState::Released), at);
                assert_eq!(pad_frame(app, held).mouse_buttons, 0);
                assert_eq!(pad_frame(app, idle).mouse_buttons, 0);

                assert_eq!(pad_frame(app, aim).mouse_buttons, mask);
                pointer(app, mouse(button, ElementState::Pressed), at);
                assert!(!app.gamepad_router.cursor().is_visible());
                pointer(app, mouse(button, ElementState::Released), at);
                pointer(app, motion(90.0), at);
                let released = pad_frame(app, held);
                assert_eq!(released.mouse_buttons, 0);
                let click = pad_frame(app, held);
                assert_eq!(click.mouse_pos, [70, 30]);
                assert_eq!(
                    key::mouse_bits(click.mouse_buttons, released.mouse_buttons),
                    edge
                );
                assert_eq!(pad_frame(app, held).mouse_buttons, 0);
                assert_eq!(pad_frame(app, idle).mouse_buttons, 0);

                assert_eq!(pad_frame(app, aim).mouse_buttons, mask);
                pointer(app, touch(1, TouchPhase::Started), at);
                assert!(!app.gamepad_router.cursor().is_visible());
                assert_eq!(pad_frame(app, held).mouse_buttons, 0);
                pointer(app, touch(1, TouchPhase::Ended), at);
                let tap = pad_frame(app, held);
                assert_eq!(tap.mouse_buttons, MOUSE_LEFT);
                assert_eq!(tap.mouse_pos, [512, 288]);
                assert_eq!(pad_frame(app, idle).mouse_buttons, 0);
            }
        });
    }

    fn begin_deferred_left(app: &mut DesktopApp, at: Instant, keep_held: bool) -> Pad {
        let held = Pad {
            connected: true,
            rb: true,
            ..Pad::default()
        };
        pointer(app, motion(55.0), at);
        let aim = Pad {
            right_stick: [1.0, 0.0],
            ..held
        };
        assert_eq!(pad_frame(app, aim).mouse_buttons, MOUSE_LEFT);
        pointer(app, motion(70.0), at);
        pointer(app, mouse(MouseButton::Left, ElementState::Pressed), at);
        if !keep_held {
            pointer(app, mouse(MouseButton::Left, ElementState::Released), at);
        }
        let gap = pad_frame(app, held);
        assert_eq!((gap.mouse_buttons, gap.mouse_pos), (0, [70, 30]));
        held
    }

    #[test]
    fn mixed_deferred_clicks_preserve_adjacent_button_positions() {
        use wolf_game::key;
        with_pointer_app("ordered_takeover", |app| {
            for keep_held in [false, true] {
                let at = Instant::now();
                let held = begin_deferred_left(app, at, keep_held);
                let at = at + Duration::from_millis(17);
                pointer(app, motion(90.0), at);
                pointer(app, mouse(MouseButton::Right, ElementState::Pressed), at);
                if !keep_held {
                    pointer(app, mouse(MouseButton::Right, ElementState::Released), at);
                }
                let left = pad_frame(app, held);
                assert_eq!((left.mouse_buttons, left.mouse_pos), (MOUSE_LEFT, [70, 30]));
                assert_eq!(key::mouse_bits(left.mouse_buttons, 0), key::OK);
                pointer(app, motion(110.0), at);
                let right = pad_frame(app, held);
                let buttons = if keep_held {
                    MOUSE_LEFT | MOUSE_RIGHT
                } else {
                    MOUSE_RIGHT
                };
                assert_eq!((right.mouse_buttons, right.mouse_pos), (buttons, [90, 30]));
                assert_eq!(
                    key::mouse_bits(right.mouse_buttons, left.mouse_buttons),
                    key::CANCEL
                );
                if keep_held {
                    assert_eq!(pad_frame(app, held).mouse_buttons, buttons);
                    pointer(app, mouse(MouseButton::Left, ElementState::Released), at);
                    assert_eq!(pad_frame(app, held).mouse_buttons, MOUSE_RIGHT);
                    pointer(app, mouse(MouseButton::Right, ElementState::Released), at);
                }
                pointer(app, mouse(MouseButton::Right, ElementState::Pressed), at);
                pointer(app, mouse(MouseButton::Right, ElementState::Released), at);
                let gap = pad_frame(app, held);
                assert_eq!(gap.mouse_buttons, 0);
                let again = pad_frame(app, held);
                assert_eq!(
                    (again.mouse_buttons, again.mouse_pos),
                    (MOUSE_RIGHT, [110, 30])
                );
                assert_eq!(
                    key::mouse_bits(again.mouse_buttons, gap.mouse_buttons),
                    key::CANCEL
                );
                assert_eq!(pad_frame(app, Pad { rb: false, ..held }).mouse_buttons, 0);
            }
        });
    }

    #[test]
    fn mixed_deferred_clicks_separate_repeated_presses_and_reset_on_focus_loss() {
        with_pointer_app("repeat_takeover", |app| {
            let at = Instant::now();
            let held = begin_deferred_left(app, at, false);
            for x in [90.0, 110.0] {
                pointer(app, motion(x), at);
                pointer(app, mouse(MouseButton::Left, ElementState::Pressed), at);
                pointer(app, mouse(MouseButton::Left, ElementState::Released), at);
            }
            let first = pad_frame(app, held);
            assert_eq!(
                (first.mouse_buttons, first.mouse_pos),
                (MOUSE_LEFT, [70, 30])
            );
            assert_eq!(pad_frame(app, held).mouse_buttons, 0);
            let second = pad_frame(app, held);
            assert_eq!(
                (second.mouse_buttons, second.mouse_pos),
                (MOUSE_LEFT, [90, 30])
            );
            app.reset_window_input();
            for _ in 0..3 {
                assert_eq!(pad_frame(app, Pad { rb: false, ..held }).mouse_buttons, 0);
            }
        });
    }

    #[test]
    fn mixed_pointer_takeover_preserves_real_held_and_latched_clicks() {
        with_pointer_app("mixed_clicks", |app| {
            let at = Instant::now();
            let pad = Pad {
                connected: true,
                right_stick: [1.0, 0.0],
                rb: true,
                ..Pad::default()
            };
            pointer(app, motion(55.0), at);
            pointer(app, mouse(MouseButton::Left, ElementState::Pressed), at);
            assert_eq!(pad_frame(app, pad).mouse_buttons, MOUSE_LEFT);
            pointer(app, mouse(MouseButton::Right, ElementState::Pressed), at);
            pointer(app, mouse(MouseButton::Right, ElementState::Released), at);
            pointer(app, motion(70.0), at);
            let held = Pad {
                right_stick: [0.0; 2],
                ..pad
            };
            let frame = pad_frame(app, held);
            assert_eq!(frame.mouse_buttons, MOUSE_LEFT | MOUSE_RIGHT);
            assert_eq!(frame.mouse_pos, [55, 30]);
            let frame = pad_frame(app, Pad { rb: false, ..held });
            assert_eq!(frame.mouse_buttons, MOUSE_LEFT);
            assert_eq!(frame.mouse_pos, [70, 30]);
            pointer(app, mouse(MouseButton::Left, ElementState::Released), at);
            assert_eq!(pad_frame(app, Pad::default()).mouse_buttons, 0);
        });
    }

    fn logic_wake(app: &mut DesktopApp) -> crate::perf_stats::InputWakeReport {
        app.session
            .step_logic_only(std::mem::take(&mut app.had_input_since_step));
        app.session.build_bench_report().input_wake
    }

    #[test]
    fn ignored_mouse_buttons_do_not_start_or_backdate_input_latency() {
        with_pointer_app("mouse_latency", |app| {
            app.last_cursor = [55, 30];
            let now = Instant::now();
            let old = now - Duration::from_secs(60);
            for button in [
                MouseButton::Back,
                MouseButton::Forward,
                MouseButton::Other(6),
            ] {
                for state in [ElementState::Pressed, ElementState::Released] {
                    pointer(app, mouse(button, state), old);
                    assert_eq!(logic_wake(app).samples, 0);
                }
            }
            pointer(app, mouse(MouseButton::Back, ElementState::Pressed), old);
            pointer(
                app,
                mouse(MouseButton::Left, ElementState::Pressed),
                now - Duration::from_secs(1),
            );
            let report = logic_wake(app);
            assert_eq!(report.samples, 1);
            assert!((1_000_000..60_000_000).contains(&report.max_us.unwrap()));
            pointer(app, mouse(MouseButton::Left, ElementState::Released), now);
            assert_eq!(logic_wake(app).samples, 2);
        });
    }

    #[test]
    fn orphan_and_replaced_touches_do_not_start_or_backdate_input_latency() {
        with_pointer_app("touch_latency", |app| {
            let now = Instant::now();
            let old = now - Duration::from_secs(60);
            pointer(app, touch(1, TouchPhase::Started), old);
            app.reset_window_input();
            for phase in [TouchPhase::Moved, TouchPhase::Ended] {
                pointer(app, touch(1, phase), old);
                assert_eq!(logic_wake(app).samples, 0);
            }
            pointer(app, touch(7, TouchPhase::Moved), old);
            pointer(
                app,
                touch(2, TouchPhase::Started),
                now - Duration::from_secs(1),
            );
            let report = logic_wake(app);
            assert_eq!(report.samples, 1);
            assert!((1_000_000..60_000_000).contains(&report.max_us.unwrap()));
            for phase in [TouchPhase::Moved, TouchPhase::Ended] {
                pointer(app, touch(3, phase), now);
                assert_eq!(logic_wake(app).samples, 1);
            }
            pointer(app, touch(2, TouchPhase::Moved), now);
            assert_eq!(logic_wake(app).samples, 2);
            app.session.overlay.quick_settings.open = true;
            pointer(app, touch(2, TouchPhase::Ended), now);
            assert_eq!(logic_wake(app).samples, 2);
            assert_eq!(app.session.input.active_touch_count(), 0);
            assert!(app.session.overlay.quick_settings.open);
            pointer(app, touch(4, TouchPhase::Started), now);
            assert_eq!(logic_wake(app).samples, 3);
            pointer(app, touch(4, TouchPhase::Ended), now);
            assert_eq!(logic_wake(app).samples, 4);
        });
    }

    #[test]
    fn touch_quick_dock_timeout_passes_next_map_tap_and_respects_visibility() {
        use TouchPhase::{Ended, Started};
        with_pointer_app("touch_dock_timeout", |app| {
            let now = Instant::now();
            app.session.opts.touch_mode = true;
            let map = app.session.game.current_map.clone().expect("boot map");
            let _ = app.session.game.start_pages(&map, None);
            app.session.sync_quick_dock_state();
            assert!(app.session.quick_dock.visible);
            for phase in [Started, Ended] {
                pointer(app, touch_at(1, phase, 970.0, 130.0), now);
            }
            assert!(app.session.quick_dock.expanded);
            assert_eq!(
                app.session.input.consume_logic_frame_input().mouse_buttons,
                0
            );
            let later = now + Duration::from_secs(7);
            for phase in [Started, Ended] {
                pointer(app, touch(2, phase), later);
            }
            assert!(!app.session.quick_dock.expanded);
            let tap = app.session.input.consume_logic_frame_input();
            assert_eq!((tap.mouse_buttons, tap.mouse_pos), (MOUSE_LEFT, [512, 288]));
            app.session.config.dock_visible = false;
            app.session.sync_quick_dock_state();
            for phase in [Started, Ended] {
                pointer(app, touch_at(3, phase, 970.0, 130.0), later);
            }
            assert!(!app.session.quick_dock.expanded);
            let tap = app.session.input.consume_logic_frame_input();
            assert_eq!((tap.mouse_buttons, tap.mouse_pos), (MOUSE_LEFT, [970, 130]));
        });
    }

    #[test]
    fn touch_choice_drag_reaches_wolf_cursor_with_full_signed_notches() {
        use wolf_format::command::{Command, Slot, Tail};
        use wolf_vm::program::Program;
        use TouchPhase::{Ended, Moved, Started};

        with_pointer_app("touch_choice_wheel", |app| {
            let now = Instant::now();
            // Game::frame removes orphan prompts without a waiting opcode 102.
            let cmd = |opcode, arg: Option<i32>, strings| {
                Slot::Command(Box::new(Command {
                    param_count: 1 + u8::from(arg.is_some()),
                    opcode,
                    params: arg.into_iter().flat_map(i32::to_le_bytes).collect(),
                    branch_depth: 0,
                    strings,
                    tail: Tail::None,
                }))
            };
            let options = (1..=5).map(|i| i.to_string()).collect();
            let mut slots = vec![cmd(102, Some(5), options)];
            slots.extend((2..=6).map(|case| cmd(401, Some(case), vec![])));
            slots.push(cmd(499, None, vec![]));
            let program = Program::from_slots(1, "choices", slots);
            app.session
                .game
                .vm
                .start_program(Arc::new(program))
                .unwrap();
            app.session.step_logic_only(false);
            assert!(app.session.game.choices_active());
            assert_eq!(app.session.game.choice_cursor(), 0);
            pointer(app, touch_at(1, Started, 512.0, 200.0), now);
            pointer(app, touch_at(1, Moved, 514.0, 250.0), now);
            pointer(app, touch_at(1, Moved, 514.0, 300.0), now);
            pointer(app, touch_at(1, Ended, 514.0, 300.0), now);
            app.session.step_logic_only(true);
            assert_eq!(app.session.game.choice_cursor(), 2);
            assert_eq!(app.session.game.mouse_buttons, 0);
            assert!(app.session.game.choices_active());

            pointer(app, touch_at(2, Started, 512.0, 300.0), now);
            pointer(app, touch_at(2, Moved, 512.0, 253.0), now);
            app.session.step_logic_only(true);
            assert_eq!(app.session.game.choice_cursor(), 2);
            pointer(app, touch_at(2, Moved, 512.0, 250.0), now);
            app.session.step_logic_only(true);
            assert_eq!(app.session.game.choice_cursor(), 1);
            pointer(app, touch_at(2, Moved, 512.0, 204.0), now);
            pointer(app, touch_at(2, Ended, 512.0, 300.0), now);
            app.session.step_logic_only(true);
            assert_eq!(app.session.game.choice_cursor(), 0);
            assert_eq!(app.session.game.mouse_buttons, 0);
            assert!(app.session.game.choices_active());
        });
    }

    #[test]
    fn touch_choice_drag_cancellation_and_edge_swipe_are_exclusive() {
        use TouchPhase::{Cancelled, Ended, Moved, Started};
        with_pointer_app("touch_choice_cancel", |app| {
            let now = Instant::now();
            app.session.game.choices = Some(wolf_game::Choices {
                options: vec!["A".into(), "B".into()],
                sources: vec![0, 1],
                frames: 1,
            });
            pointer(app, touch_at(1, Started, 20.0, 200.0), now);
            assert!(app.edge_swipe.is_tracking());
            pointer(app, touch_at(1, Moved, 20.0, 300.0), now);
            assert!(!app.edge_swipe.is_tracking());
            pointer(app, touch_at(1, Moved, 240.0, 300.0), now);
            let snap = app.session.input.consume_logic_frame_input();
            assert_eq!((snap.wheel_delta, snap.mouse_buttons), (-2, 0));
            pointer(app, touch_at(1, Ended, 240.0, 300.0), now);

            for (x1, x2) in [(20.0, 512.0), (512.0, 20.0)] {
                pointer(app, touch_at(1, Started, x1, 200.0), now);
                pointer(app, touch_at(2, Started, x2, 200.0), now);
                assert!(!app.edge_swipe.is_tracking());
                pointer(app, touch_at(2, Ended, x2, 200.0), now);
                pointer(app, touch_at(1, Moved, x1, 300.0), now);
                pointer(app, touch_at(1, Ended, x1, 300.0), now);
                let snap = app.session.input.consume_logic_frame_input();
                assert_eq!((snap.wheel_delta, snap.mouse_buttons), (0, 0));
            }

            app.session.input.accumulate_wheel(1);
            pointer(app, touch(1, Started), now);
            pointer(app, touch_at(1, Moved, 512.0, 388.0), now);
            app.route_pointer_event(touch(1, Cancelled), now, &|| unreachable!(), |_, _| None);
            assert_eq!(app.session.input.active_touch_count(), 0);
            assert_eq!(app.session.input.consume_logic_frame_input().wheel_delta, 1);
            pointer(app, touch(1, Started), now);
            pointer(app, touch_at(1, Moved, 512.0, 388.0), now);
            app.reset_window_input();
            pointer(app, touch(1, Ended), now);
            let snap = app.session.input.consume_logic_frame_input();
            assert_eq!((snap.wheel_delta, snap.mouse_buttons), (0, 0));
        });
    }

    #[test]
    fn touch_choice_drag_respects_dock_dialogue_and_overlay_ownership() {
        use TouchPhase::{Ended, Moved, Started};
        with_pointer_app("touch_choice_ownership", |app| {
            let now = Instant::now();
            app.session.game.choices = None;
            app.session.game.messages.push(wolf_game::Message {
                text: "A".into(),
                face: None,
                frames: 1,
            });
            let drag = |app: &mut DesktopApp, x: f64| {
                pointer(app, touch_at(1, Started, x, 130.0), now);
                pointer(app, touch_at(1, Moved, x, 230.0), now);
                pointer(app, touch_at(1, Ended, x, 230.0), now);
                let snap = app.session.input.consume_logic_frame_input();
                assert_eq!((snap.wheel_delta, snap.mouse_buttons), (0, 0));
            };
            drag(app, 512.0);
            app.session.game.choices = Some(wolf_game::Choices {
                options: vec!["A".into(), "B".into()],
                sources: vec![0, 1],
                frames: 1,
            });
            app.session.quick_dock.visible = true;
            drag(app, 970.0);
            assert!(app.session.quick_dock.expanded);
            app.session.quick_dock.reset_input();
            app.session.overlay.backlog.open = true;
            drag(app, 512.0);
            assert!(app.session.overlay.backlog.open);
        });
    }

    #[test]
    fn touch_root_title_menu_drag_preselects_without_confirming() {
        use wolf_format::command::{Command, Slot, Tail};
        use wolf_vm::program::Program;
        use TouchPhase::{Ended, Moved, Started};

        with_pointer_app("touch_root_title_drag", |app| {
            let now = Instant::now();
            let cmd = |opcode, arg: Option<i32>, strings| {
                Slot::Command(Box::new(Command {
                    param_count: 1 + u8::from(arg.is_some()),
                    opcode,
                    params: arg.into_iter().flat_map(i32::to_le_bytes).collect(),
                    branch_depth: 0,
                    strings,
                    tail: Tail::None,
                }))
            };
            let options = vec!["menu1".into(), "menu2".into(), "menu3".into()];
            let mut slots = vec![cmd(102, Some(3), options)];
            slots.extend((2..=4).map(|case| cmd(401, Some(case), vec![])));
            slots.push(cmd(499, None, vec![]));
            let program = Program::from_slots(42, "title_menu", slots);
            app.session
                .game
                .vm
                .start_program(Arc::new(program))
                .unwrap();
            app.session.step_logic_only(false);
            assert!(app.session.game.is_on_root_title_menu());
            assert_eq!(app.session.game.choice_cursor(), 0);

            // Drag down 100 px -> move cursor 0 -> 2 without confirming or double-tap cancel.
            pointer(app, touch_at(1, Started, 120.0, 400.0), now);
            pointer(app, touch_at(1, Moved, 120.0, 450.0), now);
            pointer(app, touch_at(1, Moved, 120.0, 500.0), now);
            pointer(app, touch_at(1, Ended, 120.0, 500.0), now);
            app.session.step_logic_only(true);
            assert_eq!(app.session.game.choice_cursor(), 2);
            assert_eq!(app.session.game.vm.vars.get_sys(20), 2);
            assert_eq!(app.session.game.mouse_buttons, 0);
            assert!(app.session.game.is_on_root_title_menu());

            // Drag up 50 px -> move cursor 2 -> 1 without confirming.
            pointer(app, touch_at(2, Started, 120.0, 480.0), now);
            pointer(app, touch_at(2, Moved, 120.0, 430.0), now);
            pointer(app, touch_at(2, Ended, 120.0, 430.0), now);
            app.session.step_logic_only(true);
            assert_eq!(app.session.game.choice_cursor(), 1);
            assert_eq!(app.session.game.vm.vars.get_sys(20), 1);
            assert_eq!(app.session.game.mouse_buttons, 0);
            assert!(app.session.game.is_on_root_title_menu());

            // Sub-step drag >= TOUCH_TAP_MAX_MOVE (30 px) cancels tap and keeps preselection.
            pointer(app, touch_at(3, Started, 120.0, 430.0), now);
            pointer(app, touch_at(3, Moved, 120.0, 460.0), now);
            pointer(app, touch_at(3, Ended, 120.0, 460.0), now);
            app.session.step_logic_only(true);
            assert_eq!(app.session.game.choice_cursor(), 1);
            assert_eq!(app.session.game.mouse_buttons, 0);
            assert!(app.session.game.is_on_root_title_menu());
        });
    }

    #[test]
    fn touch_save_grid_vertical_preselect_and_horizontal_page_swipe() {
        use wolf_format::command::{Command, Slot, Tail};
        use wolf_vm::program::Program;
        use TouchPhase::{Cancelled, Ended, Moved, Started};

        with_pointer_app("touch_save_grid_swipe", |app| {
            let now = Instant::now();
            let cmd = |opcode, arg: i32| {
                Slot::Command(Box::new(Command {
                    param_count: 2,
                    opcode,
                    params: arg.to_le_bytes().to_vec(),
                    branch_depth: 0,
                    strings: vec![],
                    tail: Tail::None,
                }))
            };
            let mut program = Program::from_slots(131, "save_grid", vec![cmd(180, 10_000)]);
            program.self_base = wolf_vm::program::COMMON_SELF_BASE;
            let inst = app
                .session
                .game
                .vm
                .start_program(Arc::new(program))
                .unwrap();
            app.session.game.vm.set_instance_self_var(inst, 626, 4);
            app.session.game.vm.set_instance_self_var(inst, 627, 4);
            app.session.game.vm.set_instance_self_var(inst, 610, 0);
            app.session.game.vm.set_instance_self_var(inst, 611, 0);
            assert!(app.session.game.save_grid_open());

            // 1. Vertical swipe steps row 0 -> 2 and back to 1 without emitting a click.
            pointer(app, touch_at(1, Started, 320.0, 200.0), now);
            pointer(app, touch_at(1, Moved, 322.0, 250.0), now);
            pointer(app, touch_at(1, Moved, 322.0, 300.0), now);
            assert_eq!(app.session.game.save_grid_row(), Some(2));
            pointer(app, touch_at(1, Ended, 322.0, 300.0), now);
            let snap = app.session.input.consume_logic_frame_input();
            assert_eq!((snap.mouse_buttons, snap.wheel_delta), (0, 0));

            pointer(app, touch_at(2, Started, 320.0, 300.0), now);
            pointer(app, touch_at(2, Moved, 320.0, 250.0), now);
            assert_eq!(app.session.game.save_grid_row(), Some(1));
            pointer(app, touch_at(2, Ended, 320.0, 250.0), now);
            assert_eq!(
                app.session.input.consume_logic_frame_input().mouse_buttons,
                0
            );

            // 2. Horizontal left swipe turns pages 0 -> 1 -> 2 -> 3 (one page per gesture).
            for target_page in [1, 2, 3] {
                pointer(
                    app,
                    touch_at(10 + target_page as u64, Started, 500.0, 260.0),
                    now,
                );
                pointer(
                    app,
                    touch_at(10 + target_page as u64, Moved, 430.0, 262.0),
                    now,
                );
                assert_eq!(app.session.game.save_grid_page(), Some(target_page));
                // Continuing the same drag must not skip another page.
                pointer(
                    app,
                    touch_at(10 + target_page as u64, Moved, 200.0, 262.0),
                    now,
                );
                assert_eq!(app.session.game.save_grid_page(), Some(target_page));
                pointer(
                    app,
                    touch_at(10 + target_page as u64, Ended, 200.0, 262.0),
                    now,
                );
                assert_eq!(
                    app.session.input.consume_logic_frame_input().mouse_buttons,
                    0
                );
            }
            // Swiping left on page 3 stays clamped at page 3.
            pointer(app, touch_at(20, Started, 500.0, 260.0), now);
            pointer(app, touch_at(20, Moved, 400.0, 260.0), now);
            assert_eq!(app.session.game.save_grid_page(), Some(3));
            pointer(app, touch_at(20, Ended, 400.0, 260.0), now);
            assert_eq!(
                app.session.input.consume_logic_frame_input().mouse_buttons,
                0
            );

            // 3. Horizontal right swipe turns pages 3 -> 2 -> 1 -> 0.
            for target_page in [2, 1, 0] {
                pointer(
                    app,
                    touch_at(30 + target_page as u64, Started, 240.0, 260.0),
                    now,
                );
                pointer(
                    app,
                    touch_at(30 + target_page as u64, Moved, 320.0, 262.0),
                    now,
                );
                assert_eq!(app.session.game.save_grid_page(), Some(target_page));
                pointer(
                    app,
                    touch_at(30 + target_page as u64, Ended, 320.0, 262.0),
                    now,
                );
                assert_eq!(
                    app.session.input.consume_logic_frame_input().mouse_buttons,
                    0
                );
            }

            // 4. Second finger cancels save-grid drag cleanly.
            pointer(app, touch_at(40, Started, 400.0, 260.0), now);
            pointer(app, touch_at(41, Started, 480.0, 260.0), now);
            pointer(app, touch_at(41, Ended, 480.0, 260.0), now);
            pointer(app, touch_at(40, Moved, 280.0, 260.0), now);
            assert_eq!(app.session.game.save_grid_page(), Some(0));
            pointer(app, touch_at(40, Ended, 280.0, 260.0), now);
            assert_eq!(
                app.session.input.consume_logic_frame_input().mouse_buttons,
                0
            );

            // 5. Off-screen cancel resets drag state without paging or clicking.
            pointer(app, touch_at(50, Started, 400.0, 260.0), now);
            pointer(app, touch_at(50, Moved, 390.0, 260.0), now);
            app.route_pointer_event(touch(50, Cancelled), now, &|| unreachable!(), |_, _| None);
            assert_eq!(app.session.input.active_touch_count(), 0);
            assert!(!app.session.input.save_grid_drag_active());
            assert_eq!(app.session.game.save_grid_page(), Some(0));
        });
    }

    #[test]
    fn touch_latency_tracks_current_dock_or_game_contacts_only() {
        with_pointer_app("touch_ownership", |app| {
            let now = Instant::now();
            let expired = now - crate::input::ORPHAN_TOUCH_TIMEOUT - Duration::from_secs(1);
            pointer(app, touch(1, TouchPhase::Started), expired);
            assert_eq!(logic_wake(app).samples, 1);
            pointer(app, touch(1, TouchPhase::Ended), now);
            assert_eq!(logic_wake(app).samples, 1);

            pointer(app, touch(2, TouchPhase::Started), now);
            assert_eq!(logic_wake(app).samples, 2);
            app.session.overlay.quick_settings.open = true;
            pointer(app, touch(2, TouchPhase::Moved), now);
            pointer(app, touch(2, TouchPhase::Ended), now);
            assert_eq!(logic_wake(app).samples, 2);
            assert_eq!(app.session.input.active_touch_count(), 0);

            app.session.overlay.quick_settings.open = false;
            app.session.quick_dock.visible = true;
            for (phase, count) in [
                (TouchPhase::Started, 3),
                (TouchPhase::Moved, 4),
                (TouchPhase::Ended, 5),
            ] {
                let WindowEvent::Touch(mut contact) = touch(3, phase) else {
                    unreachable!()
                };
                contact.location = PhysicalPosition::new(970.0, 130.0);
                pointer(app, WindowEvent::Touch(contact), now);
                assert_eq!(logic_wake(app).samples, count);
                assert_eq!(app.session.input.active_touch_count(), 0);
            }
            assert!(!app.session.quick_dock.owns_touch(3));
        });
    }

    #[test]
    fn reset_pointer_cannot_cancel_background_progress_recovery() {
        use crate::ui_state::ModalState;
        let root =
            crate::session::create_synthetic_bootable_data_root_for_tests("pointer_recovery");
        let save_dir = root.join("Save");
        std::fs::create_dir_all(&save_dir).expect("save dir");
        let opts = LaunchOptions {
            data_root: Some(root.clone()),
            save_dir: Some(save_dir.clone()),
            config_dir: Some(root.join("cfg")),
            no_audio: true,
            input_mode: crate::input::DesktopInputMode::KeyboardMouse,
            ..LaunchOptions::default()
        };
        let session = ShellSession::open(&opts, false).expect("session");
        let mut app = DesktopApp::new(session);
        let path = save_dir.join(crate::ui_state::BG_RESUME_FILENAME);
        std::fs::write(&path, b"isolated snapshot").expect("snapshot");
        app.session.overlay.modal = Some(ModalState::new(ModalKind::RecoverBgResume {
            path: path.clone(),
        }));
        app.reset_window_input();
        assert_eq!(app.last_cursor, [-1, -1]);
        let pos = app.last_cursor;
        assert!(app.shell_input(&|| {}).handle_shell_left_click(pos));
        assert!(matches!(
            app.session.overlay.modal.as_ref().map(|m| &m.kind),
            Some(ModalKind::RecoverBgResume { .. })
        ));
        assert!(path.is_file());
        assert!(app.shell_input(&|| {}).handle_shell_left_click([0, 0]));
        assert!(app.session.overlay.modal.is_none());
        assert!(!path.exists());
        app.session.shutdown_clean();
        drop(app);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn held_action_keys_and_synthetic_focus_presses_cannot_activate_a_new_panel() {
        for key in [
            KeyCode::Enter,
            KeyCode::KeyZ,
            KeyCode::Escape,
            KeyCode::Space,
            KeyCode::F2,
        ] {
            let code = PhysicalKey::Code(key);
            assert!(accept_key_press(code, false, false));
            assert!(!accept_key_press(code, true, false));
            assert!(!accept_key_press(code, false, true));
        }
        assert!(accept_key_press(
            PhysicalKey::Code(KeyCode::ArrowDown),
            false,
            true
        ));
    }

    #[test]
    fn desktop_parity_quick_settings_tab_steps_the_next_row_and_wraps() {
        use crate::ui_state::QuickSettingsRow;

        with_pointer_app("quick_settings_tab", |app| {
            assert!(app.session.toggle_quick_settings());
            let eye_care = app.session.config.eye_care;
            let scale = app.session.config.scale_mode;
            let mut input = app.shell_input(&|| panic!("unexpected exit"));
            input.handle_overlay_key(KeyCode::Tab);
            assert_eq!(input.session.overlay.quick_settings.cursor, 1);
            input.handle_overlay_key(KeyCode::ArrowRight);
            assert_eq!(input.session.config.scale_mode, scale.next());
            assert_eq!(input.session.config.eye_care, eye_care);
            for _ in 1..QuickSettingsRow::COUNT {
                input.handle_overlay_key(KeyCode::Tab);
            }
            assert_eq!(input.session.overlay.quick_settings.cursor, 0);
            assert!(!accept_key_press(
                PhysicalKey::Code(KeyCode::Tab),
                false,
                true
            ));
        });
    }

    #[test]
    fn desktop_parity_title_samples_logic_and_presents_independently() {
        with_pointer_app("title_fps", |app| {
            assert_eq!(
                app.window_title_text(),
                format!("{BASE_WINDOW_TITLE}    F4:Change Display / F8:Change Info")
            );
            let start = app.title_fps.since;
            for _ in 0..30 {
                app.session.step_logic_only(false);
            }
            app.session.presented_frames += 60;
            assert!(!app
                .title_fps
                .update(start + Duration::from_millis(499), &app.session));
            assert!(app
                .title_fps
                .update(start + Duration::from_millis(500), &app.session));

            app.session.config.show_fps_title = true;
            app.session.set_available_fps_tiers(vec![60, 120]);
            if app.session.effective_target_fps == 60 {
                app.session.cycle_fps_tier();
            }
            let info = app.window_title_text();
            assert!(info.contains("[ScreenFPS120/InnerFPS60]"));
            assert!(info.contains("High Spec/Smooth(Change w/ F5)"));
            assert!(info.contains("[120 FPS]"));
            assert!(info.contains("F8:Change Info"));
            app.session.cycle_fps_tier();
            assert!(app.window_title_text().contains("[60 FPS]"));

            app.session.effective_target_fps = 30;
            for _ in 0..30 {
                app.session.step_logic_only(false);
            }
            app.session.presented_frames += 15;
            assert!(app
                .title_fps
                .update(start + Duration::from_millis(1500), &app.session));
            let info = app.window_title_text();
            assert!(info.contains("[ScreenFPS15/InnerFPS30]"));
            assert!(info.contains("Med Spec/Normal"));
            app.session.effective_target_fps = 15;
            assert!(app.window_title_text().contains("Low Spec/Rough"));
        });
    }

    #[test]
    fn desktop_parity_title_excludes_suspension_and_previous_refresh_tier() {
        with_pointer_app("title_fps_resume", |app| {
            app.session.set_available_fps_tiers(vec![60, 120]);
            app.sync_target_fps_application(true);
            app.session.step_logic_only(false);
            app.session.presented_frames += 3;
            app.title_fps.since -= Duration::from_secs(30);

            app.sync_target_fps_application(true);
            let end = app.next_render + Duration::from_millis(500);
            for _ in 0..30 {
                app.session.step_logic_only(false);
            }
            app.sync_target_fps_application(false);
            assert!(app.title_fps.update(end, &app.session));
            assert_eq!((app.title_fps.screen, app.title_fps.inner), (0, 60));

            app.session.presented_frames += 10;
            let previous = app.session.effective_target_fps;
            app.session.cycle_fps_tier();
            assert_ne!(app.session.effective_target_fps, previous);
            app.sync_target_fps_application(false);
            assert_eq!((app.title_fps.screen, app.title_fps.inner), (0, 0));
            app.session.presented_frames += 4;
            let end = app.next_render + Duration::from_millis(500);
            assert!(app.title_fps.update(end, &app.session));
            assert_eq!((app.title_fps.screen, app.title_fps.inner), (8, 0));
        });
    }

    #[test]
    fn hotkey_w_only_cycles_fps_when_fps_title_visible_and_unmodified() {
        let none = ModifiersState::empty();
        assert_eq!(
            classify_shell_hotkey(KeyCode::KeyW, none, false, false, true, true),
            None
        );
        assert_eq!(
            classify_shell_hotkey(KeyCode::KeyW, none, false, true, true, true),
            Some(ShellHotkey::CycleFpsTier)
        );
        assert_eq!(
            classify_shell_hotkey(KeyCode::KeyW, none, true, true, true, true),
            None
        );
        assert_eq!(
            classify_shell_hotkey(
                KeyCode::KeyW,
                ModifiersState::CONTROL,
                false,
                true,
                true,
                true
            ),
            None
        );
        // F5 always cycles FPS tier when unmodified, even if F8 title display is off.
        assert_eq!(
            classify_shell_hotkey(KeyCode::F5, none, false, false, true, true),
            Some(ShellHotkey::CycleFpsTier)
        );
    }

    #[test]
    fn single_key_shell_hotkeys_ignore_ctrl_alt_super_modifiers() {
        for (code, mods) in [
            (KeyCode::KeyW, ModifiersState::CONTROL),
            (KeyCode::F4, ModifiersState::ALT),
            (KeyCode::F4, ModifiersState::CONTROL),
            (KeyCode::F4, ModifiersState::SUPER),
            (KeyCode::KeyL, ModifiersState::CONTROL),
            (KeyCode::F5, ModifiersState::CONTROL),
            (KeyCode::F11, ModifiersState::ALT),
            (KeyCode::F2, ModifiersState::CONTROL),
            (KeyCode::F8, ModifiersState::SUPER),
            (KeyCode::KeyH, ModifiersState::CONTROL),
            (KeyCode::Escape, ModifiersState::CONTROL),
            (KeyCode::Escape, ModifiersState::ALT),
        ] {
            assert_eq!(
                classify_shell_hotkey(code, mods, false, true, true, true),
                None,
                "modified hotkey {code:?} + {mods:?} must not trigger shell action"
            );
        }

        let none = ModifiersState::empty();
        assert_eq!(
            classify_shell_hotkey(KeyCode::F2, none, false, false, true, true),
            Some(ShellHotkey::ToggleQuickSettings)
        );
        assert_eq!(
            classify_shell_hotkey(KeyCode::F4, none, false, false, true, true),
            (!IS_MOBILE).then_some(ShellHotkey::CycleWindowSize)
        );
        assert_eq!(
            classify_shell_hotkey(KeyCode::F4, none, true, false, true, true),
            None
        );
        assert_eq!(
            classify_shell_hotkey(KeyCode::F8, none, false, false, true, true),
            Some(ShellHotkey::ToggleFpsTitle)
        );
        assert_eq!(
            classify_shell_hotkey(KeyCode::F11, none, false, false, true, true),
            Some(ShellHotkey::ToggleFullscreen)
        );
        assert_eq!(
            classify_shell_hotkey(KeyCode::KeyL, none, false, false, true, true),
            Some(ShellHotkey::ToggleBacklog)
        );
        assert_eq!(
            classify_shell_hotkey(KeyCode::KeyL, none, false, false, false, true),
            None
        );
        assert_eq!(
            classify_shell_hotkey(KeyCode::KeyH, none, false, false, true, true),
            Some(ShellHotkey::ToggleCleanView)
        );
        assert_eq!(
            classify_shell_hotkey(KeyCode::KeyH, none, false, false, true, false),
            None
        );
    }

    #[test]
    fn alt_enter_toggles_fullscreen_without_repeat_or_ctrl_super() {
        assert_eq!(
            classify_shell_hotkey(
                KeyCode::Enter,
                ModifiersState::ALT,
                false,
                false,
                true,
                true
            ),
            Some(ShellHotkey::ToggleFullscreen)
        );
        // Repeat does not re-toggle fullscreen.
        assert_eq!(
            classify_shell_hotkey(KeyCode::Enter, ModifiersState::ALT, true, false, true, true),
            None
        );
        // Ctrl+Alt+Enter and Super+Alt+Enter are ignored.
        assert_eq!(
            classify_shell_hotkey(
                KeyCode::Enter,
                ModifiersState::ALT | ModifiersState::CONTROL,
                false,
                false,
                true,
                true
            ),
            None
        );
        assert_eq!(
            classify_shell_hotkey(
                KeyCode::Enter,
                ModifiersState::ALT | ModifiersState::SUPER,
                false,
                false,
                true,
                true
            ),
            None
        );
        // Plain Enter passes through to game/overlays.
        assert_eq!(
            classify_shell_hotkey(
                KeyCode::Enter,
                ModifiersState::empty(),
                false,
                false,
                true,
                true
            ),
            None
        );
    }

    #[test]
    fn audio_lifecycle_policy_keeps_desktop_playing_on_focus_loss_and_mutes_android() {
        // Desktop: focused + attached + active -> play.
        assert!(!should_pause_audio(false, true, true, false, false));
        // Desktop: Alt+Tab focus loss keeps audio running.
        assert!(!should_pause_audio(false, false, true, false, false));
        // Desktop: OS suspension pauses audio.
        assert!(should_pause_audio(false, true, true, true, false));
        // Desktop: detached surface pauses audio.
        assert!(should_pause_audio(false, true, false, false, false));

        // Android: focused + attached + no host pause -> play.
        assert!(!should_pause_audio(true, true, true, false, false));
        // Android: focus loss pauses audio immediately.
        assert!(should_pause_audio(true, false, true, false, false));
        // Android: host pause (audio focus loss / becoming noisy / Activity pause) pauses audio.
        assert!(should_pause_audio(true, true, true, false, true));
        // Android: detached surface pauses audio.
        assert!(should_pause_audio(true, true, false, false, false));
    }

    #[test]
    fn app_exit_error_preserves_reason_and_message() {
        let err = AppExitError::new(ExitReason::RendererInitError, "no compatible adapter");
        assert_eq!(err.reason, ExitReason::RendererInitError);
        assert_eq!(err.message, "no compatible adapter");
        assert_eq!(err.reason.as_str(), "renderer_init_error");

        let lost = AppExitError::new(
            ExitReason::DeviceLostExhausted,
            String::from("rebuild failed 5 times"),
        );
        assert_eq!(lost.reason, ExitReason::DeviceLostExhausted);
        assert_eq!(lost.message, "rebuild failed 5 times");
    }

    #[test]
    fn should_record_resize_deduplicates_identical_dimensions() {
        let mut last = None;
        // First resize is always recorded.
        assert!(should_record_resize(&mut last, 1024, 576));
        assert_eq!(last, Some((1024, 576)));
        // Consecutive identical size is suppressed.
        assert!(!should_record_resize(&mut last, 1024, 576));
        // Changed width or height records again.
        assert!(should_record_resize(&mut last, 1280, 720));
        assert_eq!(last, Some((1280, 720)));
        assert!(!should_record_resize(&mut last, 1280, 720));
        // Returning to a previous size after a change records again.
        assert!(should_record_resize(&mut last, 1024, 576));
        assert_eq!(last, Some((1024, 576)));
    }

    #[test]
    fn duplicate_system_back_cannot_dismiss_a_new_return_prompt() {
        with_pointer_app("back_dedup", |app| {
            let map = app.session.game.current_map.clone().expect("boot map");
            app.session.game.start_pages(&map, None);
            let at = Instant::now();
            app.handle_system_back(at);
            app.handle_system_back(at + Duration::from_millis(10));
            assert!(matches!(
                app.session.overlay.modal.as_ref().map(|m| &m.kind),
                Some(crate::ui_state::ModalKind::ConfirmReturnToTitle)
            ));
            app.handle_system_back(at + BACK_DEDUP_WINDOW);
            assert!(!app.session.overlay.any_blocking_overlay());
            assert_eq!(app.session.input.consume_logic_frame_input().key_bits, 0);
        });
    }

    #[test]
    fn should_handle_back_press_deduplicates_within_window() {
        let mut last = None;
        let t0 = Instant::now();
        assert!(should_handle_back_press(&mut last, t0));
        assert!(!should_handle_back_press(
            &mut last,
            t0 + Duration::from_millis(20)
        ));
        assert!(!should_handle_back_press(
            &mut last,
            t0 + Duration::from_millis(79)
        ));
        assert!(should_handle_back_press(
            &mut last,
            t0 + Duration::from_millis(80)
        ));
    }

    #[test]
    fn ios_suspension_and_resume_guards_prevent_background_gpu_work_and_bounce() {
        assert!(!should_block_ios_gpu_work(false, false, false));
        assert!(should_block_ios_gpu_work(true, false, false));
        assert!(should_block_ios_gpu_work(false, true, false));
        assert!(should_block_ios_gpu_work(false, false, true));

        assert!(should_defer_ios_resume(true));
        assert!(!should_defer_ios_resume(false));
    }

    #[test]
    fn allow_double_tap_back_context_isolates_menus_from_dialogue_and_desktop() {
        // Desktop (touch_mode=false) never enables single-finger double-tap back.
        assert!(!allow_double_tap_back_in_context(
            false, false, false, false, false, false, false
        ));
        // Mobile non-dialogue/non-transition secondary screen allows double-tap back.
        assert!(allow_double_tap_back_in_context(
            true, false, false, false, false, false, false
        ));
        // Dialogue, transition, choices, root title, overlay, and active hold-skip all forbid it.
        for forbidden in [
            (true, false, false, false, false, false),
            (false, true, false, false, false, false),
            (false, false, true, false, false, false),
            (false, false, false, true, false, false),
            (false, false, false, false, true, false),
            (false, false, false, false, false, true),
        ] {
            assert!(!allow_double_tap_back_in_context(
                true,
                forbidden.0,
                forbidden.1,
                forbidden.2,
                forbidden.3,
                forbidden.4,
                forbidden.5,
            ));
        }
    }

    #[test]
    fn should_rebuild_ios_audio_on_resume_only_when_needed() {
        assert!(!should_rebuild_ios_audio_on_resume(
            false, false, false, false
        ));
        assert!(should_rebuild_ios_audio_on_resume(
            true, false, false, false
        ));
        assert!(should_rebuild_ios_audio_on_resume(
            false, true, false, false
        ));
        assert!(should_rebuild_ios_audio_on_resume(
            false, false, true, false
        ));
        assert!(should_rebuild_ios_audio_on_resume(
            false, false, false, true
        ));
    }
}
