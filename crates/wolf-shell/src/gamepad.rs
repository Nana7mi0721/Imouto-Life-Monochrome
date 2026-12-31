//! Gamepad input routing, virtual right-stick cursor, trigger hysteresis, and
//! cross-platform `gilrs` gamepad polling (no-op stub on mobile) for `wolf-shell`.
//!
//! Matches `GamepadCursorOverlay.gd` pixel-for-pixel for the 1024x576 virtual
//! reticle curve, idle hide/fade timing, and real-mouse takeover, while keeping
//! all routing and trigger-latch logic pure and hardware-independent for tests.

use std::time::{Duration, Instant};

use winit::keyboard::KeyCode;
use wolf_game::key;

use crate::app::ShellInput;
use crate::input::{MOUSE_LEFT, MOUSE_RIGHT};
use crate::session::ShellSession;
use crate::ui_state::ModalKind;

/// Logical playfield width in pixels (`1024x576`).
pub const LOGICAL_WIDTH: f32 = 1024.0;
/// Logical playfield height in pixels (`1024x576`).
pub const LOGICAL_HEIGHT: f32 = 576.0;

/// Inner radial deadzone for the right stick (`GamepadCursorOverlay.gd`).
pub const INNER_DEADZONE: f32 = 0.18;
/// Outer radial saturation threshold for the right stick (`GamepadCursorOverlay.gd`).
pub const OUTER_DEADZONE: f32 = 0.95;
/// Minimum virtual cursor speed at the edge of the inner deadzone (logical px/s).
pub const MIN_SPEED: f32 = 85.0;
/// Maximum virtual cursor speed at full stick deflection (logical px/s).
pub const MAX_SPEED: f32 = 620.0;
/// Seconds of cursor inactivity before auto-hiding.
pub const IDLE_HIDE_SEC: f32 = 2.5;
/// Duration of the alpha fade-out window at the end of [`IDLE_HIDE_SEC`].
pub const FADE_OUT_SEC: f32 = 0.25;
/// Accumulated physical mouse travel (logical px) required to hide the virtual cursor.
pub const MOUSE_TAKEOVER_PX: f32 = 6.0;
/// Minimum virtual cursor sensitivity multiplier.
pub const SENS_MIN: f32 = 0.5;
/// Maximum virtual cursor sensitivity multiplier.
pub const SENS_MAX: f32 = 2.0;

/// Deduplication window for `B` cancel and `LB`/`Back` backlog toggles (100 ms).
pub const BUTTON_DEDUP_WINDOW: Duration = Duration::from_millis(100);

/// Seconds of gamepad inactivity after which screensaver inhibition releases.
pub const IDLE_SCREENSAVER_SECS: f32 = 60.0;

/// Computes virtual cursor velocity in logical pixels/sec from normalized stick axes.
///
/// Uses the exact radial deadzone and quadratic response curve from
/// `GamepadCursorOverlay.gd`: `lerp(MIN_SPEED, MAX_SPEED, norm * norm) * sens`.
#[must_use]
pub fn compute_velocity(stick: [f32; 2], sensitivity: f32) -> [f32; 2] {
    let x = if stick[0].is_finite() { stick[0] } else { 0.0 };
    let y = if stick[1].is_finite() { stick[1] } else { 0.0 };
    let mag = (x * x + y * y).sqrt();
    if mag <= INNER_DEADZONE + 1e-6 {
        return [0.0, 0.0];
    }
    let norm = ((mag - INNER_DEADZONE) / (OUTER_DEADZONE - INNER_DEADZONE)).clamp(0.0, 1.0);
    let sens = if sensitivity.is_finite() {
        sensitivity.clamp(SENS_MIN, SENS_MAX)
    } else {
        1.0
    };
    let speed = (MIN_SPEED + (MAX_SPEED - MIN_SPEED) * (norm * norm)) * sens;
    [(x / mag) * speed, (y / mag) * speed]
}

/// Pure state of the 1024x576 virtual right-stick reticle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VirtualCursorState {
    position: [f32; 2],
    stick: [f32; 2],
    sensitivity: f32,
    visible: bool,
    alpha: f32,
    pressed: bool,
    idle_secs: f32,
    mouse_takeover_accum_px: f32,
    last_real_mouse_pos: Option<[f32; 2]>,
}

impl Default for VirtualCursorState {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualCursorState {
    /// Inner radial deadzone matching `GamepadCursorOverlay.gd`.
    pub const INNER_DEADZONE: f32 = INNER_DEADZONE;
    /// Outer radial saturation threshold matching `GamepadCursorOverlay.gd`.
    pub const OUTER_DEADZONE: f32 = OUTER_DEADZONE;
    /// Minimum cursor speed in logical px/s.
    pub const MIN_SPEED: f32 = MIN_SPEED;
    /// Maximum cursor speed in logical px/s.
    pub const MAX_SPEED: f32 = MAX_SPEED;
    /// Idle hide timeout in seconds.
    pub const IDLE_HIDE_SEC: f32 = IDLE_HIDE_SEC;
    /// Fade-out duration in seconds.
    pub const FADE_OUT_SEC: f32 = FADE_OUT_SEC;
    /// Real mouse takeover threshold in logical pixels.
    pub const MOUSE_TAKEOVER_PX: f32 = MOUSE_TAKEOVER_PX;
    /// Minimum sensitivity multiplier.
    pub const SENS_MIN: f32 = SENS_MIN;
    /// Maximum sensitivity multiplier.
    pub const SENS_MAX: f32 = SENS_MAX;

    /// Creates a hidden virtual cursor centered at `(512.0, 288.0)`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            position: [LOGICAL_WIDTH * 0.5, LOGICAL_HEIGHT * 0.5],
            stick: [0.0, 0.0],
            sensitivity: 1.0,
            visible: false,
            alpha: 0.0,
            pressed: false,
            idle_secs: 0.0,
            mouse_takeover_accum_px: 0.0,
            last_real_mouse_pos: None,
        }
    }

    /// Computes virtual cursor velocity in logical px/s using the quadratic deadzone curve.
    #[must_use]
    pub fn compute_velocity(stick: [f32; 2], sensitivity: f32) -> [f32; 2] {
        compute_velocity(stick, sensitivity)
    }

    /// Sets cursor sensitivity, clamped to `[SENS_MIN, SENS_MAX]`.
    pub fn set_sensitivity(&mut self, sensitivity: f32) {
        self.sensitivity = if sensitivity.is_finite() {
            sensitivity.clamp(SENS_MIN, SENS_MAX)
        } else {
            1.0
        };
    }

    /// Returns the current clamped sensitivity multiplier.
    #[must_use]
    pub const fn sensitivity(&self) -> f32 {
        self.sensitivity
    }

    /// Updates right-stick axes (`[-1.0..=1.0]`, +Y screen-down) and wakes the cursor
    /// immediately when deflection exceeds the inner deadzone.
    pub fn set_stick(&mut self, stick: [f32; 2]) {
        self.stick = [
            if stick[0].is_finite() { stick[0] } else { 0.0 },
            if stick[1].is_finite() { stick[1] } else { 0.0 },
        ];
        if compute_velocity(self.stick, self.sensitivity) != [0.0, 0.0] {
            self.wake_cursor();
        }
    }

    /// Sets the pressed visual state (shrinks the reticle and prevents idle fade while held).
    pub fn set_pressed(&mut self, pressed: bool) {
        self.pressed = pressed;
        if self.pressed && self.visible {
            self.idle_secs = 0.0;
            self.alpha = 1.0;
        }
    }

    /// Moves the cursor to a clamped logical position without changing visibility.
    pub fn seed_position(&mut self, pos: [f32; 2]) {
        self.position = clamp_logical(pos);
    }

    /// Advances cursor motion, idle countdown, and fade-out alpha by `dt_secs`.
    ///
    /// Returns whether the virtual cursor remains visible after the tick.
    pub fn tick(&mut self, dt_secs: f32) -> bool {
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return self.visible;
        }
        let vel = compute_velocity(self.stick, self.sensitivity);
        if vel != [0.0, 0.0] {
            self.wake_cursor();
            self.position = clamp_logical([
                self.position[0] + vel[0] * dt_secs,
                self.position[1] + vel[1] * dt_secs,
            ]);
            self.idle_secs = 0.0;
            self.alpha = 1.0;
            return true;
        }
        if !self.visible {
            return false;
        }
        if self.pressed {
            self.idle_secs = 0.0;
            self.alpha = 1.0;
            return true;
        }
        self.idle_secs += dt_secs;
        if self.idle_secs + 1e-6 >= IDLE_HIDE_SEC {
            self.hide();
            return false;
        }
        let fade_start = (IDLE_HIDE_SEC - FADE_OUT_SEC).max(0.0);
        if self.idle_secs > fade_start && FADE_OUT_SEC > 0.0 {
            self.alpha = ((IDLE_HIDE_SEC - self.idle_secs) / FADE_OUT_SEC).clamp(0.0, 1.0);
        } else {
            self.alpha = 1.0;
        }
        true
    }

    /// Accumulates real mouse movement and hides the virtual cursor once cumulative
    /// travel reaches `MOUSE_TAKEOVER_PX`.
    ///
    /// When `delta_px < 0.0`, step travel is derived from Euclidean distance relative
    /// to the previous mouse coordinate (or the cursor position on the first sample).
    /// Returns `true` when this call caused the virtual cursor to hide.
    pub fn on_mouse_motion(&mut self, pos: [f32; 2], delta_px: f32) -> bool {
        let clamped = clamp_logical(pos);
        if !self.visible {
            self.last_real_mouse_pos = Some(clamped);
            self.mouse_takeover_accum_px = 0.0;
            return false;
        }
        let step_dist = if delta_px.is_finite() && delta_px >= 0.0 {
            delta_px
        } else {
            let ref_pos = self.last_real_mouse_pos.unwrap_or(self.position);
            let dx = clamped[0] - ref_pos[0];
            let dy = clamped[1] - ref_pos[1];
            (dx * dx + dy * dy).sqrt()
        };
        self.last_real_mouse_pos = Some(clamped);
        self.mouse_takeover_accum_px += step_dist.max(0.0);
        if self.mouse_takeover_accum_px >= MOUSE_TAKEOVER_PX {
            self.hide();
            return true;
        }
        false
    }

    /// Immediately clears stick state and hides the virtual cursor on touch input.
    pub fn on_touch_event(&mut self) {
        self.stick = [0.0, 0.0];
        self.hide();
    }

    /// Hides the virtual cursor and resets alpha, press, idle, and takeover counters.
    pub fn hide(&mut self) {
        self.visible = false;
        self.alpha = 0.0;
        self.pressed = false;
        self.idle_secs = 0.0;
        self.mouse_takeover_accum_px = 0.0;
    }

    /// Returns `true` while the virtual reticle should be drawn and receive click routing.
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        self.visible
    }

    /// Current opacity in `0.0..=1.0`.
    #[must_use]
    pub const fn alpha(&self) -> f32 {
        self.alpha
    }

    /// Current logical cursor coordinates clamped to `[0.0..=1024.0, 0.0..=576.0]`.
    #[must_use]
    pub const fn position(&self) -> [f32; 2] {
        self.position
    }

    /// Current cursor position rounded into WOLF's `[0..=1023, 0..=575]` integer pixel grid.
    #[must_use]
    pub fn logical_pixel_position(&self) -> [i32; 2] {
        [
            (self.position[0].round() as i32).clamp(0, LOGICAL_WIDTH as i32 - 1),
            (self.position[1].round() as i32).clamp(0, LOGICAL_HEIGHT as i32 - 1),
        ]
    }

    /// Returns `true` while a virtual cursor click button is held down.
    #[must_use]
    pub const fn pressed(&self) -> bool {
        self.pressed
    }

    fn wake_cursor(&mut self) {
        if !self.visible {
            self.visible = true;
            self.mouse_takeover_accum_px = 0.0;
            self.last_real_mouse_pos = None;
        }
        self.idle_secs = 0.0;
        self.alpha = 1.0;
    }
}

fn clamp_logical(pos: [f32; 2]) -> [f32; 2] {
    let x = if pos[0].is_finite() { pos[0] } else { 0.0 };
    let y = if pos[1].is_finite() { pos[1] } else { 0.0 };
    [x.clamp(0.0, LOGICAL_WIDTH), y.clamp(0.0, LOGICAL_HEIGHT)]
}

/// Normalized cross-platform controller snapshot polled once per logic tick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GamepadSnapshot {
    /// Whether an active controller is connected.
    pub connected: bool,
    /// D-Pad up.
    pub dpad_up: bool,
    /// D-Pad down.
    pub dpad_down: bool,
    /// D-Pad left.
    pub dpad_left: bool,
    /// D-Pad right.
    pub dpad_right: bool,
    /// South face button (Xbox `A` / confirm).
    pub a: bool,
    /// East face button (Xbox `B` / cancel).
    pub b: bool,
    /// West face button (Xbox `X`).
    pub x: bool,
    /// North face button (Xbox `Y` / clean-view toggle).
    pub y: bool,
    /// Left bumper (`LB` / backlog toggle).
    pub lb: bool,
    /// Right bumper (`RB` / virtual cursor left-click).
    pub rb: bool,
    /// View / Back / Select button (backlog toggle).
    pub back: bool,
    /// Menu / Start button (quick-settings toggle).
    pub start: bool,
    /// Left analog trigger normalized to `0.0..=1.0`.
    pub lt: f32,
    /// Right analog trigger normalized to `0.0..=1.0`.
    pub rt: f32,
    /// Right analog stick normalized to `-1.0..=1.0` with `+Y` pointing down in screen space.
    pub right_stick: [f32; 2],
}

impl GamepadSnapshot {
    fn neutral(&self) -> bool {
        !self.dpad_up
            && !self.dpad_down
            && !self.dpad_left
            && !self.dpad_right
            && !self.a
            && !self.b
            && !self.x
            && !self.y
            && !self.lb
            && !self.rb
            && !self.back
            && !self.start
            && self.lt < TriggerLatch::RELEASE_THRESHOLD
            && self.rt < TriggerLatch::RELEASE_THRESHOLD
            && compute_velocity(self.right_stick, 1.0) == [0.0, 0.0]
    }
}

/// Analog trigger hysteresis latch with mid-range stuck-trigger protection.
///
/// Engages at `>= 0.55`, releases immediately below `0.45`, and force-releases if a
/// pressed trigger lingers inside the `[0.45, 0.55)` deadband for longer than `150 ms`
/// (preventing stuck triggers on noisy or uncalibrated controllers).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TriggerLatch {
    pressed: bool,
    mid_band_since: Option<Instant>,
}

impl TriggerLatch {
    /// Analog value at or above which the trigger latches pressed.
    pub const PRESS_THRESHOLD: f32 = 0.55;
    /// Analog value below which a pressed trigger releases immediately.
    pub const RELEASE_THRESHOLD: f32 = 0.45;
    /// Maximum dwell time inside `[RELEASE_THRESHOLD, PRESS_THRESHOLD)` before force-release.
    pub const MID_STUCK_GUARD: Duration = Duration::from_millis(150);

    /// Creates a released trigger latch.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pressed: false,
            mid_band_since: None,
        }
    }

    /// Updates latch state from an analog reading in `0.0..=1.0` and returns whether pressed.
    pub fn update(&mut self, value: f32, now: Instant) -> bool {
        let v = if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if !self.pressed {
            self.mid_band_since = None;
            if v >= Self::PRESS_THRESHOLD {
                self.pressed = true;
            }
        } else if v < Self::RELEASE_THRESHOLD {
            self.pressed = false;
            self.mid_band_since = None;
        } else if v < Self::PRESS_THRESHOLD {
            let since = *self.mid_band_since.get_or_insert(now);
            if now.saturating_duration_since(since) > Self::MID_STUCK_GUARD {
                self.pressed = false;
                self.mid_band_since = None;
            }
        } else {
            self.mid_band_since = None;
        }
        self.pressed
    }

    /// Returns whether the trigger is currently latched pressed.
    #[must_use]
    pub const fn is_pressed(&self) -> bool {
        self.pressed
    }

    /// Resets the latch to its released state.
    pub fn reset(&mut self) {
        self.pressed = false;
        self.mid_band_since = None;
    }
}

/// Discrete high-level action emitted by a gamepad frame transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GamepadAction {
    /// Virtual cursor left-button press at logical pixel coordinates.
    CursorLeftDown([i32; 2]),
    /// Virtual cursor left-button release.
    CursorLeftUp,
    /// Virtual cursor right-button press at logical pixel coordinates.
    CursorRightDown([i32; 2]),
    /// Virtual cursor right-button release.
    CursorRightUp,
    /// Toggle dialogue backlog (`LB` or `Back`, deduplicated over 100 ms).
    ToggleBacklog,
    /// Discrete cancel press (`B`, deduplicated over 100 ms).
    Cancel,
    /// Toggle clean-view mode (`Y`).
    ToggleCleanView,
    /// Toggle quick-settings overlay (`Start`).
    ToggleQuickSettings,
}

/// Per-frame output produced by [`GamepadRouter::update`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GamepadFrameDelta {
    /// Physical button edge, including unmapped buttons but excluding analog axes.
    pub button_pressed: bool,
    /// Only D-pad and confirm are levels. Cancel must be routed once via the B edge.
    pub wolf_keys: u32,
    /// True while `RT` is latched pressed (caller routes this through
    /// `input::evaluate_fast_forward`, never into `Game::raw_keys`).
    pub raw_skip_held: bool,
    /// Rising edge of virtual cursor left-click (`RB`, or `A` while cursor is visible).
    pub cursor_left_down: bool,
    /// Falling edge of virtual cursor left-click.
    pub cursor_left_up: bool,
    /// Rising edge of virtual cursor right-click (`LT` while cursor is visible).
    pub cursor_right_down: bool,
    /// Falling edge of virtual cursor right-click.
    pub cursor_right_up: bool,
    /// Rising edge of `LB` or `Back` after 100 ms deduplication.
    pub toggle_backlog: bool,
    /// Rising edge of `B` after 100 ms deduplication.
    pub cancel_pressed: bool,
    /// Rising edge of `Y` (clean-view toggle).
    pub toggle_clean_view: bool,
    /// Rising edge of `Start` (quick-settings toggle).
    pub toggle_quick_settings: bool,
    /// True when any controller input was active during this tick.
    pub any_activity: bool,
}

impl GamepadFrameDelta {
    /// Returns `true` while `RT` requests dialogue fast-forward skip.
    #[must_use]
    pub const fn fast_forward_held(&self) -> bool {
        self.raw_skip_held
    }

    /// Expands discrete edge flags into an ordered list of [`GamepadAction`] values.
    #[must_use]
    pub fn actions(&self, cursor_pos: [i32; 2]) -> Vec<GamepadAction> {
        let mut out = Vec::new();
        if self.cursor_left_down {
            out.push(GamepadAction::CursorLeftDown(cursor_pos));
        }
        if self.cursor_left_up {
            out.push(GamepadAction::CursorLeftUp);
        }
        if self.cursor_right_down {
            out.push(GamepadAction::CursorRightDown(cursor_pos));
        }
        if self.cursor_right_up {
            out.push(GamepadAction::CursorRightUp);
        }
        if self.toggle_backlog {
            out.push(GamepadAction::ToggleBacklog);
        }
        if self.cancel_pressed {
            out.push(GamepadAction::Cancel);
        }
        if self.toggle_clean_view {
            out.push(GamepadAction::ToggleCleanView);
        }
        if self.toggle_quick_settings {
            out.push(GamepadAction::ToggleQuickSettings);
        }
        out
    }
}

/// Stateful gamepad router combining virtual cursor physics, trigger latches,
/// button edge deduplication, and screensaver activity tracking.
#[derive(Clone, Copy, Debug)]
pub struct GamepadRouter {
    cursor: VirtualCursorState,
    lt_latch: TriggerLatch,
    rt_latch: TriggerLatch,
    awaiting_neutral: bool,
    modal_kind: Option<std::mem::Discriminant<ModalKind>>,
    awaiting_center: bool,
    suppress_rt: bool,
    held_keys: u32,
    prev_a: bool,
    prev_b: bool,
    prev_x: bool,
    prev_y: bool,
    prev_lb: bool,
    prev_rb: bool,
    prev_back: bool,
    prev_start: bool,
    a_cursor_held: bool,
    rb_cursor_held: bool,
    lt_cursor_held: bool,
    last_b_press: Option<Instant>,
    last_backlog_press: Option<Instant>,
    last_activity: Option<Instant>,
}

impl Default for GamepadRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl GamepadRouter {
    /// Creates an idle gamepad router.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cursor: VirtualCursorState::new(),
            lt_latch: TriggerLatch::new(),
            rt_latch: TriggerLatch::new(),
            awaiting_neutral: false,
            modal_kind: None,
            awaiting_center: false,
            suppress_rt: false,
            held_keys: 0,
            prev_a: false,
            prev_b: false,
            prev_x: false,
            prev_y: false,
            prev_lb: false,
            prev_rb: false,
            prev_back: false,
            prev_start: false,
            a_cursor_held: false,
            rb_cursor_held: false,
            lt_cursor_held: false,
            last_b_press: None,
            last_backlog_press: None,
            last_activity: None,
        }
    }

    pub(crate) fn confirm_or_left_held(&self) -> bool {
        self.a_cursor_held || self.rb_cursor_held || self.held_keys & key::OK != 0
    }

    pub fn clear_session(&mut self, session: &mut ShellSession) {
        if self.cursor.is_visible() {
            clear_hover(session);
        }
        self.clear_on_focus_loss();
        session.input.clear_gamepad();
        session.set_gamepad_cursor_overlay(None);
        session.set_gamepad_skip_held(false);
    }

    /// Poll immediately before the session consumes the next 60 Hz frame.
    pub fn tick(
        &mut self,
        shell: &mut ShellInput<'_>,
        poller: &mut dyn GamepadPoller,
        focused: bool,
        physical_confirm_held: bool,
        now: Instant,
    ) -> bool {
        let prev_keys = self.held_keys;
        let was_held = self.confirm_or_left_held();
        let was_visible = self.cursor.is_visible();
        let mut snap = if focused && shell.session.opts.input_mode.accepts_gamepad() {
            poller.poll()
        } else {
            GamepadSnapshot::default()
        };
        if !snap.connected {
            self.clear_session(shell.session);
            if was_held {
                shell.session.update_release_guard(physical_confirm_held);
            }
            return was_held || was_visible || prev_keys != 0;
        }

        self.sync_modal(shell.session);
        let hidden = shell.session.overlay.clean_view;
        if hidden {
            self.cursor.hide();
            self.awaiting_center = true;
        }
        if self.awaiting_center {
            self.awaiting_center = compute_velocity(snap.right_stick, 1.0) != [0.0, 0.0];
            snap.right_stick = [0.0, 0.0];
        }
        let delta = self.update(&snap, 1.0 / 60.0, now);
        let pressed = delta.wolf_keys & !prev_keys;
        let pos = self.cursor.logical_pixel_position();
        let released = (u32::from(delta.cursor_left_up) * MOUSE_LEFT)
            | (u32::from(delta.cursor_right_up) * MOUSE_RIGHT);
        let blocking = shell.session.overlay.any_blocking_overlay();
        let mut forward = 0;

        // One destination per tick: a chord cannot dismiss a panel and then
        // activate a button underneath it, or move and confirm a modal at once.
        if hidden {
            if delta.button_pressed {
                shell.session.restore_clean_view();
            }
        } else if delta.toggle_quick_settings {
            shell.session.toggle_quick_settings();
        } else if delta.cancel_pressed {
            let session = &mut shell.session;
            if blocking || session.overlay.clean_view {
                session.handle_escape();
            } else {
                forward = key::CANCEL;
            }
        } else if delta.toggle_backlog {
            if snap.back && shell.session.overlay.quick_settings.open {
                shell.session.toggle_quick_settings();
            } else {
                shell.session.toggle_backlog();
            }
        } else if delta.toggle_clean_view {
            shell.session.toggle_clean_view();
        } else if delta.cursor_right_down {
            if !shell.handle_overlay_right_click() {
                shell.session.input.press_gamepad_mouse(MOUSE_RIGHT);
            }
        } else if delta.cursor_left_down {
            if !shell.handle_shell_left_click(pos) {
                shell.session.input.press_gamepad_mouse(MOUSE_LEFT);
            }
        } else if blocking {
            for (bit, code) in [
                (key::UP, KeyCode::ArrowUp),
                (key::DOWN, KeyCode::ArrowDown),
                (key::LEFT, KeyCode::ArrowLeft),
                (key::RIGHT, KeyCode::ArrowRight),
                (key::OK, KeyCode::Enter),
            ] {
                if pressed & bit != 0 {
                    shell.handle_overlay_key(code);
                    break;
                }
            }
        } else if pressed & key::OK == 0 || !shell.session.try_intercept_save_confirm() {
            forward = pressed;
        }

        let session = &mut shell.session;
        let blocked_now = session.overlay.any_blocking_overlay();
        // Keep physical edge history while swallowing a wake chord. A held trigger
        // is a level, so it must return to rest before it can request skip again.
        if hidden || session.overlay.clean_view {
            self.cursor.hide();
            if !hidden {
                self.awaiting_center = compute_velocity(snap.right_stick, 1.0) != [0.0, 0.0];
            }
            self.suppress_rt = delta.raw_skip_held;
            session.input.clear_gamepad();
            session.set_gamepad_cursor_overlay(None);
            session.set_gamepad_skip_held(false);
            if was_held {
                session.update_release_guard(physical_confirm_held || self.confirm_or_left_held());
            }
            return delta.button_pressed || was_visible;
        }
        self.suppress_rt &= delta.raw_skip_held;
        if blocking || blocked_now {
            session.input.clear_gamepad();
        }
        if blocking && !blocked_now {
            self.cursor.hide();
        }
        self.sync_modal(session);
        let visible = self.cursor.is_visible();
        if was_visible && !visible {
            clear_hover(session);
        }
        session
            .input
            .update_gamepad(delta.wolf_keys, forward, visible.then_some(pos), released);
        session.set_gamepad_cursor_overlay(visible.then_some((
            self.cursor.position(),
            self.cursor.alpha(),
            self.cursor.pressed(),
        )));
        session.set_gamepad_skip_held(delta.raw_skip_held && !blocked_now && !self.suppress_rt);
        if was_held || (blocking && !blocked_now) {
            session.update_release_guard(physical_confirm_held || self.confirm_or_left_held());
        }
        delta.any_activity || was_visible || visible || prev_keys != delta.wolf_keys
    }

    fn sync_modal(&mut self, session: &mut ShellSession) {
        let modal = session
            .overlay
            .modal
            .as_ref()
            .map(|state| std::mem::discriminant(&state.kind));
        if modal != self.modal_kind {
            // A replacement panel must not inherit a pointer over its destructive
            // button. Keep button edges latched until release and physical input owned.
            if self.cursor.is_visible() {
                clear_hover(session);
            }
            self.cursor.on_touch_event();
            session.input.clear_gamepad();
            self.awaiting_center = modal.is_some();
            self.modal_kind = modal;
        }
    }

    /// Processes one normalized controller snapshot over elapsed `dt_secs` at timestamp `now`.
    pub fn update(
        &mut self,
        snap: &GamepadSnapshot,
        dt_secs: f32,
        now: Instant,
    ) -> GamepadFrameDelta {
        if !snap.connected {
            let release = GamepadFrameDelta {
                cursor_left_up: self.a_cursor_held || self.rb_cursor_held,
                cursor_right_up: self.lt_cursor_held,
                ..Default::default()
            };
            self.clear_on_focus_loss();
            return release;
        }
        if self.awaiting_neutral {
            self.awaiting_neutral = !snap.neutral();
            return GamepadFrameDelta::default();
        }

        if (snap.dpad_up || snap.dpad_down || snap.dpad_left || snap.dpad_right || snap.start)
            && !self.cursor.pressed()
        {
            self.cursor.hide();
        }
        self.cursor.set_stick(snap.right_stick);
        let stick_active =
            compute_velocity(snap.right_stick, self.cursor.sensitivity()) != [0.0, 0.0];
        self.cursor.tick(dt_secs);

        let lt_prev = self.lt_latch.is_pressed();
        let lt_now = self.lt_latch.update(snap.lt, now);
        let rt_now = self.rt_latch.update(snap.rt, now);

        let a_down = snap.a && !self.prev_a;
        let a_up = !snap.a && self.prev_a;
        let b_down = snap.b && !self.prev_b;
        let y_down = snap.y && !self.prev_y;
        let lb_down = snap.lb && !self.prev_lb;
        let rb_down = snap.rb && !self.prev_rb;
        let rb_up = !snap.rb && self.prev_rb;
        let back_down = snap.back && !self.prev_back;
        let start_down = snap.start && !self.prev_start;
        let lt_down = lt_now && !lt_prev;
        let lt_up = !lt_now && lt_prev;

        let was_left_held = self.a_cursor_held || self.rb_cursor_held;
        let cursor_visible = self.cursor.is_visible();

        let mut cursor_left_down = false;
        let mut cursor_left_up = false;
        let mut cursor_right_down = false;
        let mut cursor_right_up = false;

        if cursor_visible {
            if a_down {
                self.a_cursor_held = true;
            }
            if rb_down {
                self.rb_cursor_held = true;
            }
            if lt_down {
                self.lt_cursor_held = true;
                cursor_right_down = true;
            }
        }

        if a_up {
            self.a_cursor_held = false;
        }
        if rb_up {
            self.rb_cursor_held = false;
        }
        if lt_up && self.lt_cursor_held {
            self.lt_cursor_held = false;
            cursor_right_up = true;
        }

        let now_left_held = self.a_cursor_held || self.rb_cursor_held;
        if now_left_held && !was_left_held {
            cursor_left_down = true;
        } else if !now_left_held && was_left_held {
            cursor_left_up = true;
        }

        self.cursor
            .set_pressed(cursor_visible && (now_left_held || self.lt_cursor_held));

        let mut wolf_keys = 0u32;
        if snap.dpad_up {
            wolf_keys |= key::UP;
        }
        if snap.dpad_down {
            wolf_keys |= key::DOWN;
        }
        if snap.dpad_left {
            wolf_keys |= key::LEFT;
        }
        if snap.dpad_right {
            wolf_keys |= key::RIGHT;
        }
        // A held through a pointer takeover must not produce a second confirm.
        if snap.a && !self.a_cursor_held {
            wolf_keys |= key::OK;
        }
        let button_pressed = wolf_keys & !self.held_keys != 0
            || a_down
            || b_down
            || (snap.x && !self.prev_x)
            || y_down
            || lb_down
            || rb_down
            || back_down
            || start_down;
        self.held_keys = wolf_keys;

        let toggle_backlog = if lb_down || back_down {
            if allow_after_dedup(self.last_backlog_press, now) {
                self.last_backlog_press = Some(now);
                true
            } else {
                false
            }
        } else {
            false
        };

        let cancel_pressed = if b_down {
            if allow_after_dedup(self.last_b_press, now) {
                self.last_b_press = Some(now);
                true
            } else {
                false
            }
        } else {
            false
        };

        let toggle_clean_view = y_down;
        let toggle_quick_settings = start_down;

        let any_activity = stick_active
            || lt_now
            || rt_now
            || snap.dpad_up
            || snap.dpad_down
            || snap.dpad_left
            || snap.dpad_right
            || snap.a
            || snap.b
            || snap.x
            || snap.y
            || snap.lb
            || snap.rb
            || snap.back
            || snap.start
            || cursor_left_down
            || cursor_left_up
            || cursor_right_down
            || cursor_right_up;

        if any_activity {
            self.last_activity = Some(now);
        }

        self.prev_a = snap.a;
        self.prev_b = snap.b;
        self.prev_x = snap.x;
        self.prev_y = snap.y;
        self.prev_lb = snap.lb;
        self.prev_rb = snap.rb;
        self.prev_back = snap.back;
        self.prev_start = snap.start;

        GamepadFrameDelta {
            button_pressed,
            wolf_keys,
            raw_skip_held: rt_now,
            cursor_left_down,
            cursor_left_up,
            cursor_right_down,
            cursor_right_up,
            toggle_backlog,
            cancel_pressed,
            toggle_clean_view,
            toggle_quick_settings,
            any_activity,
        }
    }

    /// Borrows the virtual cursor state for rendering or coordinate queries.
    #[must_use]
    pub const fn cursor(&self) -> &VirtualCursorState {
        &self.cursor
    }

    /// Mutably borrows the virtual cursor state (for sensitivity updates, mouse takeover, or touch).
    pub fn cursor_mut(&mut self) -> &mut VirtualCursorState {
        &mut self.cursor
    }

    /// Returns `true` while `RT` is currently latched pressed for dialogue fast-forward.
    #[must_use]
    pub const fn is_fast_forward_held(&self) -> bool {
        self.rt_latch.is_pressed()
    }

    /// Returns `true` when recent gamepad activity (within [`IDLE_SCREENSAVER_SECS`]) or
    /// an active `RT` skip hold should inhibit the OS screensaver.
    #[must_use]
    pub fn keep_screen_awake(&self, now: Instant) -> bool {
        if self.rt_latch.is_pressed() {
            return true;
        }
        let Some(last) = self.last_activity else {
            return false;
        };
        now.saturating_duration_since(last) < Duration::from_secs_f32(IDLE_SCREENSAVER_SECS)
    }

    /// Clears all held buttons, latches, virtual cursor press state, and wake inhibition
    /// on window focus loss or background suspension.
    pub fn clear_on_focus_loss(&mut self) {
        let mut cursor = self.cursor;
        cursor.on_touch_event();
        *self = Self {
            cursor,
            awaiting_neutral: true,
            ..Self::new()
        };
    }
}

fn clear_hover(session: &mut ShellSession) {
    if let Some(modal) = session.overlay.modal.as_mut() {
        modal.hover_button = None;
    }
    session.overlay.quick_settings.clear_hover();
    session.set_save_return_hovered(false);
    session.set_save_transfer_hover(false, false);
}

fn allow_after_dedup(last: Option<Instant>, now: Instant) -> bool {
    match last {
        None => true,
        Some(prev) => now.saturating_duration_since(prev) >= BUTTON_DEDUP_WINDOW,
    }
}

/// Normalizes signed 16-bit XInput right-stick coordinates into `[-1.0..=1.0]` with `+Y` down.
#[must_use]
pub fn normalize_xinput_right_stick(rx: i16, ry: i16) -> [f32; 2] {
    let x = (f32::from(rx) / 32_767.0).clamp(-1.0, 1.0);
    // XInput reports +Y as stick up; negate so +Y moves downward in screen coordinates.
    let y = (-f32::from(ry) / 32_767.0).clamp(-1.0, 1.0);
    [x, y]
}

/// Normalizes an unsigned 8-bit XInput trigger reading into `0.0..=1.0`.
#[must_use]
pub fn normalize_xinput_trigger(raw: u8) -> f32 {
    (f32::from(raw) / 255.0).clamp(0.0, 1.0)
}

/// Normalizes `gilrs` right-stick axes (`+Y` up across platforms) into `[-1.0..=1.0]`
/// with `+Y` pointing down in screen coordinates.
#[must_use]
pub fn normalize_gilrs_right_stick(rx: f32, ry: f32) -> [f32; 2] {
    let x = if rx.is_finite() {
        rx.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    // `gilrs` reports +Y as stick up on all desktop backends; negate so +Y moves screen-down.
    let y = if ry.is_finite() {
        let negated = -ry;
        if negated == 0.0 {
            0.0
        } else {
            negated.clamp(-1.0, 1.0)
        }
    } else {
        0.0
    };
    [x, y]
}

/// Normalizes a `gilrs` analog trigger reading into `0.0..=1.0`, falling back to `1.0`
/// when only a digital press is reported.
#[must_use]
pub fn normalize_gilrs_trigger(analog: Option<f32>, is_pressed: bool) -> f32 {
    let raw = match analog {
        Some(value) if value.is_finite() => {
            if is_pressed && value <= 0.0 {
                1.0
            } else {
                value
            }
        }
        _ if is_pressed => 1.0,
        _ => 0.0,
    };
    raw.clamp(0.0, 1.0)
}

/// Host-side gamepad polling interface implemented by [`NativeGamepadPoller`].
pub trait GamepadPoller {
    /// Returns `true` when the underlying gamepad backend initialized successfully.
    fn is_available(&self) -> bool;
    /// Drains pending controller events and returns the active controller snapshot.
    fn poll(&mut self) -> GamepadSnapshot;
}

#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
mod native_gamepad {
    use gilrs::{Axis, Button, EventType, Gamepad, GamepadId, Gilrs};

    use super::{
        normalize_gilrs_right_stick, normalize_gilrs_trigger, GamepadPoller, GamepadSnapshot,
    };

    // Only newly active pads can claim control. An old held trigger or noisy
    // deflected stick must not repeatedly take it back.
    struct Selection<Id> {
        active: Option<Id>,
        held: Vec<Id>,
        next_held: Vec<Id>,
    }

    impl<Id: Copy + Eq> Selection<Id> {
        fn new() -> Self {
            Self {
                active: None,
                held: Vec::new(),
                next_held: Vec::new(),
            }
        }

        fn sample(
            &mut self,
            pads: impl Iterator<Item = (Id, GamepadSnapshot)>,
            active_disconnected: bool,
        ) -> GamepadSnapshot {
            let mut first = None;
            let mut current = None;
            let mut fresh = None;
            self.next_held.clear();
            for (id, snap) in pads {
                first.get_or_insert((id, snap));
                let active = self.active == Some(id);
                if active {
                    current = Some((id, snap));
                }
                if !snap.neutral() {
                    self.next_held.push(id);
                    if !self.held.contains(&id) && (active || fresh.is_none()) {
                        fresh = Some((id, snap));
                    }
                }
            }
            std::mem::swap(&mut self.held, &mut self.next_held);
            let previous = self.active;
            let selected = fresh.or(current).or(first);
            self.active = selected.map(|(id, _)| id);
            // A disconnected frame forces a release before two devices can share
            // edge history, including a reconnect reusing the same gilrs slot.
            if active_disconnected || (previous.is_some() && self.active != previous) {
                return GamepadSnapshot::default();
            }
            selected.map(|(_, snap)| snap).unwrap_or_default()
        }
    }

    #[cfg(test)]
    mod selection_tests {
        use super::Selection;
        use crate::gamepad::GamepadSnapshot;

        fn idle() -> GamepadSnapshot {
            GamepadSnapshot {
                connected: true,
                ..Default::default()
            }
        }

        #[test]
        fn a_new_device_releases_the_previous_device_before_exposing_its_state() {
            let mut selection = Selection::new();
            let first = GamepadSnapshot { a: true, ..idle() };
            let second = GamepadSnapshot { rt: 1.0, ..idle() };
            assert_eq!(selection.sample([(1, first)].into_iter(), false), first);
            assert_eq!(
                selection.sample([(1, first), (2, second)].into_iter(), false),
                GamepadSnapshot::default()
            );
            assert_eq!(
                selection.sample([(1, first), (2, second)].into_iter(), false),
                second
            );
            for _ in 0..5 {
                assert_eq!(
                    selection.sample([(1, first), (2, second)].into_iter(), false),
                    second
                );
            }
            assert_eq!(selection.active, Some(2));
        }

        #[test]
        fn an_old_held_axis_cannot_reclaim_control_without_returning_to_neutral() {
            let mut selection = Selection::new();
            let axis = GamepadSnapshot {
                right_stick: [0.8, 0.0],
                ..idle()
            };
            let button = GamepadSnapshot { a: true, ..idle() };
            selection.sample([(1, axis), (2, idle())].into_iter(), false);
            selection.sample([(1, axis), (2, button)].into_iter(), false);
            assert_eq!(
                selection.sample([(1, axis), (2, idle())].into_iter(), false),
                idle()
            );
            assert_eq!(selection.active, Some(2));
            selection.sample([(1, idle()), (2, idle())].into_iter(), false);
            assert_eq!(
                selection.sample([(1, axis), (2, idle())].into_iter(), false),
                GamepadSnapshot::default()
            );
            assert_eq!(selection.active, Some(1));
            assert_eq!(
                selection.sample([(1, axis), (2, idle())].into_iter(), false),
                axis
            );
        }

        #[test]
        fn disconnect_and_reused_device_ids_still_publish_a_release_boundary() {
            let mut selection = Selection::new();
            let button = GamepadSnapshot { b: true, ..idle() };
            selection.sample([(1, button)].into_iter(), false);
            assert_eq!(
                selection.sample([(1, button)].into_iter(), true),
                GamepadSnapshot::default()
            );
            assert_eq!(selection.sample([(1, button)].into_iter(), false), button);
            assert_eq!(
                selection.sample([(2, idle())].into_iter(), true),
                GamepadSnapshot::default()
            );
            assert_eq!(selection.sample([(2, idle())].into_iter(), false), idle());
            assert_eq!(
                selection.sample([].into_iter(), true),
                GamepadSnapshot::default()
            );
            assert_eq!(selection.active, None);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::gamepad::GamepadRouter;
        use std::time::Instant;

        #[test]
        fn switching_releases_both_buttons_and_waits_for_neutral_on_the_new_pad() {
            let mut selection = Selection::new();
            let mut router = GamepadRouter::new();
            let idle = GamepadSnapshot {
                connected: true,
                ..Default::default()
            };
            let busy = GamepadSnapshot {
                a: true,
                b: true,
                lb: true,
                lt: 1.0,
                rt: 1.0,
                dpad_down: true,
                right_stick: [0.5, 0.0],
                ..idle
            };
            let now = Instant::now();
            let mut frame = |pads: &[(u8, GamepadSnapshot)], unplugged| {
                let snap = selection.sample(pads.iter().copied(), unplugged);
                router.update(&snap, 1.0 / 60.0, now)
            };
            let press = frame(&[(0, busy), (1, idle)], false);
            assert!(press.cursor_left_down && press.cursor_right_down && press.raw_skip_held);
            let release = frame(&[(0, busy), (1, busy)], false);
            assert!(release.cursor_left_up && release.cursor_right_up);
            assert!(!release.raw_skip_held && !release.cancel_pressed && !release.toggle_backlog);
            assert_eq!(release.wolf_keys, 0);
            assert_eq!(frame(&[(0, busy), (1, busy)], false), Default::default());
            assert_eq!(frame(&[(0, busy), (1, idle)], false), Default::default());
            let press = frame(&[(0, busy), (1, busy)], false);
            assert!(press.cancel_pressed && press.toggle_backlog && press.raw_skip_held);
            let release = frame(&[(0, busy)], true);
            assert!(release.cursor_left_up && release.cursor_right_up);
            assert_eq!(frame(&[(0, busy)], false), Default::default());
            frame(&[(0, idle)], false);
            assert!(frame(&[(0, busy)], false).raw_skip_held);
            // A slot can be reused before the event queue is drained.
            let release = frame(&[(0, busy)], true);
            assert!(release.cursor_left_up && release.cursor_right_up);
            assert_eq!(frame(&[(0, busy)], false), Default::default());
        }
    }

    fn snapshot_from_gamepad(gamepad: Gamepad<'_>) -> GamepadSnapshot {
        let lt_analog = gamepad.button_data(Button::LeftTrigger2).map(|d| d.value());
        let rt_analog = gamepad
            .button_data(Button::RightTrigger2)
            .map(|d| d.value());
        GamepadSnapshot {
            connected: true,
            dpad_up: gamepad.is_pressed(Button::DPadUp),
            dpad_down: gamepad.is_pressed(Button::DPadDown),
            dpad_left: gamepad.is_pressed(Button::DPadLeft),
            dpad_right: gamepad.is_pressed(Button::DPadRight),
            a: gamepad.is_pressed(Button::South),
            b: gamepad.is_pressed(Button::East),
            x: gamepad.is_pressed(Button::West),
            y: gamepad.is_pressed(Button::North),
            // In `gilrs`, `LeftTrigger`/`RightTrigger` are digital bumpers (LB/RB),
            // while `LeftTrigger2`/`RightTrigger2` are analog triggers (LT/RT).
            lb: gamepad.is_pressed(Button::LeftTrigger),
            rb: gamepad.is_pressed(Button::RightTrigger),
            back: gamepad.is_pressed(Button::Select),
            start: gamepad.is_pressed(Button::Start),
            lt: normalize_gilrs_trigger(lt_analog, gamepad.is_pressed(Button::LeftTrigger2)),
            rt: normalize_gilrs_trigger(rt_analog, gamepad.is_pressed(Button::RightTrigger2)),
            right_stick: normalize_gilrs_right_stick(
                gamepad.value(Axis::RightStickX),
                gamepad.value(Axis::RightStickY),
            ),
        }
    }

    /// Cross-platform desktop gamepad poller backed by `gilrs`
    /// (Windows, macOS, Linux, and Steam Deck).
    pub struct NativeGamepadPoller {
        gilrs: Option<Gilrs>,
        selection: Selection<GamepadId>,
    }

    impl Default for NativeGamepadPoller {
        fn default() -> Self {
            Self::new()
        }
    }

    impl std::fmt::Debug for NativeGamepadPoller {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("NativeGamepadPoller")
                .field("available", &self.gilrs.is_some())
                .finish()
        }
    }

    impl NativeGamepadPoller {
        /// Initializes `gilrs`, degrading gracefully to unavailable on headless environments
        /// or when device permissions prevent enumeration.
        #[must_use]
        pub fn new() -> Self {
            Self {
                gilrs: Gilrs::new().ok(),
                selection: Selection::new(),
            }
        }

        /// Returns `true` if `gilrs` initialized successfully.
        #[must_use]
        pub const fn is_available(&self) -> bool {
            self.gilrs.is_some()
        }

        /// Drains pending `gilrs` events and returns the active connected controller snapshot.
        #[must_use]
        pub fn poll(&mut self) -> GamepadSnapshot {
            let Some(gilrs) = self.gilrs.as_mut() else {
                return GamepadSnapshot::default();
            };

            let mut disconnected = false;
            while let Some(ev) = gilrs.next_event() {
                if matches!(ev.event, EventType::Disconnected)
                    && self.selection.active == Some(ev.id)
                {
                    disconnected = true;
                }
            }
            self.selection.sample(
                gilrs
                    .gamepads()
                    .map(|(id, pad)| (id, snapshot_from_gamepad(pad))),
                disconnected,
            )
        }
    }

    impl GamepadPoller for NativeGamepadPoller {
        fn is_available(&self) -> bool {
            NativeGamepadPoller::is_available(self)
        }

        fn poll(&mut self) -> GamepadSnapshot {
            NativeGamepadPoller::poll(self)
        }
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
)))]
mod native_gamepad {
    use super::{GamepadPoller, GamepadSnapshot};

    /// No-op native gamepad poller on mobile targets.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct NativeGamepadPoller;

    impl NativeGamepadPoller {
        /// Creates a no-op poller stub.
        #[must_use]
        pub const fn new() -> Self {
            Self
        }

        /// Always returns `false` on mobile targets.
        #[must_use]
        pub const fn is_available(&self) -> bool {
            false
        }

        /// Always returns a disconnected [`GamepadSnapshot`].
        #[must_use]
        pub fn poll(&mut self) -> GamepadSnapshot {
            GamepadSnapshot::default()
        }
    }

    impl GamepadPoller for NativeGamepadPoller {
        fn is_available(&self) -> bool {
            NativeGamepadPoller::is_available(self)
        }

        fn poll(&mut self) -> GamepadSnapshot {
            NativeGamepadPoller::poll(self)
        }
    }
}

pub use native_gamepad::NativeGamepadPoller;

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn compute_velocity_respects_deadzone_quadratic_curve_and_sensitivity_clamping() {
        // Inside and right on the inner deadzone yields zero velocity.
        assert_eq!(compute_velocity([0.0, 0.0], 1.0), [0.0, 0.0]);
        assert_eq!(compute_velocity([0.18, 0.0], 1.0), [0.0, 0.0]);
        assert_eq!(compute_velocity([0.12, 0.12], 1.5), [0.0, 0.0]);

        // Midpoint deflection: norm = 0.5 => norm^2 = 0.25 => speed = 85 + (620 - 85) * 0.25 = 218.75.
        let mid_mag = INNER_DEADZONE + 0.5 * (OUTER_DEADZONE - INNER_DEADZONE);
        let mid_vel = compute_velocity([mid_mag, 0.0], 1.0);
        assert!(approx_eq(mid_vel[0], 218.75, 1e-3), "got {:?}", mid_vel);
        assert!(approx_eq(mid_vel[1], 0.0, 1e-6));

        // Full deflection (>= OUTER_DEADZONE) saturates at MAX_SPEED * sens.
        let full_vel = compute_velocity([0.0, 1.0], 1.0);
        assert!(approx_eq(full_vel[0], 0.0, 1e-6));
        assert!(approx_eq(full_vel[1], MAX_SPEED, 1e-3));

        // Sensitivity clamps to [SENS_MIN, SENS_MAX].
        let slow = compute_velocity([1.0, 0.0], 0.1);
        assert!(approx_eq(slow[0], MAX_SPEED * SENS_MIN, 1e-3));
        let fast = compute_velocity([1.0, 0.0], 9.0);
        assert!(approx_eq(fast[0], MAX_SPEED * SENS_MAX, 1e-3));

        // Diagonal preserves unit direction and finite speed.
        let diag = compute_velocity([0.8, -0.8], 1.0);
        let diag_speed = (diag[0] * diag[0] + diag[1] * diag[1]).sqrt();
        assert!(approx_eq(diag_speed, MAX_SPEED, 1e-3));
        assert!(approx_eq(diag[0], -diag[1], 1e-3));

        // Non-finite values degrade safely to zero / default sensitivity.
        assert_eq!(compute_velocity([f32::NAN, 0.5], 1.0)[0], 0.0);
        let nan_sens = compute_velocity([1.0, 0.0], f32::NAN);
        assert!(approx_eq(nan_sens[0], MAX_SPEED, 1e-3));
    }

    #[test]
    fn virtual_cursor_moves_clamps_fades_and_hides_on_idle() {
        let mut cursor = VirtualCursorState::new();
        assert!(!cursor.is_visible());
        assert_eq!(cursor.alpha(), 0.0);
        assert_eq!(cursor.position(), [512.0, 288.0]);

        // Deflect stick right at full speed; cursor wakes and clamps at right edge.
        cursor.set_stick([1.0, 0.0]);
        assert!(cursor.is_visible());
        assert_eq!(cursor.alpha(), 1.0);
        cursor.tick(0.5);
        assert!(approx_eq(cursor.position()[0], 512.0 + 310.0, 1e-2));
        cursor.tick(2.0);
        assert_eq!(cursor.position(), [LOGICAL_WIDTH, 288.0]);

        // Release stick; before fade window (2.25 s) alpha remains 1.0.
        cursor.set_stick([0.0, 0.0]);
        assert!(cursor.tick(2.0));
        assert!(cursor.is_visible());
        assert_eq!(cursor.alpha(), 1.0);

        // Halfway through the 0.25 s fade window (t = 2.375 s), alpha is ~0.5.
        assert!(cursor.tick(0.375));
        assert!(cursor.is_visible());
        assert!(
            approx_eq(cursor.alpha(), 0.5, 1e-3),
            "expected ~0.5 alpha, got {}",
            cursor.alpha()
        );

        // Holding pressed resets idle timer and restores full opacity.
        cursor.set_pressed(true);
        assert!(cursor.tick(5.0));
        assert!(cursor.is_visible());
        assert_eq!(cursor.alpha(), 1.0);
        assert!(cursor.pressed());

        // Releasing pressed lets the 2.5 s idle timer hide the cursor.
        cursor.set_pressed(false);
        assert!(!cursor.tick(IDLE_HIDE_SEC));
        assert!(!cursor.is_visible());
        assert_eq!(cursor.alpha(), 0.0);
    }

    #[test]
    fn virtual_cursor_hides_on_mouse_takeover_and_touch() {
        let mut cursor = VirtualCursorState::new();
        cursor.set_stick([0.9, 0.0]);
        cursor.tick(0.1);
        assert!(cursor.is_visible());

        // Sub-threshold mouse jitter does not hide the virtual cursor.
        assert!(!cursor.on_mouse_motion([400.0, 300.0], 2.5));
        assert!(cursor.is_visible());
        assert!(!cursor.on_mouse_motion([403.0, 300.0], 3.0));
        assert!(cursor.is_visible());

        // Crossing cumulative MOUSE_TAKEOVER_PX (6.0 px) hides immediately.
        assert!(cursor.on_mouse_motion([404.0, 300.0], 0.5));
        assert!(!cursor.is_visible());

        // Touch hides immediately and zeros the stick.
        cursor.set_stick([0.9, 0.0]);
        assert!(cursor.is_visible());
        cursor.on_touch_event();
        assert!(!cursor.is_visible());
        assert!(!cursor.tick(0.1));
    }

    #[test]
    fn trigger_latch_applies_hysteresis_and_150ms_mid_band_unstick() {
        let mut latch = TriggerLatch::new();
        let t0 = Instant::now();

        // Values below 0.55 do not latch.
        assert!(!latch.update(0.54, t0));
        assert!(!latch.is_pressed());

        // Value >= 0.55 latches pressed.
        assert!(latch.update(0.55, t0 + Duration::from_millis(10)));
        assert!(latch.is_pressed());

        // Staying inside [0.45, 0.55) remains pressed up to 150 ms.
        let t_enter_mid = t0 + Duration::from_millis(20);
        assert!(latch.update(0.50, t_enter_mid));
        assert!(latch.update(0.45, t_enter_mid + Duration::from_millis(100)));
        assert!(latch.update(0.54, t_enter_mid + Duration::from_millis(150)));

        // Staying in deadband for > 150 ms force-releases.
        assert!(!latch.update(0.50, t_enter_mid + Duration::from_millis(151)));
        assert!(!latch.is_pressed());

        // Holding an exact PRESS_THRESHOLD (0.55) must stay stably pressed without
        // triggering the 150 ms mid-band unstick oscillator.
        let t_exact = t_enter_mid + Duration::from_millis(180);
        assert!(latch.update(TriggerLatch::PRESS_THRESHOLD, t_exact));
        assert!(latch.update(
            TriggerLatch::PRESS_THRESHOLD,
            t_exact + Duration::from_millis(100)
        ));
        assert!(latch.update(
            TriggerLatch::PRESS_THRESHOLD,
            t_exact + Duration::from_millis(200)
        ));
        assert!(latch.update(
            TriggerLatch::PRESS_THRESHOLD,
            t_exact + Duration::from_millis(500)
        ));
        assert!(latch.is_pressed());

        // Re-press, enter mid-band briefly, return above 0.55 to clear timer, then drop below 0.45.
        let t1 = t_exact + Duration::from_millis(550);
        assert!(latch.update(0.80, t1));
        assert!(latch.update(0.50, t1 + Duration::from_millis(10)));
        assert!(latch.update(0.75, t1 + Duration::from_millis(120)));
        // Entering mid-band again starts a fresh 150 ms window.
        assert!(latch.update(0.50, t1 + Duration::from_millis(130)));
        assert!(latch.update(0.50, t1 + Duration::from_millis(270)));
        // Dropping below 0.45 releases immediately.
        assert!(!latch.update(0.44, t1 + Duration::from_millis(275)));
    }

    #[test]
    fn router_deduplicates_b_and_backlog_within_100ms() {
        let mut router = GamepadRouter::new();
        let t0 = Instant::now();

        let idle = GamepadSnapshot {
            connected: true,
            ..GamepadSnapshot::default()
        };
        let b_press = GamepadSnapshot {
            connected: true,
            b: true,
            ..GamepadSnapshot::default()
        };

        // A cancel edge may never also be a held VM input.
        let d1 = router.update(&b_press, 1.0 / 60.0, t0);
        assert!(d1.cancel_pressed);
        assert_eq!(d1.wolf_keys, 0);

        // Release and re-press B 50 ms later: deduplicated (cancel_pressed == false).
        router.update(&idle, 1.0 / 60.0, t0 + Duration::from_millis(25));
        let d2 = router.update(&b_press, 1.0 / 60.0, t0 + Duration::from_millis(50));
        assert!(!d2.cancel_pressed);
        assert_eq!(d2.wolf_keys, 0);

        // Release and re-press B after >= 100 ms: allowed again.
        router.update(&idle, 1.0 / 60.0, t0 + Duration::from_millis(75));
        let d3 = router.update(&b_press, 1.0 / 60.0, t0 + Duration::from_millis(100));
        assert!(d3.cancel_pressed);

        // LB followed by Back within 100 ms deduplicates toggle_backlog.
        let lb_press = GamepadSnapshot {
            connected: true,
            lb: true,
            ..GamepadSnapshot::default()
        };
        let back_press = GamepadSnapshot {
            connected: true,
            back: true,
            ..GamepadSnapshot::default()
        };
        let b1 = router.update(&lb_press, 1.0 / 60.0, t0 + Duration::from_millis(200));
        assert!(b1.toggle_backlog);
        router.update(&idle, 1.0 / 60.0, t0 + Duration::from_millis(220));
        let b2 = router.update(&back_press, 1.0 / 60.0, t0 + Duration::from_millis(260));
        assert!(!b2.toggle_backlog);
        router.update(&idle, 1.0 / 60.0, t0 + Duration::from_millis(280));
        let b3 = router.update(&back_press, 1.0 / 60.0, t0 + Duration::from_millis(310));
        assert!(b3.toggle_backlog);
    }

    #[test]
    fn router_routes_a_rb_lt_for_cursor_visible_vs_hidden_and_tracks_60s_screensaver() {
        let mut router = GamepadRouter::new();
        let t0 = Instant::now();
        assert!(!router.keep_screen_awake(t0));

        // Cursor hidden: A maps to wolf_game::key::OK, RB/LT do not emit cursor clicks.
        let hidden_press = GamepadSnapshot {
            connected: true,
            a: true,
            rb: true,
            lt: 0.9,
            rt: 0.9,
            dpad_up: true,
            y: true,
            ..GamepadSnapshot::default()
        };
        let d0 = router.update(&hidden_press, 1.0 / 60.0, t0);
        assert_eq!(d0.wolf_keys, key::UP | key::OK);
        assert!(d0.raw_skip_held);
        assert!(d0.fast_forward_held());
        assert!(router.is_fast_forward_held());
        assert!(!d0.cursor_left_down);
        assert!(!d0.cursor_right_down);
        assert!(d0.toggle_clean_view);
        assert!(d0.any_activity);
        assert!(router.keep_screen_awake(t0));

        // Release everything.
        let idle = GamepadSnapshot {
            connected: true,
            ..GamepadSnapshot::default()
        };
        router.update(&idle, 1.0 / 60.0, t0 + Duration::from_millis(20));

        // Wake virtual cursor via right stick.
        let wake = GamepadSnapshot {
            connected: true,
            right_stick: [0.8, 0.0],
            ..GamepadSnapshot::default()
        };
        router.update(&wake, 0.1, t0 + Duration::from_millis(40));
        assert!(router.cursor().is_visible());

        // With cursor visible: A performs cursor left-click instead of key::OK.
        let vis_a = GamepadSnapshot {
            connected: true,
            a: true,
            ..GamepadSnapshot::default()
        };
        let da = router.update(&vis_a, 1.0 / 60.0, t0 + Duration::from_millis(60));
        assert_eq!(da.wolf_keys, 0);
        assert!(da.cursor_left_down);
        assert!(!da.cursor_left_up);
        assert!(router.cursor().pressed());

        let da_up = router.update(&idle, 1.0 / 60.0, t0 + Duration::from_millis(80));
        assert!(!da_up.cursor_left_down);
        assert!(da_up.cursor_left_up);
        assert!(!router.cursor().pressed());

        // With cursor visible: RB performs cursor left-click and LT performs cursor right-click.
        let vis_rb_lt = GamepadSnapshot {
            connected: true,
            rb: true,
            lt: 0.85,
            ..GamepadSnapshot::default()
        };
        let drb = router.update(&vis_rb_lt, 1.0 / 60.0, t0 + Duration::from_millis(100));
        assert!(drb.cursor_left_down);
        assert!(drb.cursor_right_down);

        let drb_up = router.update(&idle, 1.0 / 60.0, t0 + Duration::from_millis(120));
        assert!(drb_up.cursor_left_up);
        assert!(drb_up.cursor_right_up);

        // Screensaver inhibition stays true for < 60 s after last activity, then expires.
        let last_act = t0 + Duration::from_millis(120);
        assert!(router.keep_screen_awake(last_act + Duration::from_secs(59)));
        assert!(!router.keep_screen_awake(last_act + Duration::from_secs(60)));

        // Focus loss clears awake flag and hides cursor.
        router.update(&wake, 0.1, last_act + Duration::from_secs(61));
        assert!(router.cursor().is_visible());
        assert!(router.keep_screen_awake(last_act + Duration::from_secs(61)));
        router.clear_on_focus_loss();
        assert!(!router.cursor().is_visible());
        assert!(!router.keep_screen_awake(last_act + Duration::from_secs(61)));
    }

    #[test]
    fn xinput_axis_and_trigger_normalization_inverts_y_to_screen_down() {
        assert_eq!(normalize_xinput_right_stick(0, 0), [0.0, 0.0]);
        // XInput +Y is stick up -> screen space -1.0; -32768 is stick down -> +1.0.
        assert_eq!(normalize_xinput_right_stick(32_767, 32_767), [1.0, -1.0]);
        assert_eq!(normalize_xinput_right_stick(-32_768, -32_768), [-1.0, 1.0]);
        assert_eq!(normalize_xinput_trigger(0), 0.0);
        assert_eq!(normalize_xinput_trigger(255), 1.0);
    }

    #[test]
    fn gilrs_axis_and_trigger_normalization_matches_screen_down_and_handles_nan() {
        // Center stays exact +0.0 on both axes.
        let center = normalize_gilrs_right_stick(0.0, 0.0);
        assert_eq!(center, [0.0, 0.0]);
        assert!(center[1].is_sign_positive());

        // `gilrs` +Y is stick up -> screen space -1.0, matching `normalize_xinput_right_stick`.
        assert_eq!(
            normalize_gilrs_right_stick(1.0, 1.0),
            normalize_xinput_right_stick(32_767, 32_767)
        );
        assert_eq!(
            normalize_gilrs_right_stick(-1.0, -1.0),
            normalize_xinput_right_stick(-32_768, -32_768)
        );

        // Out-of-range and non-finite axes clamp or degrade to 0.0.
        assert_eq!(normalize_gilrs_right_stick(2.5, -3.0), [1.0, 1.0]);
        assert_eq!(
            normalize_gilrs_right_stick(f32::NAN, f32::INFINITY),
            [0.0, 0.0]
        );
        assert_eq!(
            normalize_gilrs_right_stick(f32::NEG_INFINITY, 0.5),
            [0.0, -0.5]
        );

        // Analog triggers clamp into [0.0, 1.0] and fall back to digital press.
        assert_eq!(normalize_gilrs_trigger(None, false), 0.0);
        assert_eq!(normalize_gilrs_trigger(None, true), 1.0);
        assert_eq!(normalize_gilrs_trigger(Some(0.0), true), 1.0);
        assert_eq!(normalize_gilrs_trigger(Some(0.65), true), 0.65);
        assert_eq!(normalize_gilrs_trigger(Some(0.4), false), 0.4);
        assert_eq!(normalize_gilrs_trigger(Some(1.8), true), 1.0);
        assert_eq!(normalize_gilrs_trigger(Some(-0.2), false), 0.0);
        assert_eq!(normalize_gilrs_trigger(Some(f32::NAN), false), 0.0);
        assert_eq!(normalize_gilrs_trigger(Some(f32::NAN), true), 1.0);
    }

    #[test]
    fn gamepad_poller_trait_object_smoke() {
        struct StubPoller {
            snap: GamepadSnapshot,
        }
        impl GamepadPoller for StubPoller {
            fn is_available(&self) -> bool {
                true
            }
            fn poll(&mut self) -> GamepadSnapshot {
                self.snap
            }
        }

        fn poll_once(poller: &mut dyn GamepadPoller) -> (bool, GamepadSnapshot) {
            (poller.is_available(), poller.poll())
        }

        let expected = GamepadSnapshot {
            connected: true,
            a: true,
            lt: 0.75,
            right_stick: normalize_gilrs_right_stick(0.5, 0.5),
            ..GamepadSnapshot::default()
        };
        let mut stub = StubPoller { snap: expected };
        assert_eq!(poll_once(&mut stub), (true, expected));

        let mut native = NativeGamepadPoller::new();
        let (avail, snap) = poll_once(&mut native);
        assert_eq!(avail, native.is_available());
        assert!((0.0..=1.0).contains(&snap.lt));
        assert!((0.0..=1.0).contains(&snap.rt));
    }

    #[test]
    fn native_poller_initializes_polls_and_drops_cleanly() {
        let mut poller = NativeGamepadPoller::new();
        let snap = poller.poll();
        assert!((0.0..=1.0).contains(&snap.lt));
        assert!((0.0..=1.0).contains(&snap.rt));
        assert!((-1.0..=1.0).contains(&snap.right_stick[0]));
        assert!((-1.0..=1.0).contains(&snap.right_stick[1]));
        drop(poller);
    }
}
