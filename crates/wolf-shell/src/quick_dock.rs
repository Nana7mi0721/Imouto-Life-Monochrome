//! Mobile touch quick-dock bar, left-edge sidebar swipe recognizer, Android Back
//! 5-branch router, and first-launch staging progress SDF overlay.
//!
//! Pure logical-coordinate (`1024x576`) state and Pass 4 SDF geometry builders with
//! zero GPU or windowing dependencies so every touch lifecycle, swipe threshold,
//! routing branch, and visual layout is headlessly unit-testable.

use std::time::{Duration, Instant};

use wolf_render::{
    SdfBatch, SdfPrimitive, TextAlign, TextItem, LINE_HEIGHT_FACTOR, LOGICAL_H, LOGICAL_W,
    MAX_SIZE_PX, MIN_SIZE_PX,
};

use crate::android_entry::SafeAreaInsets;
use crate::android_staging::StagingProgress;
use crate::input::EscapeContext;
use crate::mobile_host::MobileStartupError;
use crate::ui_render::{UiOverlayFrame, ViewportTransform};
use crate::ui_state::Rect;

/// Timeout after which an unfinished dock touch without move/up events is pruned (15 s).
pub const TOUCH_ORPHAN_TIMEOUT: Duration = Duration::from_secs(15);
const EXPANDED_IDLE: Duration = Duration::from_secs(6);
const COLLAPSED_IDLE: Duration = Duration::from_secs(3);

/// Collapsed floating pill rectangle in `1024x576` logical coordinates.
///
/// Positioned below the top HUD bar and day badge (`y = 44..110`) on the right edge
/// with a 12 px safe margin so it never obscures gameplay controls.
pub const COLLAPSED_RECT: Rect = Rect::new(948.0, 112.0, 64.0, 36.0);

/// Expanded 5-button + collapse floating bar rectangle in `1024x576` logical coordinates.
pub const EXPANDED_PANEL_RECT: Rect = Rect::new(618.0, 112.0, 394.0, 44.0);

/// Left-edge swipe start zone width in logical pixels.
pub const EDGE_ZONE_WIDTH: f32 = 32.0;

/// Minimum horizontal travel in logical pixels to trigger a sidebar swipe.
pub const SWIPE_MIN_DX: f32 = 48.0;

/// Logical Y boundary splitting left-edge swipes into upper (status) vs lower (items).
pub const UPPER_LOWER_SPLIT_Y: f32 = 210.0;

/// Timeout after which an unfinished edge-swipe gesture is pruned (15 s).
pub const SWIPE_ORPHAN_TIMEOUT: Duration = Duration::from_secs(15);

/// Centered card rectangle for the first-launch staging progress overlay (`1024x576`).
pub const STAGING_CARD_RECT: Rect = Rect::new(212.0, 176.0, 600.0, 224.0);

/// Progress bar track rectangle inside [`STAGING_CARD_RECT`] (`1024x576`).
pub const STAGING_BAR_RECT: Rect = Rect::new(252.0, 276.0, 520.0, 18.0);

pub(crate) const STARTUP_EXIT_RECT: Rect = Rect::new(414.0, 316.0, 196.0, 60.0);

/// Internal layout metrics for [`EXPANDED_PANEL_RECT`].
const DOCK_PADDING: f32 = 6.0;
const DOCK_BUTTON_W: f32 = 64.0;
const DOCK_BUTTON_H: f32 = 32.0;
const DOCK_BUTTON_GAP: f32 = 6.0;
const DOCK_COLLAPSE_W: f32 = 32.0;

/// Maximum horizontal logical safe-area inset applied inside the `1024x576` viewport.
const MAX_SAFE_INSET_X_LOGICAL: f32 = 160.0;
/// Maximum vertical logical safe-area inset applied inside the `1024x576` viewport.
const MAX_SAFE_INSET_Y_LOGICAL: f32 = 96.0;

/// Logical margins of the visible canvas, including device cutouts in
/// `[left, top, right, bottom]` order. Only device overlap is capped.
#[must_use]
pub fn safe_area_insets_logical(insets: SafeAreaInsets, viewport: ViewportTransform) -> [f32; 4] {
    let scale = viewport.scale;
    if !scale.is_finite() || scale <= f32::EPSILON {
        return [0.0; 4];
    }

    let [left, top] = viewport.offset;
    let right = viewport.surface_size[0] as f32 - (left + LOGICAL_W as f32 * scale);
    let bottom = viewport.surface_size[1] as f32 - (top + LOGICAL_H as f32 * scale);
    let margins = [left, top, right, bottom];
    let crop = margins.map(|m| (-m / scale).max(0.0));
    let overlap = |device: i32, margin: f32| (device as f32 - margin.max(0.0)) / scale;
    let device = [
        sanitize_inset_x(overlap(insets.left, left)),
        sanitize_inset_y(overlap(insets.top, top)),
        sanitize_inset_x(overlap(insets.right, right)),
        sanitize_inset_y(overlap(insets.bottom, bottom)),
    ];
    let combined = std::array::from_fn(|i| crop[i] + device[i]);
    visible_insets(combined, crop)
}

/// Keep a positive area for the inverse pointer transform even if system bars overlap.
pub(crate) fn visible_insets(insets: [f32; 4], crop: [f32; 4]) -> [f32; 4] {
    let axis = |a: usize, b: usize, extent: f32| {
        let start = insets[a].max(crop[a]);
        let end = insets[b].max(crop[b]);
        if start + end < extent {
            (start, end)
        } else if crop[a] + crop[b] < extent {
            (crop[a], crop[b])
        } else {
            (0.0, 0.0)
        }
    };
    let (left, right) = axis(0, 2, LOGICAL_W as f32);
    let (top, bottom) = axis(1, 3, LOGICAL_H as f32);
    [left, top, right, bottom]
}

/// Full-surface dark backdrop for the first-launch staging screen.
const INK_STAGING_BACKDROP: [f32; 4] = [0.04, 0.04, 0.06, 0.96];
/// Primary dark-slate rounded panel background (aligned with `ui_render`).
const INK_PANEL_BG: [f32; 4] = [0.09, 0.10, 0.12, 0.96];
/// Secondary resting button surface background.
const INK_SURFACE_ALT: [f32; 4] = [0.14, 0.15, 0.18, 0.96];
/// Bright active toggle button fill.
const INK_CTRL_ACTIVE_BG: [f32; 4] = [0.92, 0.93, 0.96, 0.98];
/// Primary panel and active button border.
const INK_BORDER_MAIN: [f32; 4] = [0.82, 0.84, 0.88, 0.95];
/// Subtle inactive button and track border.
const INK_BORDER_SUB: [f32; 4] = [0.42, 0.44, 0.50, 0.85];
/// Thin internal horizontal divider fill.
const INK_DIVIDER: [f32; 4] = [0.82, 0.84, 0.88, 0.22];
/// Staging progress bar empty track fill.
const INK_PROGRESS_TRACK: [f32; 4] = [0.18, 0.19, 0.23, 0.96];
/// Staging progress bar active fill.
const INK_PROGRESS_FILL: [f32; 4] = [0.90, 0.92, 0.96, 0.98];
/// Staging error-state card border.
const INK_ERROR_BORDER: [f32; 4] = [0.92, 0.34, 0.34, 0.96];

/// Primary light ink for labels.
const TEXT_PRIMARY: [u8; 3] = [242, 243, 247];
/// Muted secondary ink for hints and file labels.
const TEXT_MUTED: [u8; 3] = [174, 176, 188];
/// High-contrast dark ink drawn on bright active buttons.
const TEXT_ACTIVE_DARK: [u8; 3] = [23, 24, 28];
/// Soft red ink for staging error messages.
const TEXT_ERROR: [u8; 3] = [245, 138, 138];

/// The five action buttons in the expanded mobile quick-dock bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuickDockButton {
    /// Dialogue backlog ("历史").
    History = 0,
    /// Auto-advance mode toggle ("自动").
    Auto = 1,
    /// Fast-forward skip mode toggle ("快进").
    Skip = 2,
    /// Clean-view UI hide toggle ("隐藏").
    HideUi = 3,
    /// Quick-settings / display panel ("显示").
    Settings = 4,
}

impl QuickDockButton {
    /// All five buttons in left-to-right layout order.
    pub const ALL: [Self; 5] = [
        Self::History,
        Self::Auto,
        Self::Skip,
        Self::HideUi,
        Self::Settings,
    ];

    /// Total number of quick-dock action buttons.
    pub const COUNT: usize = 5;

    /// Zero-based layout index (`0..5`).
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Converts a zero-based index (`0..5`) to a [`QuickDockButton`].
    #[must_use]
    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::History),
            1 => Some(Self::Auto),
            2 => Some(Self::Skip),
            3 => Some(Self::HideUi),
            4 => Some(Self::Settings),
            _ => None,
        }
    }

    /// Localized Chinese label matching `QuickDock.gd`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::History => "历史",
            Self::Auto => "自动",
            Self::Skip => "快进",
            Self::HideUi => "隐藏",
            Self::Settings => "显示",
        }
    }
}

/// Result of routing a touch event through [`QuickDockState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockTouchOutcome {
    /// Touch did not interact with the dock and should pass through to the game.
    Ignored,
    /// Collapsed pill tap expanded the dock; subsequent lift will also be swallowed.
    SwallowedToggleExpand,
    /// Outside tap or collapse button collapsed the dock; lift will also be swallowed.
    SwallowedCollapse,
    /// One of the 5 expanded action buttons was tapped.
    Triggered(QuickDockButton),
    /// Consumed a tracked touch lift, internal gap tap, or secondary finger.
    SwallowedPendingLift,
}

impl DockTouchOutcome {
    /// Returns `true` when the dock consumed the touch event.
    #[must_use]
    pub const fn is_consumed(self) -> bool {
        !matches!(self, Self::Ignored)
    }
}

/// State and touch lifecycle controller for the mobile floating quick-dock bar.
#[derive(Clone, Debug, PartialEq)]
pub struct QuickDockState {
    /// Whether the quick dock is visible and accepting touch input.
    pub visible: bool,
    /// Whether the 5-button floating action bar is currently expanded.
    pub expanded: bool,
    /// Active visual highlight indicator for Auto mode.
    pub auto_active: bool,
    /// Active visual highlight indicator for Skip mode.
    pub skip_active: bool,
    /// Active visual highlight indicator for clean-view (UI hidden) mode.
    pub clean_view_active: bool,
    /// Left logical margin including canvas cropping.
    pub left_inset_logical: f32,
    /// Top logical margin including canvas cropping.
    pub top_inset_logical: f32,
    /// Right logical margin including canvas cropping.
    pub right_inset_logical: f32,
    /// Bottom logical margin including canvas cropping.
    pub bottom_inset_logical: f32,
    /// Touch ID currently owned by the dock so its move/lift never leaks to the game.
    tracked_touch_id: Option<u64>,
    /// Last timestamp observed for `tracked_touch_id` (for 15 s orphan pruning).
    tracked_touch_last: Option<Instant>,
    idle_since: Option<Instant>,
    last_tick: Option<Instant>,
    alpha: f32,
}

impl Default for QuickDockState {
    fn default() -> Self {
        Self::new()
    }
}

impl QuickDockState {
    /// Timeout after which an abandoned tracked touch is self-healed.
    pub const TOUCH_ORPHAN_TIMEOUT: Duration = TOUCH_ORPHAN_TIMEOUT;
    /// Collapsed floating pill rectangle (`1024x576`).
    pub const COLLAPSED_RECT: Rect = COLLAPSED_RECT;
    /// Expanded floating action bar rectangle (`1024x576`).
    pub const EXPANDED_PANEL_RECT: Rect = EXPANDED_PANEL_RECT;

    /// Creates a visible, collapsed quick dock with no active toggles.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            visible: true,
            expanded: false,
            auto_active: false,
            skip_active: false,
            clean_view_active: false,
            left_inset_logical: 0.0,
            top_inset_logical: 0.0,
            right_inset_logical: 0.0,
            bottom_inset_logical: 0.0,
            tracked_touch_id: None,
            tracked_touch_last: None,
            idle_since: None,
            last_tick: None,
            alpha: 1.0,
        }
    }

    /// Stores the combined margins from [`safe_area_insets_logical`].
    /// Hit testing must invert the panel transform with the full canvas crop.
    pub fn set_safe_area_insets_logical(&mut self, insets: [f32; 4]) {
        [
            self.left_inset_logical,
            self.top_inset_logical,
            self.right_inset_logical,
            self.bottom_inset_logical,
        ] = visible_insets(insets, [0.0; 4]);
    }

    #[must_use]
    pub fn safe_area_insets_logical(&self) -> [f32; 4] {
        [
            self.left_inset_logical,
            self.top_inset_logical,
            self.right_inset_logical,
            self.bottom_inset_logical,
        ]
    }

    /// Updates the left-edge safe-area inset in logical pixels (`0.0..=160.0`).
    pub fn set_left_inset_logical(&mut self, inset: f32) {
        self.left_inset_logical = sanitize_inset_x(inset);
    }

    /// Updates the top-edge safe-area inset in logical pixels (`0.0..=96.0`).
    pub fn set_top_inset_logical(&mut self, inset: f32) {
        self.top_inset_logical = sanitize_inset_y(inset);
    }

    /// Updates the bottom-edge safe-area inset in logical pixels (`0.0..=96.0`).
    pub fn set_bottom_inset_logical(&mut self, inset: f32) {
        self.bottom_inset_logical = sanitize_inset_y(inset);
    }

    /// Updates the right-edge safe-area inset in logical pixels (`0.0..=160.0`).
    ///
    /// Both hit-testing and SDF rendering shift the collapsed pill and expanded bar
    /// leftward by this amount so right-edge display cutouts never clip the dock.
    pub fn set_right_inset_logical(&mut self, inset: f32) {
        self.right_inset_logical = sanitize_inset_x(inset);
    }

    /// Returns the active left-edge logical safe-area inset.
    #[must_use]
    pub const fn left_inset_logical(&self) -> f32 {
        self.left_inset_logical
    }

    /// Returns the active top-edge logical safe-area inset.
    #[must_use]
    pub const fn top_inset_logical(&self) -> f32 {
        self.top_inset_logical
    }

    /// Returns the active right-edge logical safe-area shift.
    #[must_use]
    pub const fn right_inset_logical(&self) -> f32 {
        self.right_inset_logical
    }

    /// Returns the active bottom-edge logical safe-area inset.
    #[must_use]
    pub const fn bottom_inset_logical(&self) -> f32 {
        self.bottom_inset_logical
    }

    /// Clamps a base logical rectangle against all four safe-area edges
    /// (`left`, `top`, `right`, `bottom`) while preserving its dimensions.
    fn place_rect(&self, base: Rect) -> Rect {
        let left_inset = if self.left_inset_logical.is_finite() {
            self.left_inset_logical.max(0.0)
        } else {
            0.0
        };
        let right_inset = if self.right_inset_logical.is_finite() {
            self.right_inset_logical.max(0.0)
        } else {
            0.0
        };
        let top_inset = if self.top_inset_logical.is_finite() {
            self.top_inset_logical.max(0.0)
        } else {
            0.0
        };
        let bottom_inset = if self.bottom_inset_logical.is_finite() {
            self.bottom_inset_logical.max(0.0)
        } else {
            0.0
        };

        let min_x = left_inset;
        let max_x = (LOGICAL_W as f32 - right_inset - base.w).max(min_x);
        let x = (base.x - right_inset).clamp(min_x, max_x);

        let min_y = if top_inset > 0.0 {
            top_inset + 8.0
        } else {
            0.0
        };
        let bottom_margin = if bottom_inset > 0.0 {
            bottom_inset + 8.0
        } else {
            8.0
        };
        let max_y = (LOGICAL_H as f32 - bottom_margin - base.h).max(0.0);
        let y = base.y.max(min_y).min(max_y);

        Rect::new(x, y, base.w, base.h)
    }

    /// Collapsed floating pill rectangle shifted by the active safe-area insets.
    #[must_use]
    pub fn collapsed_rect(&self) -> Rect {
        self.place_rect(Self::COLLAPSED_RECT)
    }

    /// Expanded floating action bar rectangle shifted by the active safe-area insets.
    #[must_use]
    pub fn expanded_panel_rect(&self) -> Rect {
        self.place_rect(Self::EXPANDED_PANEL_RECT)
    }

    /// Displacement `(dx, dy)` applied to the expanded panel by safe-area clamping.
    /// Child buttons must share this exact delta so draw and hit-test stay aligned.
    fn expanded_panel_shift(&self) -> (f32, f32) {
        let panel = self.expanded_panel_rect();
        (
            panel.x - Self::EXPANDED_PANEL_RECT.x,
            panel.y - Self::EXPANDED_PANEL_RECT.y,
        )
    }

    /// Expanded button `index` (`0..5`) rectangle shifted by the active safe-area insets.
    #[must_use]
    pub fn button_rect_shifted(&self, index: usize) -> Rect {
        let base = Self::button_rect(index);
        if base.w <= 0.0 || base.h <= 0.0 {
            return base;
        }
        let (dx, dy) = self.expanded_panel_shift();
        Rect::new(base.x + dx, base.y + dy, base.w, base.h)
    }

    /// Trailing `"×"` collapse button rectangle shifted by the active safe-area insets.
    #[must_use]
    pub fn collapse_button_rect_shifted(&self) -> Rect {
        let base = Self::collapse_button_rect();
        let (dx, dy) = self.expanded_panel_shift();
        Rect::new(base.x + dx, base.y + dy, base.w, base.h)
    }

    /// Returns which shifted expanded action button contains logical point `(x, y)`, if any.
    #[must_use]
    pub fn button_at_shifted(&self, x: f32, y: f32) -> Option<QuickDockButton> {
        QuickDockButton::ALL
            .into_iter()
            .find(|btn| self.button_rect_shifted(btn.index()).contains(x, y))
    }

    /// Logical bounding rectangle for expanded button `index` (`0..5`).
    ///
    /// Returns a zero-sized rectangle for out-of-range indices so hit-testing always fails.
    #[must_use]
    pub fn button_rect(index: usize) -> Rect {
        if index >= QuickDockButton::COUNT {
            return Rect::default();
        }
        let x = Self::EXPANDED_PANEL_RECT.x
            + DOCK_PADDING
            + (index as f32) * (DOCK_BUTTON_W + DOCK_BUTTON_GAP);
        let y = Self::EXPANDED_PANEL_RECT.y + (Self::EXPANDED_PANEL_RECT.h - DOCK_BUTTON_H) * 0.5;
        Rect::new(x, y, DOCK_BUTTON_W, DOCK_BUTTON_H)
    }

    /// Logical bounding rectangle for the trailing `"×"` collapse button inside the bar.
    #[must_use]
    pub fn collapse_button_rect() -> Rect {
        let x = Self::EXPANDED_PANEL_RECT.x + Self::EXPANDED_PANEL_RECT.w
            - DOCK_PADDING
            - DOCK_COLLAPSE_W;
        let y = Self::EXPANDED_PANEL_RECT.y + (Self::EXPANDED_PANEL_RECT.h - DOCK_BUTTON_H) * 0.5;
        Rect::new(x, y, DOCK_COLLAPSE_W, DOCK_BUTTON_H)
    }

    /// Returns which expanded action button contains logical point `(x, y)`, if any.
    #[must_use]
    pub fn button_at(x: f32, y: f32) -> Option<QuickDockButton> {
        QuickDockButton::ALL
            .into_iter()
            .find(|btn| Self::button_rect(btn.index()).contains(x, y))
    }

    /// Returns `true` when `button`'s active highlight indicator is currently lit.
    #[must_use]
    pub const fn is_button_active(&self, button: QuickDockButton) -> bool {
        match button {
            QuickDockButton::Auto => self.auto_active,
            QuickDockButton::Skip => self.skip_active,
            QuickDockButton::HideUi => self.clean_view_active,
            QuickDockButton::History | QuickDockButton::Settings => false,
        }
    }

    /// Returns `true` when any toggle indicator is active (renders collapsed status dot).
    #[must_use]
    pub const fn any_toggle_active(&self) -> bool {
        self.auto_active || self.skip_active || self.clean_view_active
    }

    /// Returns `true` when the QuickDock "快进" fast-forward skip toggle is engaged.
    #[must_use]
    pub const fn is_skip_requested(&self) -> bool {
        self.skip_active
    }

    /// Sets the QuickDock "快进" fast-forward skip toggle state.
    pub fn set_skip_active(&mut self, active: bool) {
        self.skip_active = active;
    }

    /// Clears the QuickDock "快进" skip toggle when suppressed (e.g., choices, title,
    /// save grid, or CE132 key-rebind screen).
    pub fn suppress_skip(&mut self) {
        self.skip_active = false;
    }

    /// Returns `true` if `id` is the touch contact currently owned by the dock.
    #[must_use]
    pub fn owns_touch(&self, id: u64) -> bool {
        self.tracked_touch_id == Some(id)
    }

    /// Collapses the expanded action bar.
    pub fn collapse(&mut self) {
        self.expanded = false;
        self.idle_since = None;
    }

    /// Clears tracked touch ownership on focus loss or platform suspend.
    pub fn reset_input(&mut self) {
        self.collapse();
        self.tracked_touch_id = None;
        self.tracked_touch_last = None;
        self.last_tick = None;
        self.alpha = 1.0;
    }

    /// Returns whether an idle scene needs to repaint the dock.
    pub(crate) fn tick(&mut self, now: Instant) -> bool {
        if !self.visible {
            return false;
        }
        let since = self.idle_since.get_or_insert(now);
        let collapsed = self.expanded && now.saturating_duration_since(*since) >= EXPANDED_IDLE;
        if collapsed {
            self.expanded = false;
            *since += EXPANDED_IDLE;
        }
        let target = if self.expanded {
            1.0
        } else if self.auto_active || self.skip_active {
            0.65
        } else if now.saturating_duration_since(*since) >= COLLAPSED_IDLE {
            0.28
        } else {
            1.0
        };
        let last = self.last_tick.replace(now).unwrap_or(now);
        let blend = (now.saturating_duration_since(last).as_secs_f32() * 8.0).min(1.0);
        let prev = self.alpha;
        self.alpha += (target - prev) * blend;
        if (target - self.alpha).abs() < 0.002 {
            self.alpha = target;
        }
        collapsed || self.alpha != prev
    }

    /// Prunes a stuck tracked touch if more than [`TOUCH_ORPHAN_TIMEOUT`] has elapsed
    /// since its last observed event. Returns `true` if a stale touch was cleared.
    pub fn prune_orphan_touch(&mut self, now: Instant) -> bool {
        let Some(last) = self.tracked_touch_last else {
            return false;
        };
        if now.saturating_duration_since(last) > Self::TOUCH_ORPHAN_TIMEOUT {
            self.tracked_touch_id = None;
            self.tracked_touch_last = None;
            return true;
        }
        false
    }

    /// Processes a touch-down event at logical `(x, y)` and timestamp `now`.
    pub fn on_touch_down(&mut self, id: u64, x: f32, y: f32, now: Instant) -> DockTouchOutcome {
        self.prune_orphan_touch(now);
        if !self.visible {
            return DockTouchOutcome::Ignored;
        }
        if let Some(tracked) = self.tracked_touch_id {
            if tracked != id {
                return DockTouchOutcome::SwallowedPendingLift;
            }
            self.tracked_touch_last = Some(now);
        }

        // A press can arrive before the next scheduled idle repaint.
        self.tick(now);
        self.idle_since = Some(now);
        if !self.expanded {
            if self.collapsed_rect().contains(x, y) {
                self.expanded = true;
                self.alpha = 1.0;
                self.tracked_touch_id = Some(id);
                self.tracked_touch_last = Some(now);
                return DockTouchOutcome::SwallowedToggleExpand;
            }
            if !self.auto_active && !self.skip_active {
                self.alpha = 1.0;
            }
            return DockTouchOutcome::Ignored;
        }

        // Expanded dock owns every touch-down so the matching lift never leaks to the game.
        self.tracked_touch_id = Some(id);
        self.tracked_touch_last = Some(now);

        if self.collapse_button_rect_shifted().contains(x, y) {
            self.expanded = false;
            return DockTouchOutcome::SwallowedCollapse;
        }
        if let Some(button) = self.button_at_shifted(x, y) {
            return DockTouchOutcome::Triggered(button);
        }
        if !self.expanded_panel_rect().contains(x, y) {
            self.expanded = false;
            return DockTouchOutcome::SwallowedCollapse;
        }
        DockTouchOutcome::SwallowedPendingLift
    }

    /// Refreshes the orphan-timeout timestamp when the tracked touch moves.
    pub fn on_touch_move(&mut self, id: u64, now: Instant) {
        if self.tracked_touch_id == Some(id) {
            self.tracked_touch_last = Some(now);
        }
    }

    /// Processes a touch-up event, swallowing the lift of any dock-owned contact so
    /// expanding, activating, or outside-tapping to collapse never leaks a click.
    pub fn on_touch_up(&mut self, id: u64, _x: f32, _y: f32, now: Instant) -> DockTouchOutcome {
        self.prune_orphan_touch(now);
        if self.tracked_touch_id == Some(id) {
            self.tracked_touch_id = None;
            self.tracked_touch_last = None;
            return DockTouchOutcome::SwallowedPendingLift;
        }
        DockTouchOutcome::Ignored
    }

    /// Releases QuickDock touch capture cleanly if `id` is the currently tracked contact.
    pub fn on_touch_cancel(&mut self, id: u64) {
        if self.tracked_touch_id == Some(id) {
            self.reset_input();
        }
    }
}

/// Semantic sidebar gesture recognized by [`EdgeSwipeTracker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeSwipeAction {
    /// No sidebar gesture triggered.
    None,
    /// Left-edge rightward swipe in the upper region (`start_y < 210.0`).
    OpenStatusSidebar,
    /// Left-edge rightward swipe in the lower region (`start_y >= 210.0`).
    OpenItemSidebar,
    /// Leftward swipe while a sidebar is currently open.
    CloseSidebar,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ActiveEdgeSwipe {
    id: u64,
    start_x: f32,
    start_y: f32,
    started_at_edge: bool,
    last_seen: Instant,
    fired: bool,
}

/// Single-gesture recognizer for left-edge sidebar open swipes and left-drag closes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EdgeSwipeTracker {
    active: Option<ActiveEdgeSwipe>,
    /// Left-edge safe-area cutout shift in `1024x576` logical pixels (`0.0..=160.0`).
    pub left_inset_logical: f32,
}

impl EdgeSwipeTracker {
    /// Left-edge start zone width (`x <= left_inset_logical + 32.0`).
    pub const EDGE_ZONE_WIDTH: f32 = EDGE_ZONE_WIDTH;
    /// Minimum horizontal drag distance (`>= 48.0`).
    pub const SWIPE_MIN_DX: f32 = SWIPE_MIN_DX;
    /// Logical Y split between upper status sidebar (`< 210.0`) and lower item sidebar (`>= 210.0`).
    pub const UPPER_LOWER_SPLIT_Y: f32 = UPPER_LOWER_SPLIT_Y;
    /// Timeout after which an abandoned swipe gesture is pruned (15 s).
    pub const SWIPE_ORPHAN_TIMEOUT: Duration = SWIPE_ORPHAN_TIMEOUT;

    /// Creates an idle edge-swipe tracker with default `0.0` left safe-area inset.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active: None,
            left_inset_logical: 0.0,
        }
    }

    /// Updates the left-edge safe-area inset in logical pixels (`0.0..=160.0`), shifting
    /// the left-edge trigger zone rightward past any display cutout (`x <= left_inset + EDGE_ZONE_WIDTH`).
    pub fn set_left_inset_logical(&mut self, inset: f32) {
        self.left_inset_logical = if inset.is_finite() {
            inset.clamp(0.0, MAX_SAFE_INSET_X_LOGICAL)
        } else {
            0.0
        };
    }

    /// Alias for [`Self::set_left_inset_logical`].
    pub fn set_left_inset(&mut self, inset: f32) {
        self.set_left_inset_logical(inset);
    }

    /// Returns the active left-edge logical safe-area shift.
    #[must_use]
    pub const fn left_inset_logical(&self) -> f32 {
        self.left_inset_logical
    }

    /// Returns the rightmost logical X coordinate considered inside the left-edge start zone.
    #[must_use]
    pub fn edge_zone_end_x(&self) -> f32 {
        self.left_inset_logical + Self::EDGE_ZONE_WIDTH
    }

    /// Returns `true` when a touch contact is currently being tracked.
    #[must_use]
    pub const fn is_tracking(&self) -> bool {
        self.active.is_some()
    }

    /// Clears any in-flight swipe gesture (e.g. on focus loss or suspend) while keeping
    /// the configured display cutout inset intact.
    pub fn reset(&mut self) {
        self.active = None;
    }

    /// Prunes an abandoned swipe contact older than [`SWIPE_ORPHAN_TIMEOUT`].
    /// Returns `true` if a stale gesture was cleared.
    pub fn prune_orphan(&mut self, now: Instant) -> bool {
        let Some(active) = self.active else {
            return false;
        };
        if now.saturating_duration_since(active.last_seen) > Self::SWIPE_ORPHAN_TIMEOUT {
            self.active = None;
            return true;
        }
        false
    }

    /// Begins tracking a candidate gesture if the touch starts inside the left edge zone
    /// (`x <= left_inset_logical + EDGE_ZONE_WIDTH`) or while a sidebar is open (to allow
    /// swiping left to close it).
    pub fn on_touch_down(&mut self, id: u64, x: f32, y: f32, sidebar_open: bool, now: Instant) {
        self.prune_orphan(now);
        if let Some(active) = self.active {
            if active.id != id {
                self.reset();
            }
            return;
        }
        let started_at_edge = x <= self.left_inset_logical + Self::EDGE_ZONE_WIDTH;
        if started_at_edge || sidebar_open {
            self.active = Some(ActiveEdgeSwipe {
                id,
                start_x: x,
                start_y: y,
                started_at_edge,
                last_seen: now,
                fired: false,
            });
        }
    }

    /// Evaluates horizontal drag progress for the tracked contact.
    pub fn on_touch_move(
        &mut self,
        id: u64,
        x: f32,
        y: f32,
        sidebar_open: bool,
        now: Instant,
    ) -> EdgeSwipeAction {
        self.prune_orphan(now);
        let Some(active) = self.active.as_mut() else {
            return EdgeSwipeAction::None;
        };
        if active.id != id {
            return EdgeSwipeAction::None;
        }
        active.last_seen = now;
        Self::evaluate_drag(active, x, y, sidebar_open)
    }

    /// Finalizes the tracked gesture on touch-up (also catching rapid flicks with no
    /// intermediate move events) and clears tracking state.
    pub fn on_touch_up(
        &mut self,
        id: u64,
        x: f32,
        y: f32,
        sidebar_open: bool,
        now: Instant,
    ) -> EdgeSwipeAction {
        self.prune_orphan(now);
        let Some(mut active) = self.active else {
            return EdgeSwipeAction::None;
        };
        if active.id != id {
            return EdgeSwipeAction::None;
        }
        let action = Self::evaluate_drag(&mut active, x, y, sidebar_open);
        self.active = None;
        action
    }

    fn evaluate_drag(
        active: &mut ActiveEdgeSwipe,
        x: f32,
        y: f32,
        sidebar_open: bool,
    ) -> EdgeSwipeAction {
        if active.fired {
            return EdgeSwipeAction::None;
        }
        let dx = x - active.start_x;
        let dy = y - active.start_y;
        if dx.abs() <= dy.abs() {
            return EdgeSwipeAction::None;
        }
        if sidebar_open && dx <= -Self::SWIPE_MIN_DX {
            active.fired = true;
            return EdgeSwipeAction::CloseSidebar;
        }
        if !sidebar_open && active.started_at_edge && dx >= Self::SWIPE_MIN_DX {
            active.fired = true;
            return if active.start_y < Self::UPPER_LOWER_SPLIT_Y {
                EdgeSwipeAction::OpenStatusSidebar
            } else {
                EdgeSwipeAction::OpenItemSidebar
            };
        }
        EdgeSwipeAction::None
    }
}

/// Overlay state snapshot evaluated by the 5-branch Android Back router.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AndroidBackContext {
    /// A frontend confirmation or recovery modal is open.
    pub modal_open: bool,
    /// The quick-settings overlay is open.
    pub quick_settings_open: bool,
    /// The dialogue backlog overlay is open.
    pub backlog_open: bool,
    /// Clean-view (UI hidden) mode is active.
    pub clean_view: bool,
}

impl From<EscapeContext> for AndroidBackContext {
    fn from(ctx: EscapeContext) -> Self {
        Self {
            modal_open: ctx.modal_open,
            quick_settings_open: ctx.quick_settings_open,
            backlog_open: ctx.backlog_open,
            clean_view: ctx.clean_view,
        }
    }
}

/// Action returned by [`route_android_back`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AndroidBackAction {
    /// Dismiss the active modal dialog.
    CloseModal,
    /// Close the quick-settings overlay.
    CloseQuickSettings,
    /// Close the dialogue backlog overlay.
    CloseBacklog,
    /// Leave clean-view mode and restore hidden UI layers.
    ExitCleanView,
    /// Forward a cancel input to the WOLF runtime, or show an exit confirmation dialog.
    ForwardCancelOrConfirmExit,
}

/// Routes an Android Back gesture/button press across the 5 precedence branches.
#[must_use]
pub const fn route_android_back(ctx: AndroidBackContext) -> AndroidBackAction {
    if ctx.modal_open {
        AndroidBackAction::CloseModal
    } else if ctx.quick_settings_open {
        AndroidBackAction::CloseQuickSettings
    } else if ctx.backlog_open {
        AndroidBackAction::CloseBacklog
    } else if ctx.clean_view {
        AndroidBackAction::ExitCleanView
    } else {
        AndroidBackAction::ForwardCancelOrConfirmExit
    }
}

/// A single destination for the Android system Back event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AndroidBackOutcome {
    /// Dismiss the active modal dialog.
    CloseModal,
    /// Close the quick-settings overlay.
    CloseQuickSettings,
    /// Close the dialogue backlog overlay.
    CloseBacklog,
    /// Leave clean-view mode and restore hidden UI layers.
    ExitCleanView,
    /// Show `ModalKind::ConfirmQuit` on the root title menu.
    ConfirmQuit,
    /// Close the open status or inventory panel before changing screens.
    CloseSidePanel,
    /// Ask before returning to the title from a free map.
    ConfirmReturnToTitle,
    /// Forward a cancel input to the WOLF runtime (load grid or submenus).
    ForwardCancelToGame,
}

/// Determines whether the runtime is parked on the root title menu rather than a
/// cancellable submenu (such as the 12xxx load-game grid or settings/album).
///
/// Matches `GameView.gd:3324`: on the title screen `Game::in_submenu()` is always
/// `true` because the 3-row title menu is an opcode-102 choice, so callers must pass
/// only non-choice submenu state (`in_non_choice_submenu`) rather than `in_submenu()`.
#[must_use]
pub const fn is_root_title_menu(
    at_title: bool,
    save_ui_active: bool,
    in_non_choice_submenu: bool,
) -> bool {
    at_title && !save_ui_active && !in_non_choice_submenu
}

/// Routes an Android Back press with explicit root-title vs submenu distinction.
#[must_use]
pub const fn route_android_back_with_title(
    ctx: AndroidBackContext,
    on_root_title: bool,
) -> AndroidBackOutcome {
    match route_android_back(ctx) {
        AndroidBackAction::CloseModal => AndroidBackOutcome::CloseModal,
        AndroidBackAction::CloseQuickSettings => AndroidBackOutcome::CloseQuickSettings,
        AndroidBackAction::CloseBacklog => AndroidBackOutcome::CloseBacklog,
        AndroidBackAction::ExitCleanView => AndroidBackOutcome::ExitCleanView,
        AndroidBackAction::ForwardCancelOrConfirmExit => {
            if on_root_title {
                AndroidBackOutcome::ConfirmQuit
            } else {
                AndroidBackOutcome::ForwardCancelToGame
            }
        }
    }
}

/// Appends the mobile quick-dock SDF primitives and labels onto `frame`.
///
/// Emits nothing when `dock.visible` is `false`. When collapsed, renders a compact
/// `"工具"` pill (plus a corner status dot if any toggle is active). When expanded,
/// renders the 5-button floating action bar with active toggle highlights and a
/// trailing `"×"` collapse button.
pub fn append_quick_dock_sdf(
    frame: &mut UiOverlayFrame,
    dock: &QuickDockState,
    viewport: ViewportTransform,
) {
    if !dock.visible {
        return;
    }

    if !dock.expanded {
        let pill = dock.collapsed_rect();
        let any_active = dock.any_toggle_active();
        let (border_w, border_col) = if any_active {
            (stroke_px(viewport, 1.5), INK_BORDER_MAIN)
        } else {
            (stroke_px(viewport, 1.0), INK_BORDER_SUB)
        };

        let mut prims = Vec::with_capacity(if any_active { 2 } else { 1 });
        prims.push(SdfPrimitive::rounded_rect(
            viewport.map_rect(pill),
            viewport.map_len(8.0),
            INK_PANEL_BG,
            border_w,
            border_col,
        ));
        if any_active {
            let dot_center = viewport.map_pt(pill.x + pill.w - 8.0, pill.y + 8.0);
            prims.push(SdfPrimitive::circle(
                dot_center,
                viewport.map_len(3.0).max(1.5),
                INK_CTRL_ACTIVE_BG,
            ));
        }

        for prim in &mut prims {
            prim.fill_color[3] *= dock.alpha;
            prim.border_color[3] *= dock.alpha;
        }
        frame.sdf_batches.push(SdfBatch::new(prims));
        frame.text_items.push(centered_text(
            "工具",
            pill,
            15.0,
            TextAlign::Center,
            TEXT_PRIMARY,
            700,
            dock.alpha,
            viewport,
        ));
        return;
    }

    let panel = dock.expanded_panel_rect();
    let mut prims = Vec::with_capacity(QuickDockButton::COUNT + 2);
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(panel),
        viewport.map_len(10.0),
        INK_PANEL_BG,
        stroke_px(viewport, 1.5),
        INK_BORDER_MAIN,
    ));

    for button in QuickDockButton::ALL {
        let rect = dock.button_rect_shifted(button.index());
        let active = dock.is_button_active(button);
        let (fill, border_w, border_col, text_col) = if active {
            (
                INK_CTRL_ACTIVE_BG,
                stroke_px(viewport, 1.5),
                INK_BORDER_MAIN,
                TEXT_ACTIVE_DARK,
            )
        } else {
            (
                INK_SURFACE_ALT,
                stroke_px(viewport, 1.0),
                INK_BORDER_SUB,
                TEXT_PRIMARY,
            )
        };

        prims.push(SdfPrimitive::rounded_rect(
            viewport.map_rect(rect),
            viewport.map_len(6.0),
            fill,
            border_w,
            border_col,
        ));
        frame.text_items.push(centered_text(
            button.label(),
            rect,
            15.0,
            TextAlign::Center,
            text_col,
            700,
            1.0,
            viewport,
        ));
    }

    let collapse_rect = dock.collapse_button_rect_shifted();
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(collapse_rect),
        viewport.map_len(6.0),
        INK_SURFACE_ALT,
        stroke_px(viewport, 1.0),
        INK_BORDER_SUB,
    ));
    frame.text_items.push(centered_text(
        "×",
        collapse_rect,
        16.0,
        TextAlign::Center,
        TEXT_PRIMARY,
        700,
        1.0,
        viewport,
    ));

    frame.sdf_batches.push(SdfBatch::new(prims));
}

/// Builds a Pass 4 native-DPI loading/staging progress overlay from [`StagingProgress`].
///
/// Renders a full-surface dark backdrop, centered rounded card, title `"正在准备游戏数据..."`,
/// progress track with proportional fill bar, percentage and file label, and red error-state
/// styling when `progress.error.is_some()`.
#[must_use]
pub fn build_staging_overlay_sdf(
    progress: &StagingProgress,
    viewport: ViewportTransform,
) -> UiOverlayFrame {
    if progress.error.is_some() {
        return build_startup_error_sdf(MobileStartupError::Preparation, viewport);
    }
    let mut frame = staging_card(viewport, INK_BORDER_MAIN);
    let card = STAGING_CARD_RECT;
    let bar = STAGING_BAR_RECT;
    let frac = progress.fraction().clamp(0.0, 1.0);
    let prims = &mut frame.sdf_batches[0].primitives;
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(bar),
        viewport.map_len(bar.h * 0.5),
        INK_PROGRESS_TRACK,
        stroke_px(viewport, 1.0),
        INK_BORDER_SUB,
    ));
    if frac > 0.0 {
        let fill_w = bar.w * frac;
        let fill_rect = Rect::new(bar.x, bar.y, fill_w, bar.h);
        let fill_radius = (bar.h * 0.5).min(fill_w * 0.5);
        prims.push(SdfPrimitive::rounded_rect(
            viewport.map_rect(fill_rect),
            viewport.map_len(fill_radius),
            INK_PROGRESS_FILL,
            0.0,
            [0.0; 4],
        ));
    }

    frame.text_items.push(centered_text(
        "正在准备游戏数据...",
        Rect::new(card.x + 24.0, card.y + 16.0, card.w - 48.0, 38.0),
        21.0,
        TextAlign::Center,
        TEXT_PRIMARY,
        700,
        1.0,
        viewport,
    ));

    let pct = (frac * 100.0).round().clamp(0.0, 100.0) as u32;
    let file_label = if !progress.current_file.is_empty() {
        progress.current_file.clone()
    } else if progress.completed {
        "准备完成".to_owned()
    } else {
        "正在扫描游戏数据...".to_owned()
    };
    frame.text_items.push(centered_text(
        file_label,
        Rect::new(bar.x, card.y + 72.0, bar.w - 76.0, 24.0),
        14.0,
        TextAlign::Left,
        TEXT_MUTED,
        400,
        1.0,
        viewport,
    ));
    frame.text_items.push(centered_text(
        format!("{pct}%"),
        Rect::new(bar.x + bar.w - 72.0, card.y + 72.0, 72.0, 24.0),
        15.0,
        TextAlign::Right,
        TEXT_PRIMARY,
        700,
        1.0,
        viewport,
    ));

    let footer_text = if progress.total_files > 0 {
        format!(
            "已完成 {} / {} 个文件",
            progress.done_files, progress.total_files
        )
    } else {
        "首次启动需准备基础数据，请稍候".to_owned()
    };
    frame.text_items.push(centered_text(
        footer_text,
        Rect::new(bar.x, bar.y + bar.h + 22.0, bar.w, 32.0),
        14.0,
        TextAlign::Center,
        TEXT_MUTED,
        400,
        1.0,
        viewport,
    ));
    frame
}

fn staging_card(viewport: ViewportTransform, card_border: [f32; 4]) -> UiOverlayFrame {
    let mut frame = UiOverlayFrame::default();
    let card = STAGING_CARD_RECT;

    let mut prims = Vec::with_capacity(5);
    // Full-surface dark backdrop.
    prims.push(SdfPrimitive::rounded_rect(
        viewport.surface_rect(),
        0.0,
        INK_STAGING_BACKDROP,
        0.0,
        [0.0; 4],
    ));
    // Centered rounded card.
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(card),
        viewport.map_len(12.0),
        INK_PANEL_BG,
        stroke_px(viewport, 1.5),
        card_border,
    ));
    // Divider beneath card title.
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(Rect::new(card.x + 24.0, card.y + 62.0, card.w - 48.0, 1.0)),
        0.0,
        INK_DIVIDER,
        0.0,
        [0.0; 4],
    ));
    frame.sdf_batches.push(SdfBatch::new(prims));
    frame
}

pub(crate) fn build_startup_error_sdf(
    error: MobileStartupError,
    viewport: ViewportTransform,
) -> UiOverlayFrame {
    let mut frame = staging_card(viewport, INK_ERROR_BORDER);
    let card = STAGING_CARD_RECT;
    frame.sdf_batches[0]
        .primitives
        .push(SdfPrimitive::rounded_rect(
            viewport.map_rect(STARTUP_EXIT_RECT),
            viewport.map_len(10.0),
            INK_CTRL_ACTIVE_BG,
            stroke_px(viewport, 1.5),
            INK_BORDER_MAIN,
        ));
    frame.text_items.push(centered_text(
        "启动失败",
        Rect::new(card.x + 24.0, card.y + 16.0, card.w - 48.0, 38.0),
        21.0,
        TextAlign::Center,
        TEXT_ERROR,
        700,
        1.0,
        viewport,
    ));

    frame.text_items.push(centered_text(
        error.message(),
        Rect::new(card.x + 16.0, card.y + 74.0, card.w - 32.0, 48.0),
        18.0,
        TextAlign::Center,
        TEXT_PRIMARY,
        400,
        1.0,
        viewport,
    ));
    frame.text_items.push(centered_text(
        "退出",
        STARTUP_EXIT_RECT,
        21.0,
        TextAlign::Center,
        TEXT_ACTIVE_DARK,
        700,
        1.0,
        viewport,
    ));

    frame
}

fn sanitize_inset_x(inset: f32) -> f32 {
    if inset.is_finite() {
        inset.clamp(0.0, MAX_SAFE_INSET_X_LOGICAL)
    } else {
        0.0
    }
}

fn sanitize_inset_y(inset: f32) -> f32 {
    if inset.is_finite() {
        inset.clamp(0.0, MAX_SAFE_INSET_Y_LOGICAL)
    } else {
        0.0
    }
}

fn stroke_px(viewport: ViewportTransform, logical_px: f32) -> f32 {
    viewport.map_len(logical_px).max(1.0)
}

fn font_px(viewport: ViewportTransform, logical_px: f32) -> f32 {
    viewport.map_len(logical_px).clamp(MIN_SIZE_PX, MAX_SIZE_PX)
}

#[allow(clippy::too_many_arguments)]
fn centered_text(
    text: impl Into<String>,
    logical_rect: Rect,
    logical_font_px: f32,
    align: TextAlign,
    colour: [u8; 3],
    weight: u16,
    alpha: f32,
    viewport: ViewportTransform,
) -> TextItem {
    let line_h = logical_font_px * LINE_HEIGHT_FACTOR;
    let y_pad = ((logical_rect.h - line_h) * 0.5).max(0.0);
    let placed = Rect::new(
        logical_rect.x,
        logical_rect.y + y_pad,
        logical_rect.w,
        (logical_rect.h - y_pad).max(1.0),
    );
    TextItem::new(
        text,
        viewport.map_rect(placed),
        font_px(viewport, logical_font_px),
    )
    .with_align(align)
    .with_colour(colour)
    .with_weight(weight)
    .with_alpha(alpha)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_center(r: Rect) -> (f32, f32) {
        (r.x + r.w * 0.5, r.y + r.h * 0.5)
    }

    fn approx_rect(actual: [f32; 4], expected: [f32; 4]) {
        for i in 0..4 {
            assert!(
                (actual[i] - expected[i]).abs() < 1e-3,
                "rect[{i}] mismatch: actual={actual:?} expected={expected:?}"
            );
        }
    }

    #[test]
    fn quick_dock_all_five_buttons_labels_and_geometry() {
        let expected = [
            (QuickDockButton::History, "历史"),
            (QuickDockButton::Auto, "自动"),
            (QuickDockButton::Skip, "快进"),
            (QuickDockButton::HideUi, "隐藏"),
            (QuickDockButton::Settings, "显示"),
        ];
        let panel = QuickDockState::EXPANDED_PANEL_RECT;
        let mut prev_right = panel.x;

        for (idx, (button, label)) in expected.into_iter().enumerate() {
            assert_eq!(button.index(), idx);
            assert_eq!(QuickDockButton::from_index(idx), Some(button));
            assert_eq!(button.label(), label);

            let r = QuickDockState::button_rect(idx);
            assert!(r.x >= prev_right, "button {idx} overlapped previous rect");
            assert!(r.x + r.w <= panel.x + panel.w);
            assert!(r.y >= panel.y && r.y + r.h <= panel.y + panel.h);
            prev_right = r.x + r.w;

            let (cx, cy) = rect_center(r);
            assert_eq!(QuickDockState::button_at(cx, cy), Some(button));
        }

        assert_eq!(QuickDockButton::from_index(5), None);
        assert_eq!(QuickDockState::button_rect(5), Rect::default());
        assert_eq!(QuickDockState::button_at(0.0, 0.0), None);

        let collapse = QuickDockState::collapse_button_rect();
        assert!(collapse.x >= prev_right);
        assert!(collapse.x + collapse.w <= panel.x + panel.w);
    }

    #[test]
    fn quick_dock_collapsed_tap_expands_and_swallows_lift() {
        let mut dock = QuickDockState::new();
        let t0 = Instant::now();

        // Tapping outside the collapsed pill passes through to the game.
        assert_eq!(
            dock.on_touch_down(1, 100.0, 200.0, t0),
            DockTouchOutcome::Ignored
        );
        assert!(!dock.expanded);
        assert_eq!(
            dock.on_touch_up(1, 100.0, 200.0, t0 + Duration::from_millis(40)),
            DockTouchOutcome::Ignored
        );

        // Tapping the collapsed pill expands the bar and swallows the matching lift.
        let (cx, cy) = rect_center(QuickDockState::COLLAPSED_RECT);
        assert_eq!(
            dock.on_touch_down(2, cx, cy, t0 + Duration::from_millis(80)),
            DockTouchOutcome::SwallowedToggleExpand
        );
        assert!(dock.expanded);
        assert!(dock.owns_touch(2));
        assert_eq!(
            dock.on_touch_up(2, cx, cy, t0 + Duration::from_millis(120)),
            DockTouchOutcome::SwallowedPendingLift
        );
        assert!(!dock.owns_touch(2));
    }

    #[test]
    fn quick_dock_expanded_triggers_all_five_buttons_and_swallows_lifts() {
        let mut dock = QuickDockState::new();
        dock.expanded = true;
        let t0 = Instant::now();

        for (idx, button) in QuickDockButton::ALL.into_iter().enumerate() {
            let touch_id = 10 + idx as u64;
            let (cx, cy) = rect_center(QuickDockState::button_rect(idx));
            let down_t = t0 + Duration::from_millis(idx as u64 * 100);
            let up_t = down_t + Duration::from_millis(30);

            assert_eq!(
                dock.on_touch_down(touch_id, cx, cy, down_t),
                DockTouchOutcome::Triggered(button)
            );
            assert!(dock.expanded);
            assert_eq!(
                dock.on_touch_up(touch_id, cx, cy, up_t),
                DockTouchOutcome::SwallowedPendingLift
            );
        }
    }

    #[test]
    fn quick_dock_outside_tap_collapses_and_swallows_lift() {
        let mut dock = QuickDockState::new();
        dock.expanded = true;
        let t0 = Instant::now();

        // Tap outside the expanded panel: must collapse AND claim touch id 7.
        assert_eq!(
            dock.on_touch_down(7, 120.0, 320.0, t0),
            DockTouchOutcome::SwallowedCollapse
        );
        assert!(!dock.expanded);
        assert!(dock.owns_touch(7));

        // Lifting touch id 7 must still be swallowed so no click leaks into the game.
        assert_eq!(
            dock.on_touch_up(7, 120.0, 320.0, t0 + Duration::from_millis(50)),
            DockTouchOutcome::SwallowedPendingLift
        );
        assert!(!dock.owns_touch(7));

        // Subsequent tap outside while collapsed is ignored normally.
        assert_eq!(
            dock.on_touch_down(8, 120.0, 320.0, t0 + Duration::from_millis(100)),
            DockTouchOutcome::Ignored
        );
    }

    #[test]
    fn quick_dock_collapse_button_gap_tap_and_secondary_finger() {
        let mut dock = QuickDockState::new();
        dock.expanded = true;
        let t0 = Instant::now();

        // Tap inside panel padding/gap stays expanded and swallows pending lift.
        let panel = QuickDockState::EXPANDED_PANEL_RECT;
        assert_eq!(
            dock.on_touch_down(1, panel.x + 2.0, panel.y + 2.0, t0),
            DockTouchOutcome::SwallowedPendingLift
        );
        assert!(dock.expanded);

        // Secondary finger while primary touch is held is swallowed.
        assert_eq!(
            dock.on_touch_down(2, 50.0, 50.0, t0 + Duration::from_millis(10)),
            DockTouchOutcome::SwallowedPendingLift
        );
        assert_eq!(
            dock.on_touch_up(
                1,
                panel.x + 2.0,
                panel.y + 2.0,
                t0 + Duration::from_millis(20)
            ),
            DockTouchOutcome::SwallowedPendingLift
        );

        // Tapping the trailing collapse button collapses and swallows lift.
        let (cx, cy) = rect_center(QuickDockState::collapse_button_rect());
        assert_eq!(
            dock.on_touch_down(3, cx, cy, t0 + Duration::from_millis(40)),
            DockTouchOutcome::SwallowedCollapse
        );
        assert!(!dock.expanded);
        assert_eq!(
            dock.on_touch_up(3, cx, cy, t0 + Duration::from_millis(70)),
            DockTouchOutcome::SwallowedPendingLift
        );
    }

    #[test]
    fn quick_dock_idle_fold_restarts_after_action_and_precedes_hit_testing() {
        let mut dock = QuickDockState::new();
        let start = Instant::now();
        let (x, y) = rect_center(dock.collapsed_rect());
        dock.on_touch_down(1, x, y, start);
        dock.on_touch_up(1, x, y, start);
        let action = start + Duration::from_secs(5);
        let (bx, by) = rect_center(dock.button_rect_shifted(QuickDockButton::Auto.index()));
        assert_eq!(
            dock.on_touch_down(2, bx, by, action),
            DockTouchOutcome::Triggered(QuickDockButton::Auto)
        );
        dock.on_touch_up(2, bx, by, action);
        let fold = action + Duration::from_secs(6);
        assert!(!dock.tick(fold - Duration::from_millis(1)));
        assert!(dock.expanded);
        assert!(dock.tick(fold));
        assert!(!dock.expanded);
        assert!(!dock.tick(fold + Duration::from_millis(2999)));
        assert_eq!(dock.alpha, 1.0);
        assert!(dock.tick(fold + Duration::from_secs(3)));
        assert!((0.28..1.0).contains(&dock.alpha));

        dock.on_touch_down(3, x, y, fold + Duration::from_secs(4));
        dock.on_touch_up(3, x, y, fold + Duration::from_secs(4));
        assert!(dock.expanded);
        assert_eq!(
            dock.on_touch_down(4, 512.0, 288.0, fold + Duration::from_secs(11)),
            DockTouchOutcome::Ignored
        );
        assert!(!dock.expanded);
    }

    #[test]
    fn quick_dock_idle_alpha_applies_to_pill_border_dot_and_text_without_losing_hits() {
        let mut dock = QuickDockState::new();
        let start = Instant::now();
        dock.tick(start);
        let faded = start + Duration::from_secs(4);
        assert!(dock.tick(faded));
        assert_eq!(dock.alpha, 0.28);
        assert!(!dock.tick(faded));
        let viewport = ViewportTransform::identity();
        let mut frame = UiOverlayFrame::default();
        append_quick_dock_sdf(&mut frame, &dock, viewport);
        let pill = &frame.sdf_batches[0].primitives[0];
        assert_eq!(pill.fill_color[3], INK_PANEL_BG[3] * 0.28);
        assert_eq!(pill.border_color[3], INK_BORDER_SUB[3] * 0.28);
        assert_eq!(frame.text_items[0].alpha, 0.28);
        assert_eq!(
            dock.on_touch_down(1, 512.0, 288.0, faded),
            DockTouchOutcome::Ignored
        );
        assert_eq!(dock.alpha, 1.0);
        dock.auto_active = true;
        dock.tick(faded + Duration::from_secs(1));
        let mut active = UiOverlayFrame::default();
        append_quick_dock_sdf(&mut active, &dock, viewport);
        assert_eq!(active.text_items[0].alpha, 0.65);
        assert_eq!(
            active.sdf_batches[0].primitives[1].fill_color[3],
            INK_CTRL_ACTIVE_BG[3] * 0.65
        );
        dock.auto_active = false;
        dock.skip_active = true;
        dock.tick(faded + Duration::from_secs(5));
        assert_eq!(dock.alpha, 0.65);
        dock.skip_active = false;
        let later = faded + Duration::from_secs(6);
        dock.tick(later);
        assert_eq!(dock.alpha, 0.28);
        let (x, y) = rect_center(dock.collapsed_rect());
        assert_eq!(
            dock.on_touch_down(2, x, y, later),
            DockTouchOutcome::SwallowedToggleExpand
        );
        assert_eq!(dock.alpha, 1.0);
        dock.reset_input();
        dock.tick(later + Duration::from_secs(20));
        assert!(!dock.expanded && !dock.owns_touch(2));
        assert_eq!(dock.alpha, 1.0);
    }

    #[test]
    fn quick_dock_orphan_touch_prune_and_move_refresh() {
        let mut dock = QuickDockState::new();
        let t0 = Instant::now();
        let (cx, cy) = rect_center(QuickDockState::COLLAPSED_RECT);

        assert_eq!(
            dock.on_touch_down(42, cx, cy, t0),
            DockTouchOutcome::SwallowedToggleExpand
        );

        // Move at +10s refreshes the orphan clock.
        dock.on_touch_move(42, t0 + Duration::from_secs(10));
        assert!(!dock.prune_orphan_touch(t0 + Duration::from_secs(20)));
        assert!(dock.owns_touch(42));

        // Exactly at 15s since last move is not yet expired.
        assert!(!dock.prune_orphan_touch(t0 + Duration::from_secs(25)));
        assert!(dock.owns_touch(42));

        // Past 15s since last move self-heals and releases the tracked touch.
        assert!(dock.prune_orphan_touch(t0 + Duration::from_secs(25) + Duration::from_millis(1)));
        assert!(!dock.owns_touch(42));
        assert_eq!(
            dock.on_touch_up(42, cx, cy, t0 + Duration::from_secs(26)),
            DockTouchOutcome::Ignored
        );
    }

    #[test]
    fn quick_dock_reset_input_clears_owned_touch() {
        let mut dock = QuickDockState::new();
        let t0 = Instant::now();
        let (cx, cy) = rect_center(QuickDockState::COLLAPSED_RECT);

        assert_eq!(
            dock.on_touch_down(9, cx, cy, t0),
            DockTouchOutcome::SwallowedToggleExpand
        );
        assert!(dock.owns_touch(9));

        dock.reset_input();
        assert!(!dock.owns_touch(9));
        assert_eq!(
            dock.on_touch_up(9, cx, cy, t0 + Duration::from_millis(20)),
            DockTouchOutcome::Ignored
        );
    }

    #[test]
    fn edge_swipe_left_edge_upper_and_lower_split_at_y_210() {
        let mut tracker = EdgeSwipeTracker::new();
        let t0 = Instant::now();

        // Upper region (start_y < 210.0) opens status sidebar.
        tracker.on_touch_down(1, 16.0, 209.5, false, t0);
        assert_eq!(
            tracker.on_touch_move(1, 64.0, 212.0, false, t0 + Duration::from_millis(30)),
            EdgeSwipeAction::OpenStatusSidebar
        );
        assert_eq!(
            tracker.on_touch_up(1, 90.0, 212.0, false, t0 + Duration::from_millis(50)),
            EdgeSwipeAction::None
        );

        // Exact boundary start_y == 210.0 opens item sidebar.
        tracker.on_touch_down(2, 32.0, 210.0, false, t0 + Duration::from_millis(100));
        assert_eq!(
            tracker.on_touch_move(2, 80.0, 210.0, false, t0 + Duration::from_millis(130)),
            EdgeSwipeAction::OpenItemSidebar
        );
        assert_eq!(
            tracker.on_touch_up(2, 80.0, 210.0, false, t0 + Duration::from_millis(150)),
            EdgeSwipeAction::None
        );

        // Starting outside the 32px left edge zone never opens a sidebar.
        tracker.on_touch_down(3, 33.0, 120.0, false, t0 + Duration::from_millis(200));
        assert!(!tracker.is_tracking());
        assert_eq!(
            tracker.on_touch_move(3, 120.0, 120.0, false, t0 + Duration::from_millis(230)),
            EdgeSwipeAction::None
        );
    }

    #[test]
    fn edge_swipe_second_contact_disarms_move_and_release() {
        let mut tracker = EdgeSwipeTracker::new();
        let now = Instant::now();
        tracker.on_touch_down(1, 12.0, 100.0, false, now);
        tracker.on_touch_down(2, 500.0, 200.0, false, now);
        assert!(!tracker.is_tracking());
        assert_eq!(
            tracker.on_touch_move(1, 100.0, 100.0, false, now),
            EdgeSwipeAction::None
        );
        assert_eq!(
            tracker.on_touch_up(1, 120.0, 100.0, false, now),
            EdgeSwipeAction::None
        );
    }

    #[test]
    fn edge_swipe_requires_horizontal_dominance_and_fires_once() {
        let mut tracker = EdgeSwipeTracker::new();
        let t0 = Instant::now();

        // Vertical-dominant drag with dx >= 48 must NOT trigger.
        tracker.on_touch_down(1, 10.0, 100.0, false, t0);
        assert_eq!(
            tracker.on_touch_move(1, 65.0, 160.0, false, t0 + Duration::from_millis(20)),
            EdgeSwipeAction::None
        );
        assert_eq!(
            tracker.on_touch_up(1, 65.0, 160.0, false, t0 + Duration::from_millis(40)),
            EdgeSwipeAction::None
        );

        // Once triggered, continued drag in the same gesture fires only once.
        tracker.on_touch_down(2, 10.0, 300.0, false, t0 + Duration::from_millis(100));
        assert_eq!(
            tracker.on_touch_move(2, 60.0, 304.0, false, t0 + Duration::from_millis(120)),
            EdgeSwipeAction::OpenItemSidebar
        );
        assert_eq!(
            tracker.on_touch_move(2, 140.0, 304.0, false, t0 + Duration::from_millis(140)),
            EdgeSwipeAction::None
        );
        assert_eq!(
            tracker.on_touch_up(2, 160.0, 304.0, false, t0 + Duration::from_millis(160)),
            EdgeSwipeAction::None
        );
    }

    #[test]
    fn edge_swipe_left_drag_closes_open_sidebar() {
        let mut tracker = EdgeSwipeTracker::new();
        let t0 = Instant::now();

        // Dragging left while sidebar is open closes it (even starting at x = 220).
        tracker.on_touch_down(1, 220.0, 260.0, true, t0);
        assert_eq!(
            tracker.on_touch_move(1, 172.0, 264.0, true, t0 + Duration::from_millis(30)),
            EdgeSwipeAction::CloseSidebar
        );
        assert_eq!(
            tracker.on_touch_up(1, 140.0, 264.0, true, t0 + Duration::from_millis(50)),
            EdgeSwipeAction::None
        );

        // Dragging left when sidebar is closed does nothing.
        tracker.on_touch_down(2, 20.0, 120.0, false, t0 + Duration::from_millis(100));
        assert_eq!(
            tracker.on_touch_move(2, -30.0, 120.0, false, t0 + Duration::from_millis(130)),
            EdgeSwipeAction::None
        );
    }

    #[test]
    fn edge_swipe_orphan_timeout_and_reset() {
        let mut tracker = EdgeSwipeTracker::new();
        let t0 = Instant::now();

        tracker.on_touch_down(5, 12.0, 150.0, false, t0);
        assert!(tracker.is_tracking());
        assert!(!tracker.prune_orphan(t0 + Duration::from_secs(15)));
        assert!(tracker.prune_orphan(t0 + Duration::from_secs(15) + Duration::from_millis(1)));
        assert!(!tracker.is_tracking());

        tracker.on_touch_down(6, 12.0, 150.0, false, t0 + Duration::from_secs(20));
        assert!(tracker.is_tracking());
        tracker.reset();
        assert!(!tracker.is_tracking());
    }

    #[test]
    fn android_back_routes_all_five_branches_with_precedence() {
        // Branch 1: modal highest priority.
        assert_eq!(
            route_android_back(AndroidBackContext {
                modal_open: true,
                quick_settings_open: true,
                backlog_open: true,
                clean_view: true,
            }),
            AndroidBackAction::CloseModal
        );
        // Branch 2: quick settings next.
        assert_eq!(
            route_android_back(AndroidBackContext {
                modal_open: false,
                quick_settings_open: true,
                backlog_open: true,
                clean_view: true,
            }),
            AndroidBackAction::CloseQuickSettings
        );
        // Branch 3: backlog next.
        assert_eq!(
            route_android_back(AndroidBackContext {
                modal_open: false,
                quick_settings_open: false,
                backlog_open: true,
                clean_view: true,
            }),
            AndroidBackAction::CloseBacklog
        );
        // Branch 4: clean-view next.
        assert_eq!(
            route_android_back(AndroidBackContext {
                modal_open: false,
                quick_settings_open: false,
                backlog_open: false,
                clean_view: true,
            }),
            AndroidBackAction::ExitCleanView
        );
        // Branch 5: fallback to cancel/confirm-exit.
        assert_eq!(
            route_android_back(AndroidBackContext::default()),
            AndroidBackAction::ForwardCancelOrConfirmExit
        );
    }

    #[test]
    fn android_back_with_title_distinguishes_root_title_from_submenus() {
        // Root title menu (at_title=true, no load grid, no non-choice submenu) -> ConfirmQuit.
        assert!(is_root_title_menu(true, false, false));
        assert_eq!(
            route_android_back_with_title(
                AndroidBackContext::default(),
                is_root_title_menu(true, false, false),
            ),
            AndroidBackOutcome::ConfirmQuit
        );

        // Title load-game grid (CE131) -> ForwardCancelToGame.
        assert!(!is_root_title_menu(true, true, false));
        assert_eq!(
            route_android_back_with_title(
                AndroidBackContext::default(),
                is_root_title_menu(true, true, false),
            ),
            AndroidBackOutcome::ForwardCancelToGame
        );

        // Title non-choice submenu (e.g. settings/album) -> ForwardCancelToGame.
        assert!(!is_root_title_menu(true, false, true));
        assert_eq!(
            route_android_back_with_title(
                AndroidBackContext::default(),
                is_root_title_menu(true, false, true),
            ),
            AndroidBackOutcome::ForwardCancelToGame
        );

        // In-game -> ForwardCancelToGame.
        assert!(!is_root_title_menu(false, false, false));
        assert_eq!(
            route_android_back_with_title(
                AndroidBackContext::default(),
                is_root_title_menu(false, false, false),
            ),
            AndroidBackOutcome::ForwardCancelToGame
        );

        // Blocking overlays still take priority even on the root title menu.
        assert_eq!(
            route_android_back_with_title(
                AndroidBackContext {
                    quick_settings_open: true,
                    ..AndroidBackContext::default()
                },
                true,
            ),
            AndroidBackOutcome::CloseQuickSettings
        );
    }

    #[test]
    fn edge_swipe_respects_left_safe_area_inset_and_preserves_it_on_reset() {
        let mut tracker = EdgeSwipeTracker::new();
        let t0 = Instant::now();
        assert_eq!(tracker.left_inset_logical(), 0.0);
        assert_eq!(tracker.edge_zone_end_x(), EDGE_ZONE_WIDTH);

        // Shift left trigger zone past a 48 px landscape notch cutout (`x <= 80.0`).
        tracker.set_left_inset(48.0);
        assert_eq!(tracker.left_inset_logical(), 48.0);
        assert_eq!(tracker.edge_zone_end_x(), 48.0 + EDGE_ZONE_WIDTH);

        // Touch starting just right of the notch (x = 76.0 <= 80.0) opens status sidebar.
        tracker.on_touch_down(1, 76.0, 150.0, false, t0);
        assert!(tracker.is_tracking());
        assert_eq!(
            tracker.on_touch_move(1, 130.0, 152.0, false, t0 + Duration::from_millis(25)),
            EdgeSwipeAction::OpenStatusSidebar
        );
        assert_eq!(
            tracker.on_touch_up(1, 140.0, 152.0, false, t0 + Duration::from_millis(45)),
            EdgeSwipeAction::None
        );

        // Touch outside `left_inset + EDGE_ZONE_WIDTH` (x = 81.0) is ignored.
        tracker.on_touch_down(2, 81.0, 150.0, false, t0 + Duration::from_millis(80));
        assert!(!tracker.is_tracking());

        // Reset clears in-flight gesture without forgetting display cutout inset.
        tracker.on_touch_down(3, 60.0, 300.0, false, t0 + Duration::from_millis(120));
        assert!(tracker.is_tracking());
        tracker.reset();
        assert!(!tracker.is_tracking());
        assert_eq!(tracker.left_inset_logical(), 48.0);

        // Invalid/oversized insets clamp safely to [0.0, MAX_SAFE_INSET_X_LOGICAL].
        tracker.set_left_inset_logical(-12.0);
        assert_eq!(tracker.left_inset_logical(), 0.0);
        tracker.set_left_inset_logical(f32::NAN);
        assert_eq!(tracker.left_inset_logical(), 0.0);
        tracker.set_left_inset_logical(999.0);
        assert_eq!(tracker.left_inset_logical(), MAX_SAFE_INSET_X_LOGICAL);
    }

    #[test]
    fn quick_dock_skip_request_and_suppress_api() {
        let mut dock = QuickDockState::new();
        assert!(!dock.is_skip_requested());
        dock.set_skip_active(true);
        assert!(dock.is_skip_requested());
        assert!(dock.is_button_active(QuickDockButton::Skip));
        dock.suppress_skip();
        assert!(!dock.is_skip_requested());
        assert!(!dock.is_button_active(QuickDockButton::Skip));
    }

    #[test]
    fn quick_dock_sdf_collapsed_renders_pill_and_active_dot() {
        let viewport = ViewportTransform::new([2048, 1152], [0.0, 0.0], 2.0);
        let mut dock = QuickDockState::new();
        let mut frame = UiOverlayFrame::default();

        append_quick_dock_sdf(&mut frame, &dock, viewport);
        assert_eq!(frame.sdf_batches.len(), 1);
        assert_eq!(frame.sdf_batches[0].primitives.len(), 1);
        approx_rect(
            frame.sdf_batches[0].primitives[0].rect,
            viewport.map_rect(QuickDockState::COLLAPSED_RECT),
        );
        assert_eq!(frame.text_items.len(), 1);
        assert_eq!(frame.text_items[0].text, "工具");

        // Enabling any active toggle adds the status indicator circle.
        dock.auto_active = true;
        let mut active_frame = UiOverlayFrame::default();
        append_quick_dock_sdf(&mut active_frame, &dock, viewport);
        assert_eq!(active_frame.sdf_batches[0].primitives.len(), 2);
        assert_eq!(
            active_frame.sdf_batches[0].primitives[1].params[3],
            SdfPrimitive::SHAPE_CIRCLE
        );

        // Invisible dock emits nothing.
        dock.visible = false;
        let mut hidden_frame = UiOverlayFrame::default();
        append_quick_dock_sdf(&mut hidden_frame, &dock, viewport);
        assert!(hidden_frame.is_empty());
    }

    #[test]
    fn quick_dock_sdf_expanded_renders_five_buttons_and_active_highlights() {
        let viewport = ViewportTransform::identity();
        let mut dock = QuickDockState::new();
        dock.expanded = true;
        dock.auto_active = true;
        dock.skip_active = false;
        dock.clean_view_active = true;

        let mut frame = UiOverlayFrame::default();
        append_quick_dock_sdf(&mut frame, &dock, viewport);

        assert_eq!(frame.sdf_batches.len(), 1);
        let prims = &frame.sdf_batches[0].primitives;
        // 1 panel + 5 action buttons + 1 collapse button = 7 primitives.
        assert_eq!(prims.len(), 7);
        approx_rect(
            prims[0].rect,
            viewport.map_rect(QuickDockState::EXPANDED_PANEL_RECT),
        );

        // Active buttons (Auto = index 1 -> prim 2, HideUi = index 3 -> prim 4) use active fill.
        assert_eq!(prims[1].fill_color, INK_SURFACE_ALT);
        assert_eq!(prims[2].fill_color, INK_CTRL_ACTIVE_BG);
        assert_eq!(prims[3].fill_color, INK_SURFACE_ALT);
        assert_eq!(prims[4].fill_color, INK_CTRL_ACTIVE_BG);
        assert_eq!(prims[5].fill_color, INK_SURFACE_ALT);

        let labels: Vec<&str> = frame.text_items.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(labels, vec!["历史", "自动", "快进", "隐藏", "显示", "×"]);
        assert_eq!(frame.text_items[1].colour, TEXT_ACTIVE_DARK);
        assert_eq!(frame.text_items[3].colour, TEXT_ACTIVE_DARK);
        assert_eq!(frame.text_items[0].colour, TEXT_PRIMARY);
    }

    #[test]
    fn staging_overlay_sdf_renders_card_progress_bar_percentage_and_file() {
        let viewport = ViewportTransform::new([2560, 1440], [256.0, 144.0], 2.0);
        let progress = StagingProgress {
            done_files: 3,
            total_files: 6,
            done_bytes: 500,
            total_bytes: 1000,
            current_file: "BasicData/Game.dat".to_owned(),
            completed: false,
            skipped_up_to_date: false,
            error: None,
        };

        let frame = build_staging_overlay_sdf(&progress, viewport);
        assert_eq!(frame.sdf_batches.len(), 1);
        let prims = &frame.sdf_batches[0].primitives;
        // backdrop + card + divider + track + fill
        assert_eq!(prims.len(), 5);
        approx_rect(prims[0].rect, [0.0, 0.0, 2560.0, 1440.0]);
        approx_rect(prims[1].rect, viewport.map_rect(STAGING_CARD_RECT));
        approx_rect(prims[3].rect, viewport.map_rect(STAGING_BAR_RECT));

        let expected_fill = Rect::new(
            STAGING_BAR_RECT.x,
            STAGING_BAR_RECT.y,
            STAGING_BAR_RECT.w * 0.5,
            STAGING_BAR_RECT.h,
        );
        approx_rect(prims[4].rect, viewport.map_rect(expected_fill));
        assert_eq!(prims[4].fill_color, INK_PROGRESS_FILL);

        let texts: Vec<&str> = frame.text_items.iter().map(|t| t.text.as_str()).collect();
        assert!(texts.contains(&"正在准备游戏数据..."));
        assert!(texts.contains(&"BasicData/Game.dat"));
        assert!(texts.contains(&"50%"));
        assert!(texts.contains(&"已完成 3 / 6 个文件"));

        // Zero progress omits the fill bar primitive cleanly.
        let empty = StagingProgress::default();
        let zero_frame = build_staging_overlay_sdf(&empty, viewport);
        assert_eq!(zero_frame.sdf_batches[0].primitives.len(), 4);
    }

    #[test]
    fn startup_staging_error_replaces_progress_and_hides_private_paths() {
        let viewport = ViewportTransform::identity();
        let progress = StagingProgress {
            done_files: 1,
            total_files: 4,
            done_bytes: 250,
            total_bytes: 1000,
            current_file: "private/file".to_owned(),
            completed: true,
            skipped_up_to_date: false,
            error: Some("disk full: /data/user/0/private/file".to_owned()),
        };

        let frame = build_staging_overlay_sdf(&progress, viewport);
        let prims = &frame.sdf_batches[0].primitives;
        assert_eq!(prims[1].border_color, INK_ERROR_BORDER);
        approx_rect(prims[3].rect, viewport.map_rect(STARTUP_EXIT_RECT));
        assert_eq!(frame.text_items[0].text, "启动失败");
        assert_eq!(frame.text_items[0].colour, TEXT_ERROR);
        assert!(frame.text_items[1].text.contains("准备失败"));
        assert_eq!(frame.text_items[2].text, "退出");
        assert!(frame
            .text_items
            .iter()
            .all(|t| !t.text.contains('/') && !t.text.contains('%')));
    }

    #[test]
    fn safe_area_insets_logical_subtracts_letterbox_and_clamps() {
        // 2400x1080 ultrawide phone: 16:9 game fits height at scale 1.875 (width 1920),
        // leaving 240 px horizontal letterbox on each side that absorbs a 96 px notch.
        let letterboxed = ViewportTransform::new([2400, 1080], [240.0, 0.0], 1.875);
        let absorbed = safe_area_insets_logical(
            SafeAreaInsets {
                left: 96,
                top: 0,
                right: 120,
                bottom: 0,
            },
            letterboxed,
        );
        assert_eq!(absorbed, [0.0, 0.0, 0.0, 0.0]);

        // Full-bleed 2048x1152 (scale 2.0, no letterbox): physical cutout shifts logical insets.
        let full_bleed = ViewportTransform::new([2048, 1152], [0.0, 0.0], 2.0);
        let shifted = safe_area_insets_logical(
            SafeAreaInsets {
                left: 60,
                top: 40,
                right: 88,
                bottom: 24,
            },
            full_bleed,
        );
        assert_eq!(shifted, [30.0, 20.0, 44.0, 12.0]);

        // Negative values clamp to 0 and huge values clamp to 160 / 96 logical px.
        let clamped = safe_area_insets_logical(
            SafeAreaInsets {
                left: -20,
                top: 900,
                right: 1200,
                bottom: -5,
            },
            ViewportTransform::identity(),
        );
        assert_eq!(clamped, [0.0, 96.0, 160.0, 0.0]);
    }

    #[test]
    fn canvas_crop_is_independent_of_device_inset_limits() {
        let viewport =
            ViewportTransform::from_surface_and_mode([512, 288], wolf_render::ScaleMode::Integer);
        let crop = safe_area_insets_logical(SafeAreaInsets::default(), viewport);
        assert_eq!(crop, [256.0, 144.0, 256.0, 144.0]);
        let margins = safe_area_insets_logical(
            SafeAreaInsets {
                left: 999,
                top: -1,
                right: 12,
                bottom: 999,
            },
            viewport,
        );
        assert_eq!(margins, [416.0, 144.0, 268.0, 240.0]);
        let mut dock = QuickDockState::new();
        dock.set_safe_area_insets_logical(margins);
        assert_eq!(dock.safe_area_insets_logical(), margins);

        let tiny =
            ViewportTransform::from_surface_and_mode([128, 72], wolf_render::ScaleMode::Integer);
        let excessive = SafeAreaInsets {
            left: 999,
            top: 999,
            right: 999,
            bottom: 999,
        };
        assert_eq!(
            safe_area_insets_logical(excessive, tiny),
            [448.0, 252.0, 448.0, 252.0]
        );
    }

    #[test]
    fn quick_dock_right_inset_shifts_hit_testing_and_sdf_geometry_in_lockstep() {
        let mut dock = QuickDockState::new();
        dock.set_right_inset_logical(40.0);
        assert_eq!(dock.right_inset_logical(), 40.0);

        let t0 = Instant::now();
        // Original unshifted collapsed pill right half now lies inside the cutout and is ignored.
        assert_eq!(
            dock.on_touch_down(
                1,
                QuickDockState::COLLAPSED_RECT.x + QuickDockState::COLLAPSED_RECT.w - 4.0,
                QuickDockState::COLLAPSED_RECT.y + 18.0,
                t0,
            ),
            DockTouchOutcome::Ignored
        );

        // Shifted collapsed SDF rect matches shifted hit-test rect exactly.
        let viewport = ViewportTransform::identity();
        let mut collapsed_frame = UiOverlayFrame::default();
        append_quick_dock_sdf(&mut collapsed_frame, &dock, viewport);
        approx_rect(
            collapsed_frame.sdf_batches[0].primitives[0].rect,
            viewport.map_rect(dock.collapsed_rect()),
        );
        assert_eq!(
            dock.collapsed_rect().x,
            QuickDockState::COLLAPSED_RECT.x - 40.0
        );

        let (cx, cy) = rect_center(dock.collapsed_rect());
        assert_eq!(
            dock.on_touch_down(2, cx, cy, t0 + Duration::from_millis(20)),
            DockTouchOutcome::SwallowedToggleExpand
        );
        assert_eq!(
            dock.on_touch_up(2, cx, cy, t0 + Duration::from_millis(40)),
            DockTouchOutcome::SwallowedPendingLift
        );

        // Expanded SDF panel and button rects align with shifted hit-testing.
        let mut expanded_frame = UiOverlayFrame::default();
        append_quick_dock_sdf(&mut expanded_frame, &dock, viewport);
        approx_rect(
            expanded_frame.sdf_batches[0].primitives[0].rect,
            viewport.map_rect(dock.expanded_panel_rect()),
        );
        for (idx, button) in QuickDockButton::ALL.into_iter().enumerate() {
            let shifted_btn = dock.button_rect_shifted(idx);
            approx_rect(
                expanded_frame.sdf_batches[0].primitives[idx + 1].rect,
                viewport.map_rect(shifted_btn),
            );
            let (bx, by) = rect_center(shifted_btn);
            assert_eq!(
                dock.on_touch_down(
                    10 + idx as u64,
                    bx,
                    by,
                    t0 + Duration::from_millis(100 + idx as u64 * 40),
                ),
                DockTouchOutcome::Triggered(button)
            );
            assert_eq!(
                dock.on_touch_up(
                    10 + idx as u64,
                    bx,
                    by,
                    t0 + Duration::from_millis(120 + idx as u64 * 40),
                ),
                DockTouchOutcome::SwallowedPendingLift
            );
        }

        // Trailing shifted collapse button closes the dock.
        let (rx, ry) = rect_center(dock.collapse_button_rect_shifted());
        assert_eq!(
            dock.on_touch_down(99, rx, ry, t0 + Duration::from_millis(400)),
            DockTouchOutcome::SwallowedCollapse
        );
        assert!(!dock.expanded);
    }

    #[test]
    fn quick_dock_safe_area_insets_shift_geometry_and_hit_testing() {
        let insets = SafeAreaInsets {
            left: 96,
            top: 64,
            right: 96,
            bottom: 0,
        };
        let viewport = ViewportTransform::new([1024, 576], [0.0, 0.0], 1.0);
        let logical = safe_area_insets_logical(insets, viewport);
        assert_eq!(logical, [96.0, 64.0, 96.0, 0.0]);

        let mut dock = QuickDockState::new();
        dock.set_safe_area_insets_logical(logical);
        assert_eq!(dock.left_inset_logical(), 96.0);
        assert_eq!(dock.top_inset_logical(), 64.0);
        assert_eq!(dock.right_inset_logical(), 96.0);
        assert_eq!(dock.bottom_inset_logical(), 0.0);

        let collapsed = dock.collapsed_rect();
        assert_eq!(collapsed.x, QuickDockState::COLLAPSED_RECT.x - 96.0);
        assert_eq!(
            collapsed.y,
            QuickDockState::COLLAPSED_RECT.y.max(64.0 + 8.0)
        );
        assert!(collapsed.y + collapsed.h <= LOGICAL_H as f32 - 8.0);

        // Old unshifted pill position no longer hit-tests; shifted position expands.
        let t0 = Instant::now();
        let (old_x, old_y) = rect_center(QuickDockState::COLLAPSED_RECT);
        assert_eq!(
            dock.on_touch_down(1, old_x, old_y, t0),
            DockTouchOutcome::Ignored
        );
        let (cx, cy) = rect_center(collapsed);
        assert_eq!(
            dock.on_touch_down(2, cx, cy, t0 + Duration::from_millis(10)),
            DockTouchOutcome::SwallowedToggleExpand
        );
        assert_eq!(
            dock.on_touch_up(2, cx, cy, t0 + Duration::from_millis(20)),
            DockTouchOutcome::SwallowedPendingLift
        );

        let panel = dock.expanded_panel_rect();
        assert_eq!(panel.x, QuickDockState::EXPANDED_PANEL_RECT.x - 96.0);
        for (idx, button) in QuickDockButton::ALL.into_iter().enumerate() {
            let rect = dock.button_rect_shifted(idx);
            assert_eq!(rect.x, QuickDockState::button_rect(idx).x - 96.0);
            assert!(rect.y >= 64.0 + 8.0);
            assert!(rect.y + rect.h <= panel.y + panel.h);
            let (bx, by) = rect_center(rect);
            assert_eq!(dock.button_at_shifted(bx, by), Some(button));
        }
        let collapse = dock.collapse_button_rect_shifted();
        assert_eq!(collapse.x, QuickDockState::collapse_button_rect().x - 96.0);
        assert_eq!(
            dock.button_at_shifted(collapse.x + collapse.w * 0.5, collapse.y + collapse.h * 0.5),
            None
        );

        // SDF frame uses the same shifted geometry.
        let mut frame = UiOverlayFrame::default();
        append_quick_dock_sdf(&mut frame, &dock, viewport);
        approx_rect(
            frame.sdf_batches[0].primitives[0].rect,
            viewport.map_rect(panel),
        );

        // A deeper top inset pushes the dock below the cutout, and the bottom cap applies.
        dock.top_inset_logical = 200.0;
        assert_eq!(dock.collapsed_rect().y, 208.0);
        assert_eq!(dock.expanded_panel_rect().y, 208.0);
        assert_eq!(dock.button_rect_shifted(0).y, 208.0 + DOCK_PADDING);
        dock.top_inset_logical = 10_000.0;
        assert!(dock.collapsed_rect().y + dock.collapsed_rect().h <= LOGICAL_H as f32 - 8.0 + 1e-3);

        // Left-edge swipe zone expands rightward past the left cutout.
        let mut tracker = EdgeSwipeTracker::new();
        tracker.set_left_inset_logical(logical[0]);
        assert_eq!(tracker.edge_zone_end_x(), 96.0 + EDGE_ZONE_WIDTH);
        tracker.on_touch_down(7, 120.0, 150.0, false, t0);
        assert!(tracker.is_tracking());
        assert_eq!(
            tracker.on_touch_move(7, 180.0, 152.0, false, t0 + Duration::from_millis(30)),
            EdgeSwipeAction::OpenStatusSidebar
        );
        assert_eq!(
            tracker.on_touch_up(7, 190.0, 152.0, false, t0 + Duration::from_millis(40)),
            EdgeSwipeAction::None
        );

        // Just outside the expanded zone is not tracked.
        tracker.reset();
        tracker.on_touch_down(8, 129.0, 150.0, false, t0 + Duration::from_millis(60));
        assert!(!tracker.is_tracking());
    }

    #[test]
    fn quick_dock_place_rect_clamps_all_four_safe_area_edges() {
        let mut dock = QuickDockState::new();
        dock.left_inset_logical = 120.0;
        dock.right_inset_logical = 80.0;
        dock.top_inset_logical = 60.0;
        dock.bottom_inset_logical = 90.0;

        // Left edge clamp prevents pushing a low-x rect into the left cutout.
        let left_base = Rect::new(20.0, 150.0, 64.0, 36.0);
        let left_placed = dock.place_rect(left_base);
        assert_eq!(left_placed.x, 120.0);
        assert_eq!(left_placed.y, 150.0);

        // Right edge clamp shifts right-hugging rect inward past right cutout.
        let right_base = Rect::new(980.0, 150.0, 64.0, 36.0);
        let right_placed = dock.place_rect(right_base);
        assert!(right_placed.x + right_placed.w <= LOGICAL_W as f32 - 80.0);

        // Top edge clamp pushes rect below top cutout + 8px margin.
        let top_base = Rect::new(400.0, 10.0, 64.0, 36.0);
        let top_placed = dock.place_rect(top_base);
        assert_eq!(top_placed.y, 68.0);

        // Bottom edge clamp pushes rect above bottom cutout + 8px margin.
        let bottom_base = Rect::new(400.0, 520.0, 64.0, 36.0);
        let bottom_placed = dock.place_rect(bottom_base);
        assert_eq!(bottom_placed.y, LOGICAL_H as f32 - 90.0 - 36.0 - 8.0);
        assert!(bottom_placed.y + bottom_placed.h <= LOGICAL_H as f32 - 90.0 - 8.0);

        // Non-finite insets are safely ignored and extreme bottom/top insets never panic.
        dock.left_inset_logical = f32::NAN;
        dock.right_inset_logical = f32::INFINITY;
        dock.top_inset_logical = f32::NEG_INFINITY;
        dock.bottom_inset_logical = 10_000.0;
        let extreme = dock.place_rect(QuickDockState::COLLAPSED_RECT);
        assert!(extreme.x.is_finite() && extreme.y.is_finite());
        assert_eq!(extreme.y, 0.0);
    }

    #[test]
    fn quick_dock_buttons_track_clamped_panel_delta_across_top_inset_window() {
        let viewport = ViewportTransform::identity();
        let top_insets = [
            0.0f32, 50.0, 103.0, 104.0, 105.0, 106.0, 108.0, 110.0, 111.0, 140.0,
        ];
        for top_inset in top_insets {
            for right_inset in [0.0f32, 24.0, 80.0] {
                let mut dock = QuickDockState::new();
                dock.top_inset_logical = top_inset;
                dock.right_inset_logical = right_inset;
                dock.expanded = true;

                let panel = dock.expanded_panel_rect();
                let base_panel = QuickDockState::EXPANDED_PANEL_RECT;
                let expected_dx = panel.x - base_panel.x;
                let expected_dy = panel.y - base_panel.y;

                for (idx, button) in QuickDockButton::ALL.into_iter().enumerate() {
                    let base_btn = QuickDockState::button_rect(idx);
                    let btn = dock.button_rect_shifted(idx);
                    assert_eq!(btn.w, base_btn.w);
                    assert_eq!(btn.h, base_btn.h);
                    assert_eq!(btn.x - panel.x, base_btn.x - base_panel.x);
                    assert_eq!(btn.y - panel.y, base_btn.y - base_panel.y);
                    assert!((btn.x - (base_btn.x + expected_dx)).abs() < 1e-3);
                    assert!((btn.y - (base_btn.y + expected_dy)).abs() < 1e-3);
                    assert!(btn.x >= panel.x && btn.x + btn.w <= panel.x + panel.w);
                    assert!(btn.y >= panel.y && btn.y + btn.h <= panel.y + panel.h);

                    let (cx, cy) = rect_center(btn);
                    assert_eq!(dock.button_at_shifted(cx, cy), Some(button));
                }

                if top_inset > 104.0 && top_inset <= 110.0 {
                    assert_eq!(panel.y, top_inset + 8.0);
                    assert_eq!(dock.button_rect_shifted(0).y, panel.y + DOCK_PADDING);
                }

                let base_collapse = QuickDockState::collapse_button_rect();
                let collapse = dock.collapse_button_rect_shifted();
                assert_eq!(collapse.x - panel.x, base_collapse.x - base_panel.x);
                assert_eq!(collapse.y - panel.y, base_collapse.y - base_panel.y);
                assert!(collapse.x >= panel.x && collapse.x + collapse.w <= panel.x + panel.w);
                assert!(collapse.y >= panel.y && collapse.y + collapse.h <= panel.y + panel.h);
                assert_eq!(
                    dock.button_at_shifted(
                        collapse.x + collapse.w * 0.5,
                        collapse.y + collapse.h * 0.5,
                    ),
                    None
                );

                let mut frame = UiOverlayFrame::default();
                append_quick_dock_sdf(&mut frame, &dock, viewport);
                approx_rect(
                    frame.sdf_batches[0].primitives[0].rect,
                    viewport.map_rect(panel),
                );
                for idx in 0..QuickDockButton::COUNT {
                    approx_rect(
                        frame.sdf_batches[0].primitives[idx + 1].rect,
                        viewport.map_rect(dock.button_rect_shifted(idx)),
                    );
                }
                approx_rect(
                    frame.sdf_batches[0].primitives[QuickDockButton::COUNT + 1].rect,
                    viewport.map_rect(collapse),
                );

                let t0 = Instant::now();
                assert_eq!(
                    dock.on_touch_down(1, panel.x + 1.0, panel.y + 1.0, t0),
                    DockTouchOutcome::SwallowedPendingLift
                );
                let _ = dock.on_touch_up(1, panel.x + 1.0, panel.y + 1.0, t0);
                let (first_cx, first_cy) =
                    rect_center(dock.button_rect_shifted(QuickDockButton::History.index()));
                assert_eq!(
                    dock.on_touch_down(2, first_cx, first_cy, t0),
                    DockTouchOutcome::Triggered(QuickDockButton::History)
                );
                let _ = dock.on_touch_up(2, first_cx, first_cy, t0);
                assert_eq!(
                    dock.on_touch_down(3, collapse.x + 2.0, collapse.y + 2.0, t0),
                    DockTouchOutcome::SwallowedCollapse
                );
            }
        }
    }

    #[test]
    fn quick_dock_on_touch_cancel_releases_only_matching_capture() {
        let mut dock = QuickDockState::new();
        let t0 = Instant::now();
        let (cx, cy) = rect_center(QuickDockState::COLLAPSED_RECT);

        assert_eq!(
            dock.on_touch_down(11, cx, cy, t0),
            DockTouchOutcome::SwallowedToggleExpand
        );
        assert!(dock.owns_touch(11));

        // Cancelling a different touch ID must keep touch 11 captured.
        dock.on_touch_cancel(99);
        assert!(dock.owns_touch(11));

        // Cancelling touch 11 releases capture cleanly.
        dock.on_touch_cancel(11);
        assert!(!dock.owns_touch(11));

        // Subsequent lift for touch 11 is no longer swallowed by the dock.
        assert_eq!(
            dock.on_touch_up(11, cx, cy, t0 + Duration::from_millis(50)),
            DockTouchOutcome::Ignored
        );
    }
}
