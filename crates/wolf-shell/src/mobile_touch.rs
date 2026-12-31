//! Shared `winit`-free mobile touch controller and overlay pointer dispatch.
//!
//! Used by both the `winit` desktop/Android/iOS shell (`app.rs`) and the native
//! HarmonyOS NEXT host (`ohos::lifecycle`), ensuring identical touch gestures,
//! quick-dock consumption, left-edge sidebar swipes, choice/save-grid dragging,
//! backlog scrolling, double-tap back gating, wake-touch swallowing, and modal
//! focus restoration without pulling `winit` into OHOS builds.

use std::time::{Duration, Instant};

use wolf_render::Renderer;

use crate::input::{valid_pointer_position, SaveGridDragEvent, TouchGesture, ORPHAN_TOUCH_TIMEOUT};
use crate::quick_dock::{self, DockTouchOutcome, EdgeSwipeAction, EdgeSwipeTracker};
use crate::session::ShellSession;
use crate::ui_render::{ViewportTransform, BACKLOG_CLOSE_RECT, BACKLOG_PANEL_RECT};
use crate::ui_state::{
    BacklogPointer, ModalDecision, ModalKind, QuickSettingsClick, SAVE_EXPORT_RECT,
    SAVE_IMPORT_RECT, SAVE_RETURN_RECT,
};

/// Touch ripple animation duration.
pub const TOUCH_RIPPLE_DURATION: Duration = Duration::from_millis(280);

/// Platform-neutral touch contact phase matching `winit::event::TouchPhase` and OHOS NDK.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MobileTouchPhase {
    Started,
    Moved,
    Ended,
    Cancelled,
}

/// Active touch ripple visual state in `1024x576` logical coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchRipple {
    pub pos: [f32; 2],
    pub started_at: Instant,
}

/// Logical surface that owned the initial touch contact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// Projects a `1024x576` game-logical coordinate into blocking-overlay panel coordinates.
#[must_use]
pub fn panel_point(session: &ShellSession, x: f32, y: f32) -> [f32; 2] {
    let transform = ViewportTransform::identity().for_blocking_overlay(
        &session.overlay,
        session.quick_dock.safe_area_insets_logical(),
    );
    [
        (x - transform.offset[0]) / transform.scale,
        (y - transform.offset[1]) / transform.scale,
    ]
}

/// Context check for mobile context-aware single-finger double-tap back.
#[must_use]
pub const fn allow_double_tap_back_in_context(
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

/// Evaluates [`allow_double_tap_back_in_context`] against live `session` state.
#[must_use]
pub fn allow_touch_double_tap_back(session: &ShellSession) -> bool {
    let overlay_open = session.overlay.any_blocking_overlay() || session.quick_dock.expanded;
    allow_double_tap_back_in_context(
        session.opts.touch_mode,
        session.game.message_active(),
        session.game.transition_active(),
        session.game.choices_active(),
        session.game.is_on_root_title_menu(),
        overlay_open,
        session.input.is_hold_skip_active(),
    )
}

/// Shared overlay and pointer dispatch for window events, touch events, and controller snapshots.
pub struct ShellInput<'a> {
    pub session: &'a mut ShellSession,
    pub renderer: Option<&'a mut Renderer>,
    pub owner_hwnd: Option<isize>,
    pub exit: &'a dyn Fn(),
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

    pub fn handle_overlay_left_click(&mut self, x: f32, y: f32) -> bool {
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

    pub fn handle_overlay_right_click(&mut self) -> bool {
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

/// Host follow-up signals emitted by [`MobileTouchController::handle_touch_event`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TouchEventOutcome {
    /// True when the event represents real user input that should wake idle throttling.
    pub had_input: bool,
    /// True when desktop hosts should hide/clear the gamepad virtual pointer.
    pub clear_gamepad_pointer: bool,
    /// True when mobile hosts should attempt noisy/interruption audio resume.
    pub maybe_resume_audio: bool,
    /// True when this touch just exited clean-view mode so desktop hosts clear mouse wheel/cursor state.
    pub wake_restore_ui: bool,
}

/// Stateful `winit`-free controller managing mobile touch gestures, edge swipes,
/// quick-dock consumption, wake-touch swallowing, ripple feedback, and modal focus restore.
#[derive(Debug)]
pub struct MobileTouchController {
    pub edge_swipe: EdgeSwipeTracker,
    pub touch_ripple: Option<TouchRipple>,
    pub touch_target: TouchTarget,
    pub touch_modal_focus: Option<(TouchTarget, usize)>,
    pub wake_touches: Vec<(u64, Instant)>,
}

impl Default for MobileTouchController {
    fn default() -> Self {
        Self::new()
    }
}

impl MobileTouchController {
    #[must_use]
    pub fn new() -> Self {
        Self {
            edge_swipe: EdgeSwipeTracker::new(),
            touch_ripple: None,
            touch_target: TouchTarget::Game,
            touch_modal_focus: None,
            wake_touches: Vec::new(),
        }
    }

    /// Clears transient touch feedback, wake touches, modal focus snapshot, and edge-swipe state.
    pub fn reset(&mut self) {
        self.touch_ripple = None;
        self.touch_modal_focus = None;
        self.wake_touches.clear();
        self.edge_swipe.reset();
    }

    /// Updates the left safe-area inset (in `1024x576` logical pixels) used for edge swipes.
    pub fn set_left_inset_logical(&mut self, inset: f32) {
        self.edge_swipe.set_left_inset_logical(inset);
    }

    /// Synchronizes display-cutout safe-area insets to both left-edge swipe recognition
    /// and the right-edge quick dock using `viewport`.
    pub fn sync_safe_area(&mut self, session: &mut ShellSession, viewport: ViewportTransform) {
        let logical_insets =
            quick_dock::safe_area_insets_logical(session.safe_area_insets(), viewport);
        self.set_left_inset_logical(logical_insets[0]);
        session
            .quick_dock
            .set_safe_area_insets_logical(logical_insets);
    }

    /// Returns the active ripple position and normalized progress `[0, 1)`, clearing expired ripples.
    pub fn current_ripple(&mut self, now: Instant) -> Option<([f32; 2], f32)> {
        let ripple = self.touch_ripple.as_ref()?;
        let elapsed = now.saturating_duration_since(ripple.started_at);
        if elapsed >= TOUCH_RIPPLE_DURATION {
            self.touch_ripple = None;
            return None;
        }
        let progress = elapsed.as_secs_f32() / TOUCH_RIPPLE_DURATION.as_secs_f32();
        Some((ripple.pos, progress.clamp(0.0, 0.999)))
    }

    /// Prunes stale touch contacts across `InputRouter`, backlog drag, and `QuickDock`.
    pub fn prune_orphan_contacts(&mut self, session: &mut ShellSession, now: Instant) {
        let removed = session.input.prune_orphan_touches(now);
        if removed > 0 {
            self.restore_modal_focus(session);
        }
        if self.touch_target == TouchTarget::Backlog {
            if removed > 0 {
                session.overlay.backlog.reset_input();
            }
            // A held finger cannot become a game hold or confirm a replacement panel.
            if session.input.active_touch_count() > 0
                && TouchTarget::current(session) != TouchTarget::Backlog
            {
                session.input.clear_on_focus_loss();
                session.overlay.backlog.reset_input();
            }
        }
        session.quick_dock.prune_orphan_touch(now);
    }

    fn remember_modal_focus(&mut self, session: &ShellSession) {
        self.touch_modal_focus = match (self.touch_target, session.overlay.modal.as_ref()) {
            (TouchTarget::Modal(_), Some(modal)) => Some((self.touch_target, modal.selected)),
            _ => None,
        };
    }

    fn restore_modal_focus(&mut self, session: &mut ShellSession) {
        let Some((target, selected)) = self.touch_modal_focus.take() else {
            return;
        };
        if target != self.touch_target || target != TouchTarget::current(session) {
            return;
        }
        if let Some(modal) = session.overlay.modal.as_mut() {
            modal.restore_focus(selected);
        }
    }

    fn handle_edge_swipe(
        &mut self,
        session: &mut ShellSession,
        touch_id: u64,
        action: EdgeSwipeAction,
    ) {
        match action {
            EdgeSwipeAction::None => return,
            EdgeSwipeAction::OpenStatusSidebar => {
                let _ = session.game.open_side_panel(0);
                session.input.set_mouse_pos([20, 120]);
            }
            EdgeSwipeAction::OpenItemSidebar => {
                let _ = session.game.open_side_panel(1);
                session.input.set_mouse_pos([20, 320]);
            }
            EdgeSwipeAction::CloseSidebar => {
                let _ = session.game.close_side_panels();
                session.input.set_mouse_pos([512, 288]);
            }
        }
        self.edge_swipe.reset();
        session.input.on_touch_cancel(touch_id);
        session.input.clear_double_tap_history();
    }

    fn update_release_guard_if_clear(session: &mut ShellSession, any_confirm_or_left_held: bool) {
        if !session.overlay.any_blocking_overlay() && !session.has_pending_saf_action() {
            session.update_release_guard(any_confirm_or_left_held);
        }
    }

    /// Processes a single platform-neutral touch event through the shared state machine.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_touch_event(
        &mut self,
        input: &mut ShellInput<'_>,
        touch_id: u64,
        phase: MobileTouchPhase,
        location_finite: bool,
        logical: Option<[i32; 2]>,
        now: Instant,
        any_confirm_or_left_held: bool,
    ) -> TouchEventOutcome {
        let mut outcome = TouchEventOutcome::default();

        self.wake_touches
            .retain(|&(_, last)| now.saturating_duration_since(last) <= ORPHAN_TOUCH_TIMEOUT);
        if let Some(index) = self.wake_touches.iter().position(|&(id, _)| id == touch_id) {
            if matches!(phase, MobileTouchPhase::Ended | MobileTouchPhase::Cancelled) {
                self.wake_touches.swap_remove(index);
            } else {
                self.wake_touches[index].1 = now;
            }
            return outcome;
        }
        if !location_finite {
            if self.touch_target == TouchTarget::Backlog && input.session.input.owns_touch(touch_id)
            {
                input.session.overlay.backlog.reset_input();
            }
            input.session.quick_dock.on_touch_cancel(touch_id);
            input.session.input.on_touch_cancel(touch_id);
            self.edge_swipe.reset();
            return outcome;
        }
        let logical = match logical {
            Some(logical) => logical,
            None if phase == MobileTouchPhase::Cancelled => [-1, -1],
            None => return outcome,
        };
        let mut phase = phase;
        if phase == MobileTouchPhase::Started {
            if !valid_pointer_position(logical) {
                return outcome;
            }
            let woke_clean_view =
                self.wake_touches.is_empty() && input.session.restore_clean_view();
            if woke_clean_view {
                self.edge_swipe.reset();
                self.touch_ripple = None;
                outcome.wake_restore_ui = true;
            }
            if !self.wake_touches.is_empty() || woke_clean_view {
                self.wake_touches.push((touch_id, now));
                outcome.had_input = true;
                input.session.note_input_received(now);
                outcome.maybe_resume_audio = true;
                return outcome;
            }
        } else if phase == MobileTouchPhase::Ended && !valid_pointer_position(logical) {
            phase = MobileTouchPhase::Cancelled;
        }
        if phase != MobileTouchPhase::Started
            || (self.touch_target == TouchTarget::Backlog
                && input.session.input.active_touch_count() > 0)
        {
            self.prune_orphan_contacts(input.session, now);
        }
        if phase != MobileTouchPhase::Started && !input.session.quick_dock.owns_touch(touch_id) {
            if !input.session.input.owns_touch(touch_id) {
                return outcome;
            }
            if self.touch_target != TouchTarget::current(input.session) {
                phase = MobileTouchPhase::Cancelled;
            }
        }
        if phase != MobileTouchPhase::Cancelled {
            outcome.had_input = true;
            outcome.clear_gamepad_pointer = true;
            if valid_pointer_position(logical) {
                input.session.note_input_received(now);
            }
        }
        let pos = [logical[0] as f32, logical[1] as f32];
        let allow_edge_swipe =
            !input.session.overlay.any_blocking_overlay() && !input.session.overlay.clean_view;
        let save_grid_open = input.session.game.save_grid_open();
        let sidebar_open =
            allow_edge_swipe && !save_grid_open && input.session.game.any_side_panel_open();
        let allow_choice_drag = allow_edge_swipe
            && input.session.game.choices_active()
            && (input.session.game.is_on_root_title_menu()
                || !input.session.game.blocking_system_menu_active());
        let allow_save_grid_drag = allow_edge_swipe && save_grid_open;
        if !allow_choice_drag || input.session.quick_dock.expanded {
            input.session.input.cancel_choice_drag();
        }
        if !allow_save_grid_drag || input.session.quick_dock.expanded {
            input.session.input.cancel_save_grid_drag();
        }
        match phase {
            MobileTouchPhase::Started => {
                outcome.maybe_resume_audio = true;
                input.session.input.prune_orphan_touches(now);
                let first_contact = input.session.input.active_touch_count() == 0;
                if !first_contact {
                    self.edge_swipe.reset();
                    input.session.input.cancel_choice_drag();
                    input.session.input.cancel_save_grid_drag();
                }
                let dock_outcome = if input.session.overlay.any_blocking_overlay() {
                    input.session.quick_dock.reset_input();
                    DockTouchOutcome::Ignored
                } else {
                    input
                        .session
                        .quick_dock
                        .on_touch_down(touch_id, pos[0], pos[1], now)
                };
                if let DockTouchOutcome::Triggered(btn) = dock_outcome {
                    input.session.handle_quick_dock_button(btn);
                }
                if dock_outcome.is_consumed() {
                    input.session.input.stop_hold_skip();
                    input.session.input.clear_double_tap_history();
                    return outcome;
                }
                if !allow_touch_double_tap_back(input.session) {
                    input.session.input.clear_double_tap_history();
                }
                if first_contact && allow_edge_swipe {
                    self.edge_swipe
                        .on_touch_down(touch_id, pos[0], pos[1], sidebar_open, now);
                } else {
                    self.edge_swipe.reset();
                }
                if first_contact {
                    self.touch_target = TouchTarget::current(input.session);
                    self.remember_modal_focus(input.session);
                    if input.session.overlay.modal.is_some() {
                        let [lx, ly] = panel_point(input.session, pos[0], pos[1]);
                        if let Some(modal) = input.session.overlay.modal.as_mut() {
                            modal.on_mouse_move(lx, ly);
                        }
                        let _ = input.session.set_save_return_hovered(false);
                        let _ = input.session.set_save_transfer_hover(false, false);
                    }
                    if self.touch_target == TouchTarget::Backlog {
                        let point = panel_point(input.session, pos[0], pos[1]);
                        input.session.overlay.backlog.begin_drag(
                            BacklogPointer::Touch(touch_id),
                            point,
                            now,
                        );
                    }
                }
                let started_in_edge_zone =
                    allow_edge_swipe && pos[0] <= self.edge_swipe.edge_zone_end_x();
                input.session.input.on_touch_start_with_modes(
                    touch_id,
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
            MobileTouchPhase::Moved => {
                input.session.quick_dock.on_touch_move(touch_id, now);
                if input.session.quick_dock.owns_touch(touch_id) {
                    input.session.input.stop_hold_skip();
                    return outcome;
                }
                if allow_edge_swipe {
                    let swipe =
                        self.edge_swipe
                            .on_touch_move(touch_id, pos[0], pos[1], sidebar_open, now);
                    if swipe != EdgeSwipeAction::None {
                        self.handle_edge_swipe(input.session, touch_id, swipe);
                        return outcome;
                    }
                } else {
                    self.edge_swipe.reset();
                }
                let save_event = input
                    .session
                    .input
                    .on_touch_move_with_events(touch_id, pos, now);
                match save_event {
                    SaveGridDragEvent::None => {}
                    SaveGridDragEvent::RowStep(delta) => {
                        input.session.game.step_save_grid_row(delta);
                    }
                    SaveGridDragEvent::PageTurn(delta) => {
                        input.session.game.step_save_grid_page(delta);
                    }
                }
                if self.touch_target == TouchTarget::Backlog && valid_pointer_position(logical) {
                    let [_, y] = panel_point(input.session, pos[0], pos[1]);
                    input
                        .session
                        .overlay
                        .backlog
                        .drag_to(BacklogPointer::Touch(touch_id), y, now);
                }
                if input.session.input.choice_scrolling()
                    || input.session.input.save_grid_drag_active()
                {
                    self.edge_swipe.reset();
                }
            }
            MobileTouchPhase::Ended => {
                let dock_outcome = input
                    .session
                    .quick_dock
                    .on_touch_up(touch_id, pos[0], pos[1], now);
                if dock_outcome.is_consumed() {
                    input.session.input.stop_hold_skip();
                    input.session.input.clear_double_tap_history();
                    Self::update_release_guard_if_clear(input.session, any_confirm_or_left_held);
                    return outcome;
                }
                if allow_edge_swipe {
                    let swipe =
                        self.edge_swipe
                            .on_touch_up(touch_id, pos[0], pos[1], sidebar_open, now);
                    if swipe != EdgeSwipeAction::None {
                        self.handle_edge_swipe(input.session, touch_id, swipe);
                        Self::update_release_guard_if_clear(
                            input.session,
                            any_confirm_or_left_held,
                        );
                        return outcome;
                    }
                } else {
                    self.edge_swipe.reset();
                }
                let allow_double_tap = allow_touch_double_tap_back(input.session);
                let target = self.touch_target;
                if target == TouchTarget::Backlog {
                    input
                        .session
                        .overlay
                        .backlog
                        .end_drag(BacklogPointer::Touch(touch_id), now);
                }
                let gesture = input.handle_touch_end(target, touch_id, pos, now, allow_double_tap);
                if matches!(gesture, TouchGesture::None) {
                    self.restore_modal_focus(input.session);
                } else {
                    self.touch_modal_focus = None;
                }
                Self::update_release_guard_if_clear(input.session, any_confirm_or_left_held);
            }
            MobileTouchPhase::Cancelled => {
                if self.touch_target == TouchTarget::Backlog {
                    input.session.overlay.backlog.reset_input();
                }
                input.session.quick_dock.on_touch_cancel(touch_id);
                self.edge_swipe.reset();
                input.session.input.on_touch_cancel(touch_id);
                self.restore_modal_focus(input.session);
                Self::update_release_guard_if_clear(input.session, any_confirm_or_left_held);
            }
        }
        outcome
    }
}
