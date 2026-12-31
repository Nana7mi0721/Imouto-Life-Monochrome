//! Keyboard, mouse, scroll wheel, Escape, and touch gesture routing for `wolf-shell`.
//!
//! Preserves exact WOLF physical keycode encoding (DirectInput set-1 scancode + 100),
//! live `Sys52..57` key-config translation, inter-frame click/key latching, 6-branch
//! Escape routing, clean-view toggle, and 15-second orphan touch contact self-healing.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[cfg(not(target_env = "ohos"))]
use winit::event::{MouseButton, WindowEvent};
#[cfg(not(target_env = "ohos"))]
use winit::keyboard::KeyCode;
use wolf_game::key;

/// Steam Input keyboard and mouse events have no reliable source tag in winit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DesktopInputMode {
    #[default]
    Mixed,
    Gamepad,
    KeyboardMouse,
}

impl DesktopInputMode {
    #[must_use]
    pub const fn accepts_gamepad(self) -> bool {
        !matches!(self, Self::KeyboardMouse)
    }

    #[cfg(not(target_env = "ohos"))]
    #[must_use]
    pub fn accepts_window_event(self, event: &WindowEvent) -> bool {
        self != Self::Gamepad
            || !matches!(
                event,
                WindowEvent::KeyboardInput { .. }
                    | WindowEvent::ModifiersChanged(_)
                    | WindowEvent::CursorMoved { .. }
                    | WindowEvent::CursorEntered { .. }
                    | WindowEvent::CursorLeft { .. }
                    | WindowEvent::MouseInput { .. }
                    | WindowEvent::MouseWheel { .. }
            )
    }
}

/// Mouse button bitmask: left button.
pub const MOUSE_LEFT: u32 = 1;

#[must_use]
pub fn valid_pointer_position(position: [i32; 2]) -> bool {
    (0..1024).contains(&position[0]) && (0..576).contains(&position[1])
}
/// Mouse button bitmask: right button.
pub const MOUSE_RIGHT: u32 = 2;
/// Mouse button bitmask: middle button.
pub const MOUSE_MIDDLE: u32 = 4;

/// Shipped default `Sys52..57` key configuration (`Z=144, X=145, C=146`).
pub const DEFAULT_KEY_CONFIG: [u32; 6] = [144, 16, 145, 32, 146, 64];

/// WOLF raw key code for Escape (`0x01 + 100`).
pub const WOLF_ESCAPE: u32 = 101;
/// WOLF raw key code for Backspace (`0x0E + 100`).
pub const WOLF_BACKSPACE: u32 = 114;
/// WOLF raw key code for Enter (`0x1C + 100`).
pub const WOLF_ENTER: u32 = 128;
/// WOLF raw key code for Up Arrow (`0x48 + 100`).
pub const WOLF_UP: u32 = 172;
/// WOLF raw key code for Left Arrow (`0x4B + 100`).
pub const WOLF_LEFT: u32 = 175;
/// WOLF raw key code for Right Arrow (`0x4D + 100`).
pub const WOLF_RIGHT: u32 = 177;
/// WOLF raw key code for Down Arrow (`0x50 + 100`).
pub const WOLF_DOWN: u32 = 180;
/// WOLF raw key code for `Z` (`0x2C + 100`).
pub const WOLF_KEY_Z: i32 = 144;
/// WOLF raw key code for `Space` (`0x39 + 100`).
pub const WOLF_KEY_SPACE: i32 = 157;
/// WOLF raw key code for Left/Right Ctrl (`0x1D + 100`).
///
/// Reserved for physical Ctrl key reporting only; fast-forward skip is routed via
/// [`evaluate_fast_forward`] instead of injecting synthetic codes into `raw_keys`
/// (which would pollute CE132 `0x101` key-rebind capture).
pub const WOLF_KEY_CTRL_SKIP: i32 = 129;

/// Single-finger hold duration required to engage fast-forward skip (0.38 s).
pub const LONG_PRESS_THRESHOLD: Duration = Duration::from_millis(380);

/// Grace period before an active hold-to-skip disengages once no dialogue message
/// is displayed (750 ms = 45 logic frames at 60 Hz, matching `GameView.gd`).
pub const HOLD_SKIP_NO_MSG_GRACE: Duration = Duration::from_millis(750);

/// Timeout after which stale touch contacts without move/end events are pruned (15 s).
pub const ORPHAN_TOUCH_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum travel in logical pixels for a single-finger tap or hold-to-skip.
pub const TOUCH_TAP_MAX_MOVE: f32 = 24.0;

const CHOICE_WHEEL_STEP: f32 = 48.0;

/// Maximum travel in logical pixels for a two-finger cancel tap.
pub const TOUCH_TWO_FINGER_MAX_MOVE: f32 = 36.0;

/// Maximum time between two single-finger taps to register a double-tap back gesture.
pub const TOUCH_DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(300);

/// Maximum distance in logical pixels between two taps to register a double-tap back gesture.
pub const TOUCH_DOUBLE_TAP_MAX_DIST: f32 = 48.0;

/// Context evaluated by the Escape key router.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EscapeContext {
    /// A frontend confirmation/recovery modal is open.
    pub modal_open: bool,
    /// The quick-settings overlay is open.
    pub quick_settings_open: bool,
    /// The dialogue backlog overlay is open.
    pub backlog_open: bool,
    /// Clean-view (UI hidden) mode is active.
    pub clean_view: bool,
    /// The WOLF runtime is inside a submenu (album, settings, status, etc.).
    pub in_submenu: bool,
    /// The WOLF 12xxx save-grid screen is active.
    pub save_ui_active: bool,
    /// The WOLF runtime is on the title screen.
    pub at_title: bool,
}

/// Action returned by [`route_escape`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscapeAction {
    /// Dismiss the active modal dialog.
    CloseModal,
    /// Close the quick-settings overlay.
    CloseQuickSettings,
    /// Close the dialogue backlog overlay.
    CloseBacklog,
    /// Leave clean-view mode and restore hidden UI layers.
    ExitCleanView,
    /// Forward a cancel input to the WOLF runtime (submenus / save grid).
    ForwardCancelToGame,
    /// Open the quick-settings overlay on the root title screen.
    OpenQuickSettings,
    /// Ask before discarding progress on the free map.
    ConfirmReturnToTitle,
}

/// Callers with a title submenu should use [`route_escape_with_root_title`]:
/// the root title choice itself also sets `in_submenu`.
#[must_use]
pub const fn route_escape(ctx: EscapeContext) -> EscapeAction {
    route_escape_with_root_title(ctx, ctx.at_title)
}

/// Routes an `Escape` press when the caller has explicitly resolved whether the
/// runtime is on the root title menu (`on_root_title == true`) versus a real
/// cancellable submenu (such as the load-game grid or settings/album).
#[must_use]
pub const fn route_escape_with_root_title(ctx: EscapeContext, on_root_title: bool) -> EscapeAction {
    if ctx.modal_open {
        EscapeAction::CloseModal
    } else if ctx.quick_settings_open {
        EscapeAction::CloseQuickSettings
    } else if ctx.backlog_open {
        EscapeAction::CloseBacklog
    } else if ctx.clean_view {
        EscapeAction::ExitCleanView
    } else if ctx.save_ui_active {
        EscapeAction::ForwardCancelToGame
    } else if on_root_title {
        EscapeAction::OpenQuickSettings
    } else if ctx.in_submenu || ctx.at_title {
        EscapeAction::ForwardCancelToGame
    } else {
        EscapeAction::ConfirmReturnToTitle
    }
}

/// Inputs evaluated each logic tick to decide whether fast-forward skip should
/// advance dialogue without injecting synthetic codes into `Game::raw_keys`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FastForwardContext {
    /// Touch single-finger long-press hold-to-skip (`FrameInputSnapshot::hold_skip_active`).
    pub hold_skip_active: bool,
    /// QuickDock "快进" latched toggle (`QuickDockState::is_skip_requested()`).
    pub quick_dock_skip_active: bool,
    /// Gamepad `RT` trigger fast-forward hold (`GamepadFrameDelta::fast_forward_held()`).
    pub gamepad_skip_held: bool,
    /// A WOLF dialogue message box is currently displayed (`Game::message_active()`).
    pub message_active: bool,
    /// A WOLF choice panel is currently displayed (always suppresses fast-forward).
    pub choices_active: bool,
    /// Any blocking frontend overlay (modal, quick settings, backlog) is open.
    pub overlay_open: bool,
    /// The 12xxx save/load grid is currently open.
    pub save_ui_active: bool,
    /// Runtime is on the title screen.
    pub at_title: bool,
    /// CE132 key-rebind or settings/album submenu is active (always suppresses fast-forward).
    pub rebind_or_settings_active: bool,
}

/// Result of [`evaluate_fast_forward`] for a single 60 Hz logic frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FastForwardDecision {
    /// True when fast-forward should dismiss the active dialogue message this frame
    /// via `Game::auto_advance` scoped to `Game::frame()` (never via `raw_keys`).
    pub advance_message_this_frame: bool,
    /// True when a latched skip toggle (e.g. QuickDock "快进") should auto-clear
    /// because choices, title, save UI, or CE132 rebind/settings became active.
    pub clear_latched_skip_toggle: bool,
    /// True when any fast-forward source is currently active and not suppressed.
    pub any_source_active: bool,
}

/// Evaluates whether fast-forward skip should advance dialogue this logic frame.
///
/// Fast-forward is automatically suppressed on choice prompts, blocking overlays,
/// the title screen, the 12xxx save grid, and CE132 key-rebind/settings screens.
#[must_use]
pub const fn evaluate_fast_forward(ctx: FastForwardContext) -> FastForwardDecision {
    let suppressed_state =
        ctx.choices_active || ctx.save_ui_active || ctx.at_title || ctx.rebind_or_settings_active;
    let raw_requested = ctx.hold_skip_active || ctx.quick_dock_skip_active || ctx.gamepad_skip_held;

    if suppressed_state {
        return FastForwardDecision {
            advance_message_this_frame: false,
            clear_latched_skip_toggle: ctx.quick_dock_skip_active,
            any_source_active: false,
        };
    }

    if ctx.overlay_open || !raw_requested {
        return FastForwardDecision {
            advance_message_this_frame: false,
            clear_latched_skip_toggle: false,
            any_source_active: false,
        };
    }

    FastForwardDecision {
        advance_message_this_frame: ctx.message_active,
        clear_latched_skip_toggle: false,
        any_source_active: true,
    }
}

/// Computes the effective `Game::auto_advance` flag for one `Game::frame()` step
/// while keeping the player's persistent Auto toggle separate from transient
/// fast-forward holds.
#[must_use]
pub const fn effective_auto_advance(
    user_auto_advance: bool,
    decision: FastForwardDecision,
) -> bool {
    user_auto_advance || decision.advance_message_this_frame
}

/// Context evaluated by the scroll-wheel router.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WheelContext {
    /// A modal dialog is open (consumes wheel).
    pub modal_open: bool,
    /// The quick-settings panel is open (consumes wheel).
    pub quick_settings_open: bool,
    /// The dialogue backlog overlay is open.
    pub backlog_open: bool,
    /// Clean-view mode is active (ignores wheel).
    pub clean_view: bool,
    /// A WOLF choice panel is currently displayed.
    pub choices_active: bool,
    /// The WOLF 12xxx save-grid is currently displayed.
    pub save_ui_active: bool,
    /// A WOLF dialogue message box is currently active.
    pub message_active: bool,
}

/// Semantic action returned by [`route_wheel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelAction {
    /// Move the WOLF choice cursor (`-1` up, `+1` down).
    ChoiceMove(i32),
    /// Flip the 12xxx save-grid page (`-1` previous page, `+1` next page).
    SaveGridPage(i32),
    /// Open the dialogue backlog (triggered by scrolling up during dialogue).
    OpenBacklog,
    /// Scroll the already-open backlog (`>0` scroll up toward older, `<0` down).
    BacklogScroll(i32),
    /// No wheel action applies in the current state.
    None,
}

/// Routes a discrete mouse wheel delta (`delta > 0` = scroll up, `delta < 0` = scroll down).
#[must_use]
pub const fn route_wheel(delta: i32, ctx: WheelContext) -> WheelAction {
    if delta == 0 || ctx.modal_open || ctx.quick_settings_open || ctx.clean_view {
        return WheelAction::None;
    }
    if ctx.backlog_open {
        return WheelAction::BacklogScroll(delta);
    }
    if ctx.choices_active {
        return WheelAction::ChoiceMove(if delta > 0 { -1 } else { 1 });
    }
    if ctx.save_ui_active {
        return WheelAction::SaveGridPage(if delta > 0 { -1 } else { 1 });
    }
    if ctx.message_active && delta > 0 {
        return WheelAction::OpenBacklog;
    }
    WheelAction::None
}

/// Returns true if `code` toggles clean-view mode (`H`).
#[cfg(not(target_env = "ohos"))]
#[must_use]
pub const fn is_clean_view_key(code: KeyCode) -> bool {
    matches!(code, KeyCode::KeyH)
}

/// Returns true if `button` toggles clean-view mode (middle mouse button).
#[cfg(not(target_env = "ohos"))]
#[must_use]
pub const fn is_clean_view_mouse(button: MouseButton) -> bool {
    matches!(button, MouseButton::Middle)
}

/// Translates a `winit` mouse button to the WOLF button bitmask (`1` left, `2` right, `4` middle).
#[cfg(not(target_env = "ohos"))]
#[must_use]
pub const fn mouse_button_mask(button: MouseButton) -> u32 {
    match button {
        MouseButton::Left => MOUSE_LEFT,
        MouseButton::Right => MOUSE_RIGHT,
        MouseButton::Middle => MOUSE_MIDDLE,
        MouseButton::Back | MouseButton::Forward | MouseButton::Other(_) => 0,
    }
}

/// Maps a physical `winit::keyboard::KeyCode` to WOLF's raw keyboard code
/// (DirectInput set-1 scancode + 100), matching `wolf-cli/src/play.rs` and `WolfKeys.gd`.
#[cfg(not(target_env = "ohos"))]
#[must_use]
pub const fn keycode_to_raw_wolf_code(code: KeyCode) -> Option<i32> {
    use KeyCode as K;
    let scancode: u8 = match code {
        K::Escape => 0x01,
        K::Digit1 => 0x02,
        K::Digit2 => 0x03,
        K::Digit3 => 0x04,
        K::Digit4 => 0x05,
        K::Digit5 => 0x06,
        K::Digit6 => 0x07,
        K::Digit7 => 0x08,
        K::Digit8 => 0x09,
        K::Digit9 => 0x0A,
        K::Digit0 => 0x0B,
        K::Minus => 0x0C,
        K::Equal => 0x0D,
        K::Backspace => 0x0E,
        K::Tab => 0x0F,
        K::KeyQ => 0x10,
        K::KeyW => 0x11,
        K::KeyE => 0x12,
        K::KeyR => 0x13,
        K::KeyT => 0x14,
        K::KeyY => 0x15,
        K::KeyU => 0x16,
        K::KeyI => 0x17,
        K::KeyO => 0x18,
        K::KeyP => 0x19,
        K::BracketLeft => 0x1A,
        K::BracketRight => 0x1B,
        K::Enter | K::NumpadEnter => 0x1C,
        K::ControlLeft | K::ControlRight => 0x1D,
        K::KeyA => 0x1E,
        K::KeyS => 0x1F,
        K::KeyD => 0x20,
        K::KeyF => 0x21,
        K::KeyG => 0x22,
        K::KeyH => 0x23,
        K::KeyJ => 0x24,
        K::KeyK => 0x25,
        K::KeyL => 0x26,
        K::Semicolon => 0x27,
        K::Quote => 0x28,
        K::Backquote => 0x29,
        K::ShiftLeft => 0x2A,
        K::Backslash => 0x2B,
        K::KeyZ => 0x2C,
        K::KeyX => 0x2D,
        K::KeyC => 0x2E,
        K::KeyV => 0x2F,
        K::KeyB => 0x30,
        K::KeyN => 0x31,
        K::KeyM => 0x32,
        K::Comma => 0x33,
        K::Period => 0x34,
        K::Slash => 0x35,
        K::ShiftRight => 0x36,
        K::NumpadMultiply => 0x37,
        K::AltLeft | K::AltRight => 0x38,
        K::Space => 0x39,
        K::CapsLock => 0x3A,
        K::F1 => 0x3B,
        K::F2 => 0x3C,
        K::F3 => 0x3D,
        K::F4 => 0x3E,
        K::F5 => 0x3F,
        K::F6 => 0x40,
        K::F7 => 0x41,
        K::F8 => 0x42,
        K::F9 => 0x43,
        K::F10 => 0x44,
        K::NumLock => 0x45,
        K::ScrollLock => 0x46,
        K::Numpad7 | K::Home => 0x47,
        K::Numpad8 | K::ArrowUp => 0x48,
        K::Numpad9 | K::PageUp => 0x49,
        K::NumpadSubtract => 0x4A,
        K::Numpad4 | K::ArrowLeft => 0x4B,
        K::Numpad5 => 0x4C,
        K::Numpad6 | K::ArrowRight => 0x4D,
        K::NumpadAdd => 0x4E,
        K::Numpad1 | K::End => 0x4F,
        K::Numpad2 | K::ArrowDown => 0x50,
        K::Numpad3 | K::PageDown => 0x51,
        K::Numpad0 | K::Insert => 0x52,
        K::NumpadDecimal | K::Delete => 0x53,
        K::F11 => 0x57,
        K::F12 => 0x58,
        _ => return None,
    };
    Some(key::keyboard_code(scancode))
}

/// Maps a physical `winit::keyboard::KeyCode` to fixed `wolf_game::key::*` bits
/// (arrows, Enter, Backspace, Escape).
#[cfg(not(target_env = "ohos"))]
#[must_use]
pub const fn fixed_wolf_bit(code: KeyCode) -> u32 {
    use KeyCode as K;
    match code {
        K::ArrowUp | K::Numpad8 => key::UP,
        K::ArrowDown | K::Numpad2 => key::DOWN,
        K::ArrowLeft | K::Numpad4 => key::LEFT,
        K::ArrowRight | K::Numpad6 => key::RIGHT,
        K::Enter | K::NumpadEnter => key::OK,
        K::Backspace | K::Escape => key::CANCEL,
        _ => 0,
    }
}

/// Translates a `winit::keyboard::KeyCode` to the full `wolf_game::key::*` bitmask
/// using live `Sys52..57` bindings (`key_config[0/2/4]` = decide/cancel/sub).
#[cfg(not(target_env = "ohos"))]
#[must_use]
pub const fn keycode_to_wolf_bit(code: KeyCode, key_config: &[u32; 6]) -> u32 {
    let mut bits = fixed_wolf_bit(code);
    if let Some(raw) = keycode_to_raw_wolf_code(code) {
        let raw_u32 = raw as u32;
        if raw_u32 == key_config[0] || raw_u32 == WOLF_ENTER {
            bits |= key::OK;
        }
        if raw_u32 == key_config[2] || raw_u32 == WOLF_BACKSPACE || raw_u32 == WOLF_ESCAPE {
            bits |= key::CANCEL;
        }
        if raw_u32 == key_config[4] {
            bits |= key::SUB;
        }
    }
    bits
}

/// Translates a slice of held WOLF raw key codes into the `wolf_game::key::*` bitmask.
#[must_use]
pub fn bits_for_raw_codes(raw_codes: &[i32], key_config: &[u32; 6]) -> u32 {
    let mut bits = 0u32;
    for &raw in raw_codes {
        let code = raw as u32;
        match code {
            WOLF_UP => bits |= key::UP,
            WOLF_DOWN => bits |= key::DOWN,
            WOLF_LEFT => bits |= key::LEFT,
            WOLF_RIGHT => bits |= key::RIGHT,
            WOLF_ENTER => bits |= key::OK,
            WOLF_BACKSPACE | WOLF_ESCAPE => bits |= key::CANCEL,
            _ => {}
        }
        if code == key_config[0] {
            bits |= key::OK;
        }
        if code == key_config[2] {
            bits |= key::CANCEL;
        }
        if code == key_config[4] {
            bits |= key::SUB;
        }
    }
    bits
}

/// Completed touch gesture reported when the final finger lifts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchGesture {
    /// No discrete gesture emitted (drag, cancelled, or hold-skip release).
    None,
    /// Single-finger tap mapped to a logical left click at `[x, y]`.
    SingleTap([i32; 2]),
    /// Two-finger tap mapped to a right-click cancel.
    TwoFingerCancel,
    /// Rapid double-tap in an allowed menu/map context mapped to a right-click cancel.
    DoubleTapCancel,
}

/// Input snapshot consumed once per 60 Hz logic frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameInputSnapshot {
    /// Logical WOLF key bitmask (`wolf_game::key::*`).
    pub key_bits: u32,
    /// Raw WOLF key codes in press order (`scancode + 100`).
    pub raw_keys: Vec<i32>,
    /// Pointer position in `1024x576` logical coordinates (or `[-1, -1]` outside).
    pub mouse_pos: [i32; 2],
    /// Mouse button bitmask (`1` left, `2` right, `4` middle).
    pub mouse_buttons: u32,
    /// Accumulated discrete wheel notches since the previous logic tick.
    pub wheel_delta: i32,
    /// True while touch long-press fast-forward is engaged.
    pub hold_skip_active: bool,
}

impl FrameInputSnapshot {
    /// Returns `true` when this frame requests dialogue fast-forward skip via
    /// touch long-press (without polluting `raw_keys`).
    #[must_use]
    pub const fn fast_forward_requested(&self) -> bool {
        self.hold_skip_active
    }
}

#[derive(Clone, Copy, Debug)]
struct TouchContact {
    id: u64,
    start: [f32; 2],
    started_at: Instant,
    last_seen: Instant,
}

const SAVE_GRID_SWIPE_STEP: f32 = CHOICE_WHEEL_STEP;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveGridDragEvent {
    None,
    RowStep(i32),
    PageTurn(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragAxis {
    Vertical,
    Horizontal,
}

#[derive(Debug)]
struct SaveGridDrag {
    anchor_y: f32,
    axis: Option<DragAxis>,
    page_turned: bool,
    active: bool,
}

impl SaveGridDrag {
    fn update(&mut self, start: [f32; 2], pos: [f32; 2]) -> SaveGridDragEvent {
        let dx = pos[0] - start[0];
        let dy = pos[1] - start[1];
        if self.axis.is_none() {
            if dx.abs() >= SAVE_GRID_SWIPE_STEP && dx.abs() > dy.abs() * 1.25 {
                self.axis = Some(DragAxis::Horizontal);
                self.active = true;
                self.page_turned = true;
                return SaveGridDragEvent::PageTurn(if dx < 0.0 { 1 } else { -1 });
            }
            if dy.abs() >= SAVE_GRID_SWIPE_STEP && dy.abs() >= dx.abs() {
                self.axis = Some(DragAxis::Vertical);
                self.active = true;
            } else {
                return SaveGridDragEvent::None;
            }
        }
        match self.axis {
            Some(DragAxis::Horizontal) => SaveGridDragEvent::None,
            Some(DragAxis::Vertical) => {
                let steps = ((pos[1] - self.anchor_y) / SAVE_GRID_SWIPE_STEP) as i32;
                if steps != 0 {
                    self.anchor_y += steps as f32 * SAVE_GRID_SWIPE_STEP;
                    SaveGridDragEvent::RowStep(steps)
                } else {
                    SaveGridDragEvent::None
                }
            }
            None => SaveGridDragEvent::None,
        }
    }
}

#[derive(Debug)]
struct ChoiceDrag {
    anchor_y: f32,
    scrolling: bool,
    pending: i32,
}

impl ChoiceDrag {
    fn update(&mut self, start: [f32; 2], pos: [f32; 2]) {
        if !self.scrolling && (pos[1] - start[1]).abs() < (pos[0] - start[0]).abs() {
            return;
        }
        // WOLF uses positive notches for up. Keep sub-step travel across logic frames.
        let notches = ((self.anchor_y - pos[1]) / CHOICE_WHEEL_STEP) as i32;
        if notches != 0 {
            self.scrolling = true;
            self.anchor_y -= notches as f32 * CHOICE_WHEEL_STEP;
            self.pending = self.pending.saturating_add(notches);
        }
    }
}

const MAX_DEFERRED_CLICKS: usize = 16;

#[derive(Debug)]
struct DeferredClick {
    buttons: u32,
    pos: [i32; 2],
}

/// Stateful host input router with inter-frame edge latching and touch self-healing.
#[derive(Debug)]
pub struct InputRouter {
    gamepad_keys: u32,
    gamepad_mouse: u32,
    handoff_buttons: u32,
    deferred_clicks: VecDeque<DeferredClick>,
    gamepad_pos: Option<[i32; 2]>,
    #[cfg(not(target_env = "ohos"))]
    held_keys: Vec<KeyCode>,
    #[cfg(not(target_env = "ohos"))]
    latched_keys: Vec<KeyCode>,
    #[cfg(target_env = "ohos")]
    latched_raw_keys: Vec<i32>,
    mouse_pos: [i32; 2],
    mouse_held: u32,
    mouse_latched: u32,
    mouse_latched_pos: Option<[i32; 2]>,
    wheel_delta: i32,
    key_config: [u32; 6],
    touches: Vec<TouchContact>,
    choice_drag: Option<ChoiceDrag>,
    save_grid_drag: Option<SaveGridDrag>,
    touch_max_fingers: usize,
    touch_max_move: f32,
    gesture_cancelled: bool,
    touch_hold_skip_active: bool,
    touch_hold_fired: bool,
    touch_hold_no_msg_since: Option<Instant>,
    last_single_tap: Option<(Instant, [f32; 2])>,
    mouse_left_pressed_at: Option<Instant>,
    mouse_left_press_pos: [f32; 2],
    mouse_left_max_move: f32,
    mouse_hold_skip_active: bool,
    mouse_hold_fired: bool,
    mouse_hold_no_msg_since: Option<Instant>,
    hold_skip_active: bool,
}

impl Default for InputRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl InputRouter {
    /// Creates an empty input router with shipped `Sys52..57` defaults.
    #[must_use]
    pub fn new() -> Self {
        Self {
            gamepad_keys: 0,
            gamepad_mouse: 0,
            handoff_buttons: 0,
            deferred_clicks: VecDeque::new(),
            gamepad_pos: None,
            #[cfg(not(target_env = "ohos"))]
            held_keys: Vec::new(),
            #[cfg(not(target_env = "ohos"))]
            latched_keys: Vec::new(),
            #[cfg(target_env = "ohos")]
            latched_raw_keys: Vec::new(),
            mouse_pos: [-1, -1],
            mouse_held: 0,
            mouse_latched: 0,
            mouse_latched_pos: None,
            wheel_delta: 0,
            key_config: DEFAULT_KEY_CONFIG,
            touches: Vec::new(),
            choice_drag: None,
            save_grid_drag: None,
            touch_max_fingers: 0,
            touch_max_move: 0.0,
            gesture_cancelled: false,
            touch_hold_skip_active: false,
            touch_hold_fired: false,
            touch_hold_no_msg_since: None,
            last_single_tap: None,
            mouse_left_pressed_at: None,
            mouse_left_press_pos: [0.0, 0.0],
            mouse_left_max_move: 0.0,
            mouse_hold_skip_active: false,
            mouse_hold_fired: false,
            mouse_hold_no_msg_since: None,
            hold_skip_active: false,
        }
    }

    /// Updates live `Sys52..57` key bindings from `Game::live_settings().key_config`.
    pub fn set_key_config(&mut self, config: [u32; 6]) {
        self.key_config = config;
    }

    /// Latches a physical key press so even a sub-16.67 ms press+release is seen by
    /// the next logic frame.
    #[cfg(not(target_env = "ohos"))]
    pub fn latch_key_press(&mut self, code: KeyCode) {
        if !self.held_keys.contains(&code) {
            self.held_keys.push(code);
        }
        if !self.latched_keys.contains(&code) {
            self.latched_keys.push(code);
        }
    }

    #[cfg(not(target_env = "ohos"))]
    pub(crate) fn key_held(&self, code: KeyCode) -> bool {
        self.held_keys.contains(&code)
    }

    /// Releases a held physical key while keeping any unconsumed frame-edge latch intact.
    #[cfg(not(target_env = "ohos"))]
    pub fn release_key(&mut self, code: KeyCode) {
        self.held_keys.retain(|&held| held != code);
    }

    /// Latches a single-frame Escape/cancel edge without requiring `winit::keyboard::KeyCode`.
    pub(crate) fn latch_escape_cancel(&mut self) {
        #[cfg(not(target_env = "ohos"))]
        {
            self.latch_key_press(KeyCode::Escape);
            self.release_key(KeyCode::Escape);
        }
        #[cfg(target_env = "ohos")]
        {
            let raw = WOLF_ESCAPE as i32;
            if !self.latched_raw_keys.contains(&raw) {
                self.latched_raw_keys.push(raw);
            }
        }
    }

    // A virtual release must never release a physical key or mouse button.
    #[cfg(not(target_env = "ohos"))]
    pub(crate) fn update_gamepad(
        &mut self,
        held: u32,
        pressed: u32,
        pos: Option<[i32; 2]>,
        mouse_released: u32,
    ) {
        self.gamepad_keys = (self.gamepad_keys & held) | pressed;
        if pos.is_some() {
            self.gamepad_pos = pos;
            self.gamepad_mouse &= !mouse_released;
        } else {
            self.clear_gamepad_pointer();
        }
    }

    #[cfg(not(target_env = "ohos"))]
    pub(crate) fn press_gamepad_mouse(&mut self, button: u32) {
        self.gamepad_mouse |= button;
    }

    pub(crate) fn clear_gamepad_pointer(&mut self) {
        self.gamepad_mouse = 0;
        self.gamepad_pos = None;
    }

    pub(crate) fn clear_gamepad(&mut self) {
        self.gamepad_keys = 0;
        self.clear_gamepad_pointer();
    }

    /// Updates the current pointer position in `1024x576` logical coordinates.
    pub fn set_mouse_pos(&mut self, pos: [i32; 2]) {
        self.mouse_pos = pos;
    }

    /// Latches a mouse button press and its logical coordinate so a fast click+release
    /// within one logic tick never drops an edge.
    pub fn latch_mouse_click(&mut self, button_mask: u32, pos: [i32; 2]) {
        if button_mask == 0 {
            return;
        }
        self.mouse_pos = pos;
        if self.latch_pointer_edge(button_mask, Some(pos)) {
            self.mouse_held |= button_mask;
        }
    }

    fn latch_pointer_edge(&mut self, buttons: u32, pos: Option<[i32; 2]>) -> bool {
        if self.handoff_buttons & buttons == 0 && self.deferred_clicks.is_empty() {
            self.mouse_latched |= buttons;
            if pos.is_some() {
                self.mouse_latched_pos = pos;
            }
            return true;
        }
        // Reject excess presses before they can leak into an older click as held bits.
        if self.deferred_clicks.len() >= MAX_DEFERRED_CLICKS {
            return false;
        }
        self.deferred_clicks.push_back(DeferredClick {
            buttons,
            pos: pos.unwrap_or(self.mouse_pos),
        });
        true
    }

    /// Releases a held mouse button while keeping any unconsumed frame-edge latch intact.
    pub fn release_mouse_button(&mut self, button_mask: u32) {
        self.mouse_held &= !button_mask;
    }

    /// Accumulates discrete scroll-wheel notches (`>0` up, `<0` down).
    pub fn accumulate_wheel(&mut self, delta: i32) {
        self.wheel_delta = self.wheel_delta.saturating_add(delta);
    }

    /// Consumes the combined held + latched state for one 60 Hz logic frame and clears
    /// one-shot latches and wheel deltas.
    ///
    /// `raw_keys` carries strictly physical keyboard scancodes (`scancode + 100`) and
    /// never injects synthetic fast-forward codes so CE132 `0x101` key capture remains clean.
    pub fn consume_logic_frame_input(&mut self) -> FrameInputSnapshot {
        #[cfg(not(target_env = "ohos"))]
        let mut raw_keys = Vec::with_capacity(self.held_keys.len() + self.latched_keys.len());
        #[cfg(target_env = "ohos")]
        let mut raw_keys = Vec::with_capacity(self.latched_raw_keys.len());
        let mut key_bits = self.gamepad_keys;

        #[cfg(not(target_env = "ohos"))]
        for &code in self.held_keys.iter().chain(self.latched_keys.iter()) {
            key_bits |= keycode_to_wolf_bit(code, &self.key_config);
            if let Some(raw) = keycode_to_raw_wolf_code(code) {
                if !raw_keys.contains(&raw) {
                    raw_keys.push(raw);
                }
            }
        }
        #[cfg(target_env = "ohos")]
        {
            key_bits |= bits_for_raw_codes(&self.latched_raw_keys, &self.key_config);
            for &raw in &self.latched_raw_keys {
                if !raw_keys.contains(&raw) {
                    raw_keys.push(raw);
                }
            }
        }

        let physical = self.mouse_held | self.mouse_latched;
        let mut mouse_buttons = physical | self.gamepad_mouse;
        let mut mouse_pos = self
            .mouse_latched_pos
            .or(self.gamepad_pos)
            .unwrap_or(self.mouse_pos);
        let mut handoff = self.gamepad_mouse & !physical;
        if let Some(next) = self.deferred_clicks.front() {
            // A frame has one pointer position. Later held presses must not appear
            // at the head click's coordinates, even if the OS already reports them down.
            for click in &self.deferred_clicks {
                mouse_buttons &= !click.buttons;
            }
            // The VM needs a released frame before another edge on the same bit.
            if self.handoff_buttons & next.buttons == 0 {
                mouse_buttons |= next.buttons;
                mouse_pos = next.pos;
                handoff |= next.buttons;
                self.deferred_clicks.pop_front();
            }
        }
        self.handoff_buttons = handoff | (self.handoff_buttons & self.mouse_held & mouse_buttons);
        let mut wheel_delta = self.wheel_delta;
        if let Some(drag) = &mut self.choice_drag {
            wheel_delta = wheel_delta.saturating_add(std::mem::take(&mut drag.pending));
        }

        // The VM spends confirm/cancel inside a choice before recording its
        // previous keys. Replaying a held confirm would dismiss the next line.
        self.gamepad_keys &= !(key::OK | key::CANCEL);
        #[cfg(not(target_env = "ohos"))]
        self.latched_keys.clear();
        #[cfg(target_env = "ohos")]
        self.latched_raw_keys.clear();
        self.mouse_latched = 0;
        self.mouse_latched_pos = None;
        self.wheel_delta = 0;

        FrameInputSnapshot {
            key_bits,
            raw_keys,
            mouse_pos,
            mouse_buttons,
            wheel_delta,
            hold_skip_active: self.hold_skip_active,
        }
    }

    /// Resets all held/latched keyboard, mouse, wheel, and touch states on window focus
    /// loss or background suspension.
    pub fn clear_on_focus_loss(&mut self) {
        self.clear_gamepad();
        self.handoff_buttons = 0;
        self.deferred_clicks.clear();
        #[cfg(not(target_env = "ohos"))]
        {
            self.held_keys.clear();
            self.latched_keys.clear();
        }
        #[cfg(target_env = "ohos")]
        self.latched_raw_keys.clear();
        self.mouse_held = 0;
        self.mouse_latched = 0;
        self.mouse_latched_pos = None;
        self.wheel_delta = 0;
        self.reset_touch_state();
        self.reset_mouse_hold_state();
        self.clear_double_tap_history();
    }

    /// Clears recorded single-tap history so the next tap cannot complete a double-tap.
    pub fn clear_double_tap_history(&mut self) {
        self.last_single_tap = None;
    }

    pub(crate) fn owns_touch(&self, id: u64) -> bool {
        self.touches.iter().any(|contact| contact.id == id)
    }

    /// Records a new touch contact at `pos` (in logical pixels).
    pub fn on_touch_start(&mut self, id: u64, pos: [f32; 2], now: Instant) {
        self.on_touch_start_with_context(id, pos, now, false);
    }

    pub(crate) fn on_touch_start_with_context(
        &mut self,
        id: u64,
        pos: [f32; 2],
        now: Instant,
        allow_choice_drag: bool,
    ) {
        self.on_touch_start_with_modes(id, pos, now, allow_choice_drag, false);
    }

    pub(crate) fn on_touch_start_with_modes(
        &mut self,
        id: u64,
        pos: [f32; 2],
        now: Instant,
        allow_choice_drag: bool,
        allow_save_grid_drag: bool,
    ) {
        if !valid_touch_position(pos) {
            return;
        }
        if self.touches.is_empty() {
            self.reset_touch_state();
            if allow_choice_drag {
                self.choice_drag = Some(ChoiceDrag {
                    anchor_y: pos[1],
                    scrolling: false,
                    pending: 0,
                });
            }
            if allow_save_grid_drag {
                self.save_grid_drag = Some(SaveGridDrag {
                    anchor_y: pos[1],
                    axis: None,
                    page_turned: false,
                    active: false,
                });
            }
        }
        if let Some(existing) = self.touches.iter_mut().find(|c| c.id == id) {
            existing.last_seen = now;
        } else {
            self.touches.push(TouchContact {
                id,
                start: pos,
                started_at: now,
                last_seen: now,
            });
        }
        self.touch_max_fingers = self.touch_max_fingers.max(self.touches.len());
        if self.touch_max_fingers >= 2 {
            self.cancel_choice_drag();
            self.cancel_save_grid_drag();
            self.stop_touch_hold_skip();
            self.clear_double_tap_history();
        }
    }

    pub(crate) fn cancel_choice_drag(&mut self) {
        self.choice_drag = None;
    }

    pub(crate) fn cancel_save_grid_drag(&mut self) {
        self.save_grid_drag = None;
    }

    pub(crate) fn choice_scrolling(&self) -> bool {
        self.choice_drag.as_ref().is_some_and(|drag| drag.scrolling)
    }

    pub(crate) fn save_grid_drag_active(&self) -> bool {
        self.save_grid_drag.as_ref().is_some_and(|drag| drag.active)
    }

    /// Updates an active touch contact position and travel distance.
    pub fn on_touch_move(&mut self, id: u64, pos: [f32; 2], now: Instant) {
        let _ = self.on_touch_move_with_events(id, pos, now);
    }

    pub(crate) fn on_touch_move_with_events(
        &mut self,
        id: u64,
        pos: [f32; 2],
        now: Instant,
    ) -> SaveGridDragEvent {
        if !is_finite_pos(pos) {
            return SaveGridDragEvent::None;
        }
        let mut save_event = SaveGridDragEvent::None;
        if let Some(contact) = self.touches.iter_mut().find(|c| c.id == id) {
            contact.last_seen = now;
            if let Some(drag) = &mut self.choice_drag {
                drag.update(contact.start, pos);
            }
            if let Some(drag) = &mut self.save_grid_drag {
                save_event = drag.update(contact.start, pos);
            }
            let dist = hypot(pos[0] - contact.start[0], pos[1] - contact.start[1]);
            if dist > self.touch_max_move {
                self.touch_max_move = dist;
            }
            if self.touch_max_move >= TOUCH_TAP_MAX_MOVE {
                self.clear_double_tap_history();
                if self.touch_hold_skip_active {
                    self.stop_touch_hold_skip();
                }
            }
        }
        save_event
    }

    /// Ends a touch contact and evaluates single-tap / two-finger cancel gestures when
    /// the last finger lifts.
    pub fn on_touch_end(&mut self, id: u64, pos: [f32; 2], now: Instant) -> TouchGesture {
        self.on_touch_end_with_context(id, pos, now, false)
    }

    /// Ends a touch contact and evaluates single-tap, double-tap cancel (when
    /// `allow_double_tap_back` is true), or two-finger cancel when the last finger lifts.
    pub fn on_touch_end_with_context(
        &mut self,
        id: u64,
        pos: [f32; 2],
        now: Instant,
        allow_double_tap_back: bool,
    ) -> TouchGesture {
        self.prune_orphan_touches(now);
        let Some(idx) = self.touches.iter().position(|c| c.id == id) else {
            return TouchGesture::None;
        };
        let contact = self.touches.remove(idx);
        if !valid_touch_position(pos) {
            self.gesture_cancelled = true;
            self.stop_touch_hold_skip();
            self.clear_double_tap_history();
            if self.touches.is_empty() {
                self.reset_touch_state();
            }
            return TouchGesture::None;
        }
        let dist = hypot(pos[0] - contact.start[0], pos[1] - contact.start[1]);
        if dist > self.touch_max_move {
            self.touch_max_move = dist;
        }
        if self.touch_max_move >= TOUCH_TAP_MAX_MOVE {
            self.clear_double_tap_history();
        }
        if !self.touches.is_empty() {
            return TouchGesture::None;
        }

        let max_fingers = self.touch_max_fingers;
        let max_move = self.touch_max_move;
        let hold_consumed = self.touch_hold_skip_active || self.touch_hold_fired;
        let cancelled = self.gesture_cancelled;
        let drag = self.choice_drag.take();
        let save_drag = self.save_grid_drag.take();
        self.reset_touch_state();

        if cancelled || hold_consumed {
            self.clear_double_tap_history();
            return TouchGesture::None;
        }
        if let Some(drag) = drag.filter(|drag| drag.scrolling) {
            self.accumulate_wheel(drag.pending);
            return TouchGesture::None;
        }
        if save_drag.is_some_and(|drag| drag.active) {
            self.clear_double_tap_history();
            return TouchGesture::None;
        }
        if max_fingers >= 2 && max_move < TOUCH_TWO_FINGER_MAX_MOVE {
            self.clear_double_tap_history();
            self.latch_pointer_edge(MOUSE_RIGHT, None);
            return TouchGesture::TwoFingerCancel;
        }
        if max_fingers == 1 && max_move < TOUCH_TAP_MAX_MOVE {
            if allow_double_tap_back {
                if let Some((prev_t, prev_pos)) = self.last_single_tap {
                    if now.saturating_duration_since(prev_t) <= TOUCH_DOUBLE_TAP_WINDOW
                        && hypot(pos[0] - prev_pos[0], pos[1] - prev_pos[1])
                            <= TOUCH_DOUBLE_TAP_MAX_DIST
                    {
                        self.clear_double_tap_history();
                        self.latch_pointer_edge(MOUSE_RIGHT, None);
                        return TouchGesture::DoubleTapCancel;
                    }
                }
                self.last_single_tap = Some((now, pos));
            } else {
                self.clear_double_tap_history();
            }
            let tap = [
                (pos[0].round() as i32).clamp(0, 1023),
                (pos[1].round() as i32).clamp(0, 575),
            ];
            self.mouse_pos = tap;
            self.latch_pointer_edge(MOUSE_LEFT, Some(tap));
            return TouchGesture::SingleTap(tap);
        }
        self.clear_double_tap_history();
        TouchGesture::None
    }

    /// Cancels a touch contact (e.g. OS gesture interruption).
    ///
    /// Keeps `gesture_cancelled` active until every remaining finger lifts so
    /// a partially cancelled gesture can never emit a click, right-click cancel,
    /// or double-tap cancel.
    pub fn on_touch_cancel(&mut self, id: u64) {
        if self.owns_touch(id) {
            self.touches.retain(|c| c.id != id);
            self.gesture_cancelled = true;
            self.stop_touch_hold_skip();
            self.clear_double_tap_history();
        }
        if self.touches.is_empty() {
            self.reset_touch_state();
            self.clear_double_tap_history();
        }
    }

    /// Prunes any touch contacts idle for longer than [`ORPHAN_TOUCH_TIMEOUT`] (15 s).
    ///
    /// Returns the number of pruned contacts. When pruning clears the last contact,
    /// gesture state and hold-to-skip are automatically healed.
    pub fn prune_orphan_touches(&mut self, now: Instant) -> usize {
        if self.touches.is_empty() {
            return 0;
        }
        let before = self.touches.len();
        self.touches
            .retain(|c| now.saturating_duration_since(c.last_seen) <= ORPHAN_TOUCH_TIMEOUT);
        let pruned = before - self.touches.len();
        if pruned > 0 && self.touches.is_empty() {
            self.reset_touch_state();
            self.clear_double_tap_history();
        }
        pruned
    }

    /// Advances touch long-press fast-forward detection and orphan pruning.
    ///
    /// Engages hold-to-skip after [`LONG_PRESS_THRESHOLD`] (380 ms) of a stationary
    /// single finger while dialogue or a transition is active, refreshes `last_seen` on
    /// active ticks so stationary holds longer than 15 s are not misclassified as orphan
    /// contacts, and stops hold-to-skip when `choices_active` or `overlay_open` is true
    /// or after [`HOLD_SKIP_NO_MSG_GRACE`] without active dialogue/transition.
    pub fn update_touch_hold(
        &mut self,
        now: Instant,
        choices_active: bool,
        dialogue_or_transition_active: bool,
        overlay_open: bool,
    ) -> bool {
        if choices_active || overlay_open {
            self.stop_touch_hold_skip();
            self.prune_orphan_touches(now);
            return false;
        }

        if self.touch_hold_skip_active {
            if self.touches.len() != 1 || self.touch_max_move >= TOUCH_TAP_MAX_MOVE {
                self.stop_touch_hold_skip();
                self.prune_orphan_touches(now);
                return false;
            }
            if dialogue_or_transition_active {
                self.touch_hold_no_msg_since = None;
            } else {
                let since = *self.touch_hold_no_msg_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= HOLD_SKIP_NO_MSG_GRACE {
                    self.stop_touch_hold_skip();
                    self.prune_orphan_touches(now);
                    return false;
                }
            }
            // Refresh `last_seen` before pruning so a stationary finger holding skip
            // for > 15 s across long dialogue is never pruned as an orphan contact.
            self.touches[0].last_seen = now;
            return true;
        }

        self.prune_orphan_touches(now);

        if self.touches.len() == 1
            && self.touch_max_fingers == 1
            && self.touch_max_move < TOUCH_TAP_MAX_MOVE
            && dialogue_or_transition_active
            && !self.touch_hold_fired
        {
            let contact = self.touches[0];
            if now.saturating_duration_since(contact.started_at) >= LONG_PRESS_THRESHOLD {
                self.touch_hold_skip_active = true;
                self.touch_hold_fired = true;
                self.touch_hold_no_msg_since = None;
                self.clear_double_tap_history();
                self.sync_hold_skip_active();
            }
        }
        self.touch_hold_skip_active
    }

    /// Records a left mouse button press at `pos` (in logical pixels) for long-press detection.
    pub fn on_mouse_left_down(&mut self, pos: [f32; 2], now: Instant) {
        self.mouse_left_pressed_at = Some(now);
        self.mouse_left_press_pos = pos;
        self.mouse_left_max_move = 0.0;
        self.mouse_hold_skip_active = false;
        self.mouse_hold_fired = false;
        self.mouse_hold_no_msg_since = None;
        self.sync_hold_skip_active();
    }

    /// Updates cursor travel while left mouse button is held and stops mouse hold-skip on drag.
    pub fn on_mouse_move(&mut self, pos: [f32; 2]) {
        if self.mouse_left_pressed_at.is_some() {
            let dist = hypot(
                pos[0] - self.mouse_left_press_pos[0],
                pos[1] - self.mouse_left_press_pos[1],
            );
            if dist > self.mouse_left_max_move {
                self.mouse_left_max_move = dist;
            }
            if self.mouse_left_max_move >= TOUCH_TAP_MAX_MOVE && self.mouse_hold_skip_active {
                self.stop_mouse_hold_skip();
            }
        }
    }

    /// Clears left mouse button hold tracking on button release.
    pub fn on_mouse_left_up(&mut self) {
        self.reset_mouse_hold_state();
    }

    /// Advances mouse left-button long-press fast-forward detection.
    ///
    /// Engages hold-to-skip after [`LONG_PRESS_THRESHOLD`] (380 ms) of a stationary left
    /// press while dialogue or a transition is active, and stops on release, movement
    /// `>= TOUCH_TAP_MAX_MOVE`, `choices_active || overlay_open`, or after
    /// [`HOLD_SKIP_NO_MSG_GRACE`] once `dialogue_or_transition_active` turns false.
    pub fn update_mouse_hold(
        &mut self,
        now: Instant,
        choices_active: bool,
        dialogue_or_transition_active: bool,
        overlay_open: bool,
    ) -> bool {
        if choices_active || overlay_open {
            self.stop_mouse_hold_skip();
            return false;
        }

        if self.mouse_hold_skip_active {
            if self.mouse_left_pressed_at.is_none()
                || self.mouse_left_max_move >= TOUCH_TAP_MAX_MOVE
            {
                self.stop_mouse_hold_skip();
                return false;
            }
            if dialogue_or_transition_active {
                self.mouse_hold_no_msg_since = None;
            } else {
                let since = *self.mouse_hold_no_msg_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= HOLD_SKIP_NO_MSG_GRACE {
                    self.stop_mouse_hold_skip();
                    return false;
                }
            }
            return true;
        }

        if let Some(pressed_at) = self.mouse_left_pressed_at {
            if self.mouse_left_max_move < TOUCH_TAP_MAX_MOVE
                && dialogue_or_transition_active
                && !self.mouse_hold_fired
                && now.saturating_duration_since(pressed_at) >= LONG_PRESS_THRESHOLD
            {
                self.mouse_hold_skip_active = true;
                self.mouse_hold_fired = true;
                self.mouse_hold_no_msg_since = None;
                self.sync_hold_skip_active();
            }
        }
        self.mouse_hold_skip_active
    }

    /// Stops touch and mouse long-press fast-forward without discarding active contact tracking.
    pub fn stop_hold_skip(&mut self) {
        self.touch_hold_skip_active = false;
        self.touch_hold_no_msg_since = None;
        self.mouse_hold_skip_active = false;
        self.mouse_hold_no_msg_since = None;
        self.sync_hold_skip_active();
    }

    /// Number of currently tracked touch contacts.
    #[must_use]
    pub fn active_touch_count(&self) -> usize {
        self.touches.len()
    }

    /// Whether touch or mouse long-press fast-forward is currently active.
    #[must_use]
    pub const fn is_hold_skip_active(&self) -> bool {
        self.hold_skip_active
    }

    fn sync_hold_skip_active(&mut self) {
        self.hold_skip_active = self.touch_hold_skip_active || self.mouse_hold_skip_active;
    }

    fn stop_touch_hold_skip(&mut self) {
        self.touch_hold_skip_active = false;
        self.touch_hold_no_msg_since = None;
        self.sync_hold_skip_active();
    }

    fn stop_mouse_hold_skip(&mut self) {
        self.mouse_hold_skip_active = false;
        self.mouse_hold_no_msg_since = None;
        self.sync_hold_skip_active();
    }

    fn reset_touch_state(&mut self) {
        self.touches.clear();
        self.choice_drag = None;
        self.save_grid_drag = None;
        self.touch_max_fingers = 0;
        self.touch_max_move = 0.0;
        self.gesture_cancelled = false;
        self.touch_hold_skip_active = false;
        self.touch_hold_fired = false;
        self.touch_hold_no_msg_since = None;
        self.sync_hold_skip_active();
    }

    fn reset_mouse_hold_state(&mut self) {
        self.mouse_left_pressed_at = None;
        self.mouse_left_press_pos = [0.0, 0.0];
        self.mouse_left_max_move = 0.0;
        self.mouse_hold_skip_active = false;
        self.mouse_hold_fired = false;
        self.mouse_hold_no_msg_since = None;
        self.sync_hold_skip_active();
    }
}

fn is_finite_pos(pos: [f32; 2]) -> bool {
    pos[0].is_finite() && pos[1].is_finite()
}

fn valid_touch_position([x, y]: [f32; 2]) -> bool {
    (0.0..1024.0).contains(&x) && (0.0..576.0).contains(&y)
}

fn hypot(dx: f32, dy: f32) -> f32 {
    (dx * dx + dy * dy).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keycode_translation_matches_retail_defaults_and_custom_bindings() {
        assert_eq!(keycode_to_raw_wolf_code(KeyCode::KeyZ), Some(144));
        assert_eq!(keycode_to_raw_wolf_code(KeyCode::KeyX), Some(145));
        assert_eq!(keycode_to_raw_wolf_code(KeyCode::KeyC), Some(146));
        assert_eq!(keycode_to_raw_wolf_code(KeyCode::Enter), Some(128));
        assert_eq!(keycode_to_raw_wolf_code(KeyCode::NumpadEnter), Some(128));
        assert_eq!(keycode_to_raw_wolf_code(KeyCode::Backspace), Some(114));

        assert_eq!(
            keycode_to_wolf_bit(KeyCode::KeyZ, &DEFAULT_KEY_CONFIG),
            key::OK
        );
        assert_eq!(
            keycode_to_wolf_bit(KeyCode::KeyX, &DEFAULT_KEY_CONFIG),
            key::CANCEL
        );
        assert_eq!(
            keycode_to_wolf_bit(KeyCode::KeyC, &DEFAULT_KEY_CONFIG),
            key::SUB
        );
        assert_eq!(
            keycode_to_wolf_bit(KeyCode::ArrowUp, &DEFAULT_KEY_CONFIG),
            key::UP
        );
        assert_eq!(
            keycode_to_wolf_bit(KeyCode::ArrowDown, &DEFAULT_KEY_CONFIG),
            key::DOWN
        );
        assert_eq!(
            keycode_to_wolf_bit(KeyCode::ArrowLeft, &DEFAULT_KEY_CONFIG),
            key::LEFT
        );
        assert_eq!(
            keycode_to_wolf_bit(KeyCode::ArrowRight, &DEFAULT_KEY_CONFIG),
            key::RIGHT
        );

        // Rebinding decide from Z (144) to A (130) via live Sys52.
        let custom = [130, 16, 145, 32, 146, 64];
        assert_eq!(keycode_to_wolf_bit(KeyCode::KeyA, &custom), key::OK);
        assert_eq!(keycode_to_wolf_bit(KeyCode::KeyZ, &custom), 0);
        // Enter remains a fixed decide alias.
        assert_eq!(keycode_to_wolf_bit(KeyCode::Enter, &custom), key::OK);
    }

    #[test]
    fn desktop_parity_numpad_directions_keep_raw_codes_and_live_bindings() {
        use KeyCode as K;
        for (pad, arrow, raw, direction) in [
            (K::Numpad8, K::ArrowUp, 172, key::UP),
            (K::Numpad2, K::ArrowDown, 180, key::DOWN),
            (K::Numpad4, K::ArrowLeft, 175, key::LEFT),
            (K::Numpad6, K::ArrowRight, 177, key::RIGHT),
        ] {
            let mut router = InputRouter::new();
            router.latch_key_press(pad);
            router.release_key(pad);
            let tap = router.consume_logic_frame_input();
            assert_eq!(tap.raw_keys, [raw]);
            assert_eq!(tap.key_bits, direction, "{pad:?}");
            assert_eq!(router.consume_logic_frame_input().key_bits, 0);

            let mut bindings = DEFAULT_KEY_CONFIG;
            bindings[4] = raw as u32;
            router.set_key_config(bindings);
            router.latch_key_press(pad);
            router.latch_key_press(arrow);
            assert_eq!(router.consume_logic_frame_input().raw_keys, [raw]);
            router.release_key(arrow);
            let held = router.consume_logic_frame_input();
            assert_eq!(held.raw_keys, [raw]);
            assert_eq!(held.key_bits, direction | key::SUB);
        }
    }

    #[test]
    fn fast_press_and_release_between_frames_stays_latched() {
        let mut router = InputRouter::new();
        router.latch_key_press(KeyCode::KeyZ);
        router.release_key(KeyCode::KeyZ);
        router.latch_mouse_click(MOUSE_LEFT, [320, 240]);
        router.release_mouse_button(MOUSE_LEFT);
        // Moving cursor after click should not overwrite the latched click coordinate.
        router.set_mouse_pos([900, 500]);

        let frame1 = router.consume_logic_frame_input();
        assert_eq!(frame1.key_bits, key::OK);
        assert_eq!(frame1.raw_keys, vec![144]);
        assert_eq!(frame1.mouse_buttons, MOUSE_LEFT);
        assert_eq!(frame1.mouse_pos, [320, 240]);

        // Second frame has cleared latches and sees the latest pointer position.
        let frame2 = router.consume_logic_frame_input();
        assert_eq!(frame2.key_bits, 0);
        assert!(frame2.raw_keys.is_empty());
        assert_eq!(frame2.mouse_buttons, 0);
        assert_eq!(frame2.mouse_pos, [900, 500]);
    }

    #[test]
    fn deferred_click_overflow_preserves_accepted_positions_and_held_buttons() {
        let mut input = InputRouter::new();
        input.press_gamepad_mouse(MOUSE_LEFT);
        assert_eq!(input.consume_logic_frame_input().mouse_buttons, MOUSE_LEFT);
        input.clear_gamepad_pointer();
        for x in 0..MAX_DEFERRED_CLICKS {
            input.latch_mouse_click(MOUSE_LEFT, [x as i32, 30]);
            input.release_mouse_button(MOUSE_LEFT);
        }
        input.latch_mouse_click(MOUSE_RIGHT, [500, 30]);
        assert_eq!(input.deferred_clicks.len(), MAX_DEFERRED_CLICKS);
        for x in 0..MAX_DEFERRED_CLICKS {
            assert_eq!(input.consume_logic_frame_input().mouse_buttons, 0);
            let frame = input.consume_logic_frame_input();
            assert_eq!(
                (frame.mouse_buttons, frame.mouse_pos),
                (MOUSE_LEFT, [x as i32, 30])
            );
        }
        assert_eq!(input.consume_logic_frame_input().mouse_buttons, 0);
        input.release_mouse_button(MOUSE_RIGHT);
        input.latch_mouse_click(MOUSE_RIGHT, [600, 30]);
        assert_eq!(input.consume_logic_frame_input().mouse_buttons, MOUSE_RIGHT);
        assert_eq!(input.consume_logic_frame_input().mouse_buttons, MOUSE_RIGHT);
    }

    #[test]
    fn focus_loss_clears_keys_mouse_wheel_and_touches() {
        let mut router = InputRouter::new();
        let t0 = Instant::now();
        router.latch_key_press(KeyCode::ArrowRight);
        router.latch_mouse_click(MOUSE_RIGHT, [100, 100]);
        router.accumulate_wheel(3);
        router.on_touch_start(1, [500.0, 300.0], t0);
        router.update_touch_hold(t0 + LONG_PRESS_THRESHOLD, false, true, false);
        assert!(router.is_hold_skip_active());

        router.clear_on_focus_loss();
        assert_eq!(router.active_touch_count(), 0);
        assert!(!router.is_hold_skip_active());

        let snap = router.consume_logic_frame_input();
        assert_eq!(snap.key_bits, 0);
        assert_eq!(snap.mouse_buttons, 0);
        assert_eq!(snap.wheel_delta, 0);
        assert!(!snap.hold_skip_active);
    }

    #[test]
    fn escape_router_prioritizes_overlays_before_game_screens() {
        assert_eq!(
            route_escape(EscapeContext {
                modal_open: true,
                quick_settings_open: true,
                backlog_open: true,
                clean_view: true,
                in_submenu: true,
                ..EscapeContext::default()
            }),
            EscapeAction::CloseModal
        );
        assert_eq!(
            route_escape(EscapeContext {
                quick_settings_open: true,
                backlog_open: true,
                clean_view: true,
                ..EscapeContext::default()
            }),
            EscapeAction::CloseQuickSettings
        );
        assert_eq!(
            route_escape(EscapeContext {
                backlog_open: true,
                clean_view: true,
                ..EscapeContext::default()
            }),
            EscapeAction::CloseBacklog
        );
        assert_eq!(
            route_escape(EscapeContext {
                clean_view: true,
                in_submenu: true,
                ..EscapeContext::default()
            }),
            EscapeAction::ExitCleanView
        );
        assert_eq!(
            route_escape(EscapeContext {
                in_submenu: true,
                ..EscapeContext::default()
            }),
            EscapeAction::ForwardCancelToGame
        );
        assert_eq!(
            route_escape(EscapeContext {
                save_ui_active: true,
                ..EscapeContext::default()
            }),
            EscapeAction::ForwardCancelToGame
        );
        assert_eq!(
            route_escape(EscapeContext::default()),
            EscapeAction::ConfirmReturnToTitle
        );
    }

    #[test]
    fn wheel_router_covers_all_contexts() {
        assert_eq!(route_wheel(0, WheelContext::default()), WheelAction::None);
        assert_eq!(
            route_wheel(
                2,
                WheelContext {
                    backlog_open: true,
                    ..WheelContext::default()
                }
            ),
            WheelAction::BacklogScroll(2)
        );
        assert_eq!(
            route_wheel(
                1,
                WheelContext {
                    choices_active: true,
                    ..WheelContext::default()
                }
            ),
            WheelAction::ChoiceMove(-1)
        );
        assert_eq!(
            route_wheel(
                -1,
                WheelContext {
                    choices_active: true,
                    ..WheelContext::default()
                }
            ),
            WheelAction::ChoiceMove(1)
        );
        assert_eq!(
            route_wheel(
                1,
                WheelContext {
                    save_ui_active: true,
                    ..WheelContext::default()
                }
            ),
            WheelAction::SaveGridPage(-1)
        );
        assert_eq!(
            route_wheel(
                1,
                WheelContext {
                    message_active: true,
                    ..WheelContext::default()
                }
            ),
            WheelAction::OpenBacklog
        );
        assert_eq!(
            route_wheel(
                -1,
                WheelContext {
                    message_active: true,
                    ..WheelContext::default()
                }
            ),
            WheelAction::None
        );
        assert_eq!(
            route_wheel(
                1,
                WheelContext {
                    modal_open: true,
                    message_active: true,
                    ..WheelContext::default()
                }
            ),
            WheelAction::None
        );
    }

    #[test]
    fn clean_view_triggers_on_h_and_middle_click() {
        assert!(is_clean_view_key(KeyCode::KeyH));
        assert!(!is_clean_view_key(KeyCode::KeyL));
        assert!(is_clean_view_mouse(MouseButton::Middle));
        assert!(!is_clean_view_mouse(MouseButton::Left));
    }

    #[test]
    fn touch_long_press_engages_after_380ms_and_suppresses_during_choices() {
        let mut router = InputRouter::new();
        let t0 = Instant::now();
        router.on_touch_start(1, [400.0, 300.0], t0);

        // Before 380 ms: not yet active.
        assert!(!router.update_touch_hold(t0 + Duration::from_millis(300), false, true, false));

        // Suppressed when choices are active even past threshold.
        assert!(!router.update_touch_hold(t0 + Duration::from_millis(450), true, true, false));

        // Engages once choices are inactive and message is active.
        assert!(router.update_touch_hold(t0 + Duration::from_millis(450), false, true, false));
        let snap = router.consume_logic_frame_input();
        assert!(snap.hold_skip_active);
        assert!(snap.fast_forward_requested());
        // Fast-forward must never pollute `raw_keys` (which CE132 0x101 reads for key rebinding).
        assert!(!snap.raw_keys.contains(&WOLF_KEY_CTRL_SKIP));
        assert!(snap.raw_keys.is_empty());

        // Appearing choices immediately stops active hold-skip.
        assert!(!router.update_touch_hold(t0 + Duration::from_millis(500), true, true, false));

        // Lifting after hold-skip was fired must not emit a spurious tap.
        let gesture = router.on_touch_end(1, [400.0, 300.0], t0 + Duration::from_millis(520));
        assert_eq!(gesture, TouchGesture::None);
    }

    #[test]
    fn ctrl_skip_code_matches_directinput_left_ctrl_and_fast_forward_signal_is_clean() {
        assert_eq!(WOLF_KEY_CTRL_SKIP, 129);
        assert_eq!(
            keycode_to_raw_wolf_code(KeyCode::ControlLeft),
            Some(WOLF_KEY_CTRL_SKIP)
        );
        assert_eq!(
            keycode_to_raw_wolf_code(KeyCode::ControlRight),
            Some(WOLF_KEY_CTRL_SKIP)
        );
        // KeyW is 117 (`0x11 + 100`), never the Ctrl fast-forward code.
        assert_eq!(keycode_to_raw_wolf_code(KeyCode::KeyW), Some(117));
        assert_ne!(
            keycode_to_raw_wolf_code(KeyCode::KeyW),
            Some(WOLF_KEY_CTRL_SKIP)
        );

        // Active dialogue + any of the 3 fast-forward sources advances message via auto_advance.
        for (hold, dock, pad) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let dec = evaluate_fast_forward(FastForwardContext {
                hold_skip_active: hold,
                quick_dock_skip_active: dock,
                gamepad_skip_held: pad,
                message_active: true,
                ..FastForwardContext::default()
            });
            assert!(dec.advance_message_this_frame);
            assert!(dec.any_source_active);
            assert!(!dec.clear_latched_skip_toggle);
            assert!(effective_auto_advance(false, dec));
            assert!(effective_auto_advance(true, dec));
        }

        // Choices or CE132 key-rebind/settings immediately suppress fast-forward and clear latched dock toggle.
        for suppressed in [
            FastForwardContext {
                quick_dock_skip_active: true,
                gamepad_skip_held: true,
                message_active: true,
                choices_active: true,
                ..FastForwardContext::default()
            },
            FastForwardContext {
                quick_dock_skip_active: true,
                message_active: true,
                rebind_or_settings_active: true,
                ..FastForwardContext::default()
            },
            FastForwardContext {
                quick_dock_skip_active: true,
                message_active: true,
                save_ui_active: true,
                ..FastForwardContext::default()
            },
            FastForwardContext {
                quick_dock_skip_active: true,
                message_active: true,
                at_title: true,
                ..FastForwardContext::default()
            },
        ] {
            let dec = evaluate_fast_forward(suppressed);
            assert!(!dec.advance_message_this_frame);
            assert!(!dec.any_source_active);
            assert!(dec.clear_latched_skip_toggle);
            assert!(!effective_auto_advance(false, dec));
            // User's persistent Auto toggle stays untouched.
            assert!(effective_auto_advance(true, dec));
        }

        // Blocking overlay pauses fast-forward without clearing the user's dock toggle.
        let overlay_dec = evaluate_fast_forward(FastForwardContext {
            quick_dock_skip_active: true,
            message_active: true,
            overlay_open: true,
            ..FastForwardContext::default()
        });
        assert!(!overlay_dec.advance_message_this_frame);
        assert!(!overlay_dec.clear_latched_skip_toggle);
    }

    #[test]
    fn escape_router_distinguishes_root_title_menu_from_title_load_grid_and_submenus() {
        // Root title menu: Game::in_submenu() is true because the 3-row title menu is
        // an opcode-102 choice, yet Escape must open QuickSettings.
        assert_eq!(
            route_escape(EscapeContext {
                at_title: true,
                in_submenu: true,
                save_ui_active: false,
                ..EscapeContext::default()
            }),
            EscapeAction::OpenQuickSettings
        );

        // Title load-game grid (CE131): Escape must forward Cancel to close the grid.
        assert_eq!(
            route_escape(EscapeContext {
                at_title: true,
                in_submenu: true,
                save_ui_active: true,
                ..EscapeContext::default()
            }),
            EscapeAction::ForwardCancelToGame
        );

        // Explicit root-title helper distinguishes root title from a non-choice title submenu.
        assert_eq!(
            route_escape_with_root_title(
                EscapeContext {
                    at_title: true,
                    in_submenu: true,
                    save_ui_active: false,
                    ..EscapeContext::default()
                },
                true,
            ),
            EscapeAction::OpenQuickSettings
        );
        assert_eq!(
            route_escape_with_root_title(
                EscapeContext {
                    at_title: true,
                    in_submenu: true,
                    save_ui_active: false,
                    ..EscapeContext::default()
                },
                false,
            ),
            EscapeAction::ForwardCancelToGame
        );
    }

    #[test]
    fn stationary_hold_skip_survives_past_15_seconds_and_stops_after_dialogue_ends() {
        let mut router = InputRouter::new();
        let t0 = Instant::now();
        router.on_touch_start(1, [400.0, 300.0], t0);
        assert!(router.update_touch_hold(t0 + LONG_PRESS_THRESHOLD, false, true, false));

        // Simulate 25 seconds of continuous stationary hold-skip without any OS Move events.
        for secs in 1u64..=25 {
            let now = t0 + Duration::from_secs(secs);
            assert_eq!(router.prune_orphan_touches(now), 0);
            assert!(
                router.update_touch_hold(now, false, true, false),
                "hold-skip must stay active at {secs}s"
            );
            assert_eq!(router.active_touch_count(), 1);
        }

        // Dialogue ends: stays active during the 750 ms grace window, then disengages.
        let t_end = t0 + Duration::from_secs(26);
        assert!(router.update_touch_hold(t_end, false, false, false));
        assert!(router.update_touch_hold(t_end + Duration::from_millis(500), false, false, false));
        assert!(!router.update_touch_hold(t_end + HOLD_SKIP_NO_MSG_GRACE, false, false, false));
        assert!(!router.is_hold_skip_active());

        // If the OS also dropped the touch-up after hold-skip stopped, orphan cleanup still heals it.
        let t_abandoned =
            t_end + HOLD_SKIP_NO_MSG_GRACE + ORPHAN_TOUCH_TIMEOUT + Duration::from_millis(1);
        assert_eq!(router.prune_orphan_touches(t_abandoned), 1);
        assert_eq!(router.active_touch_count(), 0);
    }

    #[test]
    fn two_finger_tap_latches_right_click_cancel() {
        let mut router = InputRouter::new();
        let t0 = Instant::now();
        router.on_touch_start(1, [300.0, 200.0], t0);
        router.on_touch_start(2, [500.0, 220.0], t0 + Duration::from_millis(20));

        assert_eq!(
            router.on_touch_end(1, [305.0, 202.0], t0 + Duration::from_millis(80)),
            TouchGesture::None
        );
        assert_eq!(
            router.on_touch_end(2, [504.0, 218.0], t0 + Duration::from_millis(90)),
            TouchGesture::TwoFingerCancel
        );

        let snap = router.consume_logic_frame_input();
        assert_eq!(snap.mouse_buttons, MOUSE_RIGHT);
    }

    #[test]
    fn orphan_touch_contacts_self_heal_after_15_seconds() {
        let mut router = InputRouter::new();
        let t0 = Instant::now();
        router.on_touch_start(7, [200.0, 200.0], t0);
        assert_eq!(router.active_touch_count(), 1);

        // At 14.9 s: still alive.
        assert_eq!(
            router.prune_orphan_touches(t0 + Duration::from_millis(14_900)),
            0
        );
        assert_eq!(router.active_touch_count(), 1);

        // Past 15.0 s: pruned and state reset.
        assert_eq!(
            router.prune_orphan_touches(t0 + Duration::from_millis(15_001)),
            1
        );
        assert_eq!(router.active_touch_count(), 0);
        assert!(!router.is_hold_skip_active());
    }

    #[test]
    fn double_tap_back_fires_in_allowed_context_and_never_retriggers_on_triple_tap() {
        let mut router = InputRouter::new();
        let t0 = Instant::now();

        // Tap 1 emits SingleTap and latches MOUSE_LEFT.
        router.on_touch_start(1, [400.0, 300.0], t0);
        assert_eq!(
            router.on_touch_end_with_context(
                1,
                [400.0, 300.0],
                t0 + Duration::from_millis(30),
                true
            ),
            TouchGesture::SingleTap([400, 300])
        );
        let snap1 = router.consume_logic_frame_input();
        assert_eq!(snap1.mouse_buttons, MOUSE_LEFT);

        // Tap 2 within 300ms and 48px emits DoubleTapCancel and latches ONLY MOUSE_RIGHT.
        let t2 = t0 + Duration::from_millis(200);
        router.on_touch_start(2, [430.0, 320.0], t2);
        assert_eq!(
            router.on_touch_end_with_context(
                2,
                [430.0, 320.0],
                t2 + Duration::from_millis(20),
                true
            ),
            TouchGesture::DoubleTapCancel
        );
        let snap2 = router.consume_logic_frame_input();
        assert_eq!(snap2.mouse_buttons, MOUSE_RIGHT);
        assert_eq!(snap2.mouse_buttons & MOUSE_LEFT, 0);

        // Tap 3 immediately after does NOT re-trigger DoubleTapCancel.
        let t3 = t2 + Duration::from_millis(100);
        router.on_touch_start(3, [430.0, 320.0], t3);
        assert_eq!(
            router.on_touch_end_with_context(
                3,
                [430.0, 320.0],
                t3 + Duration::from_millis(20),
                true
            ),
            TouchGesture::SingleTap([430, 320])
        );
        let snap3 = router.consume_logic_frame_input();
        assert_eq!(snap3.mouse_buttons, MOUSE_LEFT);

        // Exceeding 300ms window or 48px distance does not emit DoubleTapCancel.
        let t4 = t3 + TOUCH_DOUBLE_TAP_WINDOW + Duration::from_millis(30);
        router.on_touch_start(4, [430.0, 320.0], t4);
        assert_eq!(
            router.on_touch_end_with_context(
                4,
                [430.0, 320.0],
                t4 + Duration::from_millis(10),
                true
            ),
            TouchGesture::SingleTap([430, 320])
        );
        let _ = router.consume_logic_frame_input();

        let t5 = t4 + Duration::from_millis(100);
        router.on_touch_start(5, [500.0, 320.0], t5);
        assert_eq!(
            router.on_touch_end_with_context(
                5,
                [500.0, 320.0],
                t5 + Duration::from_millis(10),
                true
            ),
            TouchGesture::SingleTap([500, 320])
        );
        let _ = router.consume_logic_frame_input();

        // Exact boundary (300ms, 48.0px) still counts as DoubleTapCancel.
        let t6_end = t5 + Duration::from_millis(10) + TOUCH_DOUBLE_TAP_WINDOW;
        router.on_touch_start(6, [548.0, 320.0], t6_end - Duration::from_millis(5));
        assert_eq!(
            router.on_touch_end_with_context(6, [548.0, 320.0], t6_end, true),
            TouchGesture::DoubleTapCancel
        );
    }

    #[test]
    fn double_tap_back_suppressed_in_forbidden_contexts_and_cleared_by_drags_or_focus_loss() {
        let mut router = InputRouter::new();
        let t0 = Instant::now();

        // Tap 1 in forbidden context (dialogue/transition/choices/root-title/overlay).
        router.on_touch_start(1, [200.0, 200.0], t0);
        assert_eq!(
            router.on_touch_end_with_context(
                1,
                [200.0, 200.0],
                t0 + Duration::from_millis(20),
                false
            ),
            TouchGesture::SingleTap([200, 200])
        );
        // Tap 2 in allowed context right after does not pair with the forbidden tap.
        router.on_touch_start(2, [200.0, 200.0], t0 + Duration::from_millis(80));
        assert_eq!(
            router.on_touch_end_with_context(
                2,
                [200.0, 200.0],
                t0 + Duration::from_millis(100),
                true
            ),
            TouchGesture::SingleTap([200, 200])
        );
        // Tap 3 in forbidden context never fires DoubleTapCancel and clears history.
        router.on_touch_start(3, [200.0, 200.0], t0 + Duration::from_millis(150));
        assert_eq!(
            router.on_touch_end_with_context(
                3,
                [200.0, 200.0],
                t0 + Duration::from_millis(170),
                false
            ),
            TouchGesture::SingleTap([200, 200])
        );
        router.on_touch_start(4, [200.0, 200.0], t0 + Duration::from_millis(220));
        assert_eq!(
            router.on_touch_end_with_context(
                4,
                [200.0, 200.0],
                t0 + Duration::from_millis(240),
                true
            ),
            TouchGesture::SingleTap([200, 200])
        );

        // Drag >= TOUCH_TAP_MAX_MOVE clears prior single-tap history.
        router.on_touch_start(5, [200.0, 200.0], t0 + Duration::from_millis(300));
        router.on_touch_move(5, [230.0, 200.0], t0 + Duration::from_millis(310));
        assert_eq!(
            router.on_touch_end_with_context(
                5,
                [230.0, 200.0],
                t0 + Duration::from_millis(320),
                true
            ),
            TouchGesture::None
        );
        router.on_touch_start(6, [200.0, 200.0], t0 + Duration::from_millis(350));
        assert_eq!(
            router.on_touch_end_with_context(
                6,
                [200.0, 200.0],
                t0 + Duration::from_millis(360),
                true
            ),
            TouchGesture::SingleTap([200, 200])
        );

        // Focus loss and explicit clear_double_tap_history wipe history.
        router.clear_on_focus_loss();
        router.on_touch_start(7, [200.0, 200.0], t0 + Duration::from_millis(400));
        assert_eq!(
            router.on_touch_end_with_context(
                7,
                [200.0, 200.0],
                t0 + Duration::from_millis(410),
                true
            ),
            TouchGesture::SingleTap([200, 200])
        );
        router.clear_double_tap_history();
        router.on_touch_start(8, [200.0, 200.0], t0 + Duration::from_millis(450));
        assert_eq!(
            router.on_touch_end_with_context(
                8,
                [200.0, 200.0],
                t0 + Duration::from_millis(460),
                true
            ),
            TouchGesture::SingleTap([200, 200])
        );

        // TwoFingerCancel still works in both allowed and forbidden contexts and clears history.
        let t_two = t0 + Duration::from_millis(500);
        router.on_touch_start(9, [300.0, 200.0], t_two);
        router.on_touch_start(10, [400.0, 200.0], t_two + Duration::from_millis(10));
        assert_eq!(
            router.on_touch_end_with_context(
                9,
                [300.0, 200.0],
                t_two + Duration::from_millis(40),
                false
            ),
            TouchGesture::None
        );
        assert_eq!(
            router.on_touch_end_with_context(
                10,
                [400.0, 200.0],
                t_two + Duration::from_millis(50),
                false
            ),
            TouchGesture::TwoFingerCancel
        );
    }

    #[test]
    fn touch_and_mouse_hold_skip_lifecycle_and_independence() {
        let mut router = InputRouter::new();
        let t0 = Instant::now();

        // Never engages when dialogue_or_transition_active is false (title / save grid / map).
        router.on_mouse_left_down([400.0, 300.0], t0);
        assert!(!router.update_mouse_hold(t0 + LONG_PRESS_THRESHOLD, false, false, false));
        assert!(!router.is_hold_skip_active());
        router.on_mouse_left_up();

        // Engages at 380ms during dialogue or transition.
        router.on_mouse_left_down([400.0, 300.0], t0);
        assert!(!router.update_mouse_hold(t0 + Duration::from_millis(379), false, true, false));
        assert!(router.update_mouse_hold(t0 + LONG_PRESS_THRESHOLD, false, true, false));
        assert!(router.is_hold_skip_active());
        assert!(router.consume_logic_frame_input().hold_skip_active);

        // update_touch_hold on desktop must NOT clobber active mouse hold-skip.
        assert!(!router.update_touch_hold(t0 + Duration::from_millis(400), false, false, false));
        assert!(router.is_hold_skip_active());

        // Grace window keeps mouse hold-skip alive until 750ms after dialogue/transition ends.
        let t_no_msg = t0 + Duration::from_millis(420);
        assert!(router.update_mouse_hold(t_no_msg, false, false, false));
        assert!(router.update_mouse_hold(
            t_no_msg + Duration::from_millis(700),
            false,
            false,
            false
        ));
        assert!(!router.update_mouse_hold(t_no_msg + HOLD_SKIP_NO_MSG_GRACE, false, false, false));
        assert!(!router.is_hold_skip_active());
        router.on_mouse_left_up();

        // Movement >= TOUCH_TAP_MAX_MOVE stops active mouse hold-skip immediately.
        let t1 = t0 + Duration::from_secs(2);
        router.on_mouse_left_down([100.0, 100.0], t1);
        assert!(router.update_mouse_hold(t1 + LONG_PRESS_THRESHOLD, false, true, false));
        router.on_mouse_move([100.0 + TOUCH_TAP_MAX_MOVE, 100.0]);
        assert!(!router.is_hold_skip_active());
        assert!(!router.update_mouse_hold(t1 + Duration::from_millis(450), false, true, false));
        router.on_mouse_left_up();

        // Choices or overlay stops mouse hold-skip immediately; release stops it immediately.
        let t2 = t0 + Duration::from_secs(4);
        router.on_mouse_left_down([100.0, 100.0], t2);
        assert!(router.update_mouse_hold(t2 + LONG_PRESS_THRESHOLD, false, true, false));
        assert!(!router.update_mouse_hold(t2 + Duration::from_millis(400), false, true, true));
        assert!(!router.is_hold_skip_active());
        router.on_mouse_left_up();

        let t3 = t0 + Duration::from_secs(6);
        router.on_mouse_left_down([100.0, 100.0], t3);
        assert!(router.update_mouse_hold(t3 + LONG_PRESS_THRESHOLD, false, true, false));
        router.on_mouse_left_up();
        assert!(!router.is_hold_skip_active());

        // Touch hold does not engage when dialogue_or_transition_active is false,
        // and update_mouse_hold must NOT clobber active touch hold-skip.
        let t4 = t0 + Duration::from_secs(8);
        router.on_touch_start(1, [300.0, 300.0], t4);
        assert!(!router.update_touch_hold(t4 + LONG_PRESS_THRESHOLD, false, false, false));
        assert!(router.update_touch_hold(t4 + LONG_PRESS_THRESHOLD, false, true, false));
        assert!(router.is_hold_skip_active());
        assert!(!router.update_mouse_hold(t4 + Duration::from_millis(400), true, false, true));
        assert!(router.is_hold_skip_active());
        assert_eq!(
            router.on_touch_end_with_context(
                1,
                [300.0, 300.0],
                t4 + Duration::from_millis(420),
                true
            ),
            TouchGesture::None
        );
        assert!(!router.is_hold_skip_active());
    }

    #[test]
    fn touch_cancel_blocks_remaining_fingers_until_all_lifted() {
        let mut router = InputRouter::new();
        let t0 = Instant::now();

        // Prime a previous tap so double-tap would fire if cancel failed to suppress it.
        router.on_touch_start(1, [400.0, 300.0], t0);
        assert_eq!(
            router.on_touch_end_with_context(
                1,
                [400.0, 300.0],
                t0 + Duration::from_millis(20),
                true
            ),
            TouchGesture::SingleTap([400, 300])
        );
        let _ = router.consume_logic_frame_input();

        // Multi-touch gesture where finger 2 is cancelled while finger 3 remains down.
        let t1 = t0 + Duration::from_millis(80);
        router.on_touch_start(2, [402.0, 300.0], t1);
        router.on_touch_start(3, [460.0, 300.0], t1 + Duration::from_millis(10));
        router.on_touch_cancel(2);
        assert_eq!(router.active_touch_count(), 1);

        // Lifting the remaining finger must emit None and latch no mouse buttons.
        assert_eq!(
            router.on_touch_end_with_context(
                3,
                [460.0, 300.0],
                t1 + Duration::from_millis(40),
                true
            ),
            TouchGesture::None
        );
        let snap = router.consume_logic_frame_input();
        assert_eq!(snap.mouse_buttons, 0);

        // Once all fingers are lifted, the next gesture works normally.
        let t2 = t1 + Duration::from_millis(100);
        router.on_touch_start(4, [200.0, 150.0], t2);
        assert_eq!(
            router.on_touch_end_with_context(
                4,
                [200.0, 150.0],
                t2 + Duration::from_millis(20),
                true
            ),
            TouchGesture::SingleTap([200, 150])
        );
        assert_eq!(router.consume_logic_frame_input().mouse_buttons, MOUSE_LEFT);
    }

    #[test]
    fn touch_end_prunes_orphans_and_ignores_non_finite_coordinates() {
        let mut router = InputRouter::new();
        let t0 = Instant::now();

        // Orphan contact idle > 15s is pruned inside on_touch_end_with_context.
        router.on_touch_start(1, [300.0, 200.0], t0);
        assert_eq!(
            router.on_touch_end_with_context(
                1,
                [300.0, 200.0],
                t0 + ORPHAN_TOUCH_TIMEOUT + Duration::from_millis(1),
                true
            ),
            TouchGesture::None
        );
        assert_eq!(router.active_touch_count(), 0);
        assert_eq!(router.consume_logic_frame_input().mouse_buttons, 0);

        // Non-finite start/move coordinates are ignored without poisoning state.
        let t1 = t0 + Duration::from_secs(20);
        router.on_touch_start(2, [f32::NAN, 100.0], t1);
        assert_eq!(router.active_touch_count(), 0);
        router.on_touch_start(3, [320.0, 240.0], t1);
        router.on_touch_move(3, [f32::INFINITY, 240.0], t1 + Duration::from_millis(10));
        assert_eq!(
            router.on_touch_end(3, [320.0, 240.0], t1 + Duration::from_millis(20)),
            TouchGesture::SingleTap([320, 240])
        );
        let _ = router.consume_logic_frame_input();

        // Non-finite end coordinates return None and latch no click.
        let t2 = t1 + Duration::from_millis(100);
        router.on_touch_start(4, [320.0, 240.0], t2);
        assert_eq!(
            router.on_touch_end(4, [f32::NAN, 240.0], t2 + Duration::from_millis(20)),
            TouchGesture::None
        );
        assert_eq!(router.active_touch_count(), 0);
        assert_eq!(router.consume_logic_frame_input().mouse_buttons, 0);

        // Non-finite end on one finger in a two-finger touch cancels the whole gesture.
        let t3 = t2 + Duration::from_millis(100);
        router.on_touch_start(5, [300.0, 200.0], t3);
        router.on_touch_start(6, [380.0, 200.0], t3 + Duration::from_millis(5));
        assert_eq!(
            router.on_touch_end(
                5,
                [f32::NEG_INFINITY, 200.0],
                t3 + Duration::from_millis(20)
            ),
            TouchGesture::None
        );
        assert_eq!(
            router.on_touch_end(6, [380.0, 200.0], t3 + Duration::from_millis(30)),
            TouchGesture::None
        );
        assert_eq!(router.consume_logic_frame_input().mouse_buttons, 0);
    }
}
