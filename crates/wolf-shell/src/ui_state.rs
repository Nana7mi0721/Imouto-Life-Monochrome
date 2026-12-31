//! Pure frontend overlay state, layout geometry, hit-testing, and `_bg_resume.sav` freshness checks.
//!
//! Operates strictly in `1024x576` logical coordinates without GPU or window dependencies
//! so every overlay interaction is unit-testable headlessly.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::cli::{EyeCarePreset, ScalePreset};
use crate::config::{FrontendConfig, AUTO_SAVE_SLOT_MAX, AUTO_SAVE_SLOT_MIN};
use crate::input::{EscapeContext, WheelContext};

/// Filename of the background suspension recovery snapshot.
pub const BG_RESUME_FILENAME: &str = "_bg_resume.sav";

/// Right-hand auto-save notice panel rectangle on the `12xxx` save-grid (`1024x576`).
pub const SAVE_NOTICE_RECT: Rect = Rect::new(716.0, 96.0, 276.0, 216.0);

/// In-game save-grid "结束" (return to title) button rectangle below [`SAVE_NOTICE_RECT`].
pub const SAVE_RETURN_RECT: Rect = Rect::new(892.0, 330.0, 90.0, 70.0);

/// Title save-grid left "导入" button rectangle below [`SAVE_NOTICE_RECT`].
pub const SAVE_IMPORT_RECT: Rect = Rect::new(800.0, 330.0, 90.0, 70.0);

/// Title save-grid right "导出" button rectangle below [`SAVE_NOTICE_RECT`].
pub const SAVE_EXPORT_RECT: Rect = Rect::new(898.0, 330.0, 90.0, 70.0);

/// Six-line auto-save notice displayed inside [`SAVE_NOTICE_RECT`] while the `12xxx` save-grid is open.
pub const SAVE_NOTICE_LINES: [&str; 6] = [
    "烦请注意：",
    "存档的第一栏",
    "为自动存档所使用。",
    "第一栏已有存档数据时，",
    "请先读取该存档，",
    "重新保存至合适位置。",
];

/// Total number of target slots offered when importing a single `.sav` file
/// (`0` = `System.sav`, `1..=4` = `SaveData01..04.sav`).
pub const SAVE_IMPORT_TARGET_COUNT: usize = 5;

/// Human-readable label for a single-`.sav` import target index (`0` = `System.sav`,
/// `1..=4` = `SaveData01..04.sav`).
#[must_use]
pub const fn save_import_target_label(index: usize) -> &'static str {
    match index {
        0 => "系统设置 (System.sav)",
        1 => "存档槽 01 (SaveData01.sav)",
        2 => "存档槽 02 (SaveData02.sav)",
        3 => "存档槽 03 (SaveData03.sav)",
        4 => "存档槽 04 (SaveData04.sav)",
        _ => "存档槽 01 (SaveData01.sav)",
    }
}

/// Axis-aligned rectangle in `1024x576` logical coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// Left edge X.
    pub x: f32,
    /// Top edge Y.
    pub y: f32,
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

impl Rect {
    /// Constructs a new rectangle.
    #[must_use]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Returns true if `(px, py)` lies within `[x, x + w) x [y, y + h)`.
    #[must_use]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

/// Logical row kinds displayed in the 5-row quick-settings panel (`F2` / `Esc`).
///
/// Row 3 adapts to the input mode: [`Self::RememberWindow`] on desktop
/// (`touch_mode == false`) and [`Self::TouchDock`] on touch devices
/// (`touch_mode == true`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickSettingsRow {
    /// Row 0: Eye-care multiplicative tone (`Off / WarmPaper / Night`).
    EyeCare,
    /// Row 1: Display scaling preset (`Integer / FitNearest / FitLinear`).
    ScaleMode,
    /// Row 2: Daily auto-save slot (`Off` or `1..=20`).
    AutoSaveSlot,
    /// Row 3 (desktop): Remember desktop window geometry (`On / Off`).
    RememberWindow,
    /// Row 3 (`touch_mode`): Floating quick-dock bar visibility (`Auto-fade / Hidden`).
    TouchDock,
    /// Row 4: Static-scene idle throttle (`On / Off`).
    IdleThrottle,
    /// Row 5: Presentation FPS cap (`60` / platform tiers; screen-limited when 60 Hz only).
    FpsCap,
}

impl QuickSettingsRow {
    /// Total number of quick-settings rows.
    pub const COUNT: usize = 6;

    /// Converts a row index `0..5` to [`QuickSettingsRow`] using desktop layout
    /// (`touch_mode = false`).
    #[must_use]
    pub const fn from_index(index: usize) -> Option<Self> {
        Self::from_index_for_mode(index, false)
    }

    /// Converts a row index `0..5` to [`QuickSettingsRow`] for the given `touch_mode`.
    #[must_use]
    pub const fn from_index_for_mode(index: usize, touch_mode: bool) -> Option<Self> {
        match index {
            0 => Some(Self::EyeCare),
            1 => Some(Self::ScaleMode),
            2 => Some(Self::AutoSaveSlot),
            3 => Some(if touch_mode {
                Self::TouchDock
            } else {
                Self::RememberWindow
            }),
            4 => Some(Self::IdleThrottle),
            5 => Some(Self::FpsCap),
            _ => None,
        }
    }

    /// 0-based vertical row index (`0..6`) in the quick-settings panel.
    #[must_use]
    pub const fn row_index(self) -> usize {
        match self {
            Self::EyeCare => 0,
            Self::ScaleMode => 1,
            Self::AutoSaveSlot => 2,
            Self::RememberWindow | Self::TouchDock => 3,
            Self::IdleThrottle => 4,
            Self::FpsCap => 5,
        }
    }

    /// Localized row label displayed in the quick-settings panel.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::EyeCare => "护眼色调",
            Self::ScaleMode => "画面缩放",
            Self::AutoSaveSlot => "每日自动存档",
            Self::RememberWindow => "记住窗口位置",
            Self::TouchDock => "快捷悬浮条",
            Self::IdleThrottle => "静止节能降帧",
            Self::FpsCap => "帧率上限",
        }
    }

    /// Localized segment labels for segmented-control rows (empty for the stepper row).
    #[must_use]
    pub const fn segment_labels(self) -> &'static [&'static str] {
        match self {
            Self::EyeCare => &["原色", "暖纸", "暗夜"],
            Self::ScaleMode => &["整数", "锐利", "柔和"],
            Self::AutoSaveSlot => &[],
            Self::RememberWindow => &["记住", "不记住"],
            Self::TouchDock => &["自动淡出", "隐藏"],
            Self::IdleThrottle => &["开启", "关闭"],
            Self::FpsCap => &[],
        }
    }

    /// Number of discrete segments for segmented-control rows (`0` for the stepper row).
    #[must_use]
    pub const fn segment_count(self) -> usize {
        match self {
            Self::EyeCare | Self::ScaleMode => 3,
            Self::AutoSaveSlot => 0,
            Self::RememberWindow | Self::TouchDock | Self::IdleThrottle => 2,
            Self::FpsCap => 0,
        }
    }
}

/// Setting mutation emitted when a quick-settings row changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickSettingsChange {
    /// Eye-care preset updated.
    EyeCare(EyeCarePreset),
    /// Scale preset updated.
    ScaleMode(ScalePreset),
    /// Auto-save slot updated (`None` = off, `Some(1..=20)` = slot).
    AutoSaveSlot(Option<u32>),
    /// Remember-window toggle updated (desktop mode, row 3).
    RememberWindow(bool),
    /// Quick-dock visibility toggle updated (`touch_mode`, row 3; `true` = auto-fade, `false` = hidden).
    TouchDock(bool),
    /// Idle-throttle toggle updated.
    IdleThrottle(bool),
    /// Presentation FPS cap selected (`60`, `80`, `90`, or `120`).
    FpsCap(u32),
}

/// Outcome of a mouse click on the quick-settings overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickSettingsClick {
    /// Clicked the close button or outside the panel.
    Closed,
    /// Activated a control and changed a preference.
    Changed(QuickSettingsChange),
    /// Clicked inside the panel without changing any value.
    Ignored,
}

/// State and hit-test geometry of the 6-row quick-settings panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickSettingsState {
    /// Whether the panel is currently open.
    pub open: bool,
    /// Focused row index (`0..5`).
    pub cursor: usize,
    /// Hovered row index, if any.
    pub hover_row: Option<usize>,
    /// Hovered segment within `hover_row`, if any.
    pub hover_segment: Option<usize>,
    /// Whether the pointer is hovering the close button.
    pub hover_close: bool,
    /// Whether the panel is operating in touch/mobile mode (row 3 switches to `TouchDock`).
    pub touch_mode: bool,
    /// Current eye-care tone preset.
    pub eye_care: EyeCarePreset,
    /// Current scale preset.
    pub scale_mode: ScalePreset,
    /// Daily auto-save slot (`None` = off, `Some(1..=20)`).
    pub auto_save_slot: Option<u32>,
    /// Whether window position/size memory is enabled (desktop mode, row 3).
    pub remember_window: bool,
    /// Whether the floating touch quick-dock is enabled (`touch_mode`, row 3).
    pub dock_visible: bool,
    /// Whether idle throttling is enabled.
    pub idle_throttle: bool,
    /// Current effective presentation FPS displayed on the `FpsCap` row.
    pub fps_cap: u32,
    /// Available FPS tiers for the current platform and display (for `FpsCap` cycling).
    pub fps_tiers: Vec<u32>,
    /// One-shot informational toast queued by `FpsCap` on 60 Hz-only screens.
    pub pending_toast: Option<String>,
}

impl Default for QuickSettingsState {
    fn default() -> Self {
        Self {
            open: false,
            cursor: 0,
            hover_row: None,
            hover_segment: None,
            hover_close: false,
            touch_mode: false,
            eye_care: EyeCarePreset::Off,
            scale_mode: ScalePreset::FitNearest,
            auto_save_slot: Some(1),
            remember_window: true,
            dock_visible: true,
            idle_throttle: false,
            fps_cap: 60,
            fps_tiers: vec![60],
            pending_toast: None,
        }
    }
}

impl QuickSettingsState {
    /// Panel bounding rectangle aligned with `QuickSettingsPanel.gd`.
    pub const PANEL_RECT: Rect = Rect::new(222.0, 102.0, 580.0, 428.0);
    /// Close button rectangle in the panel header.
    pub const CLOSE_RECT: Rect = Rect::new(710.0, 116.0, 68.0, 28.0);
    /// Top Y coordinate of row 0.
    pub const ROW_TOP: f32 = 162.0;
    /// Vertical stride per row.
    pub const ROW_HEIGHT: f32 = 48.0;
    /// Control column X coordinate.
    pub const CONTROL_X: f32 = 430.0;
    /// Control column width.
    pub const CONTROL_WIDTH: f32 = 340.0;
    /// Control box height.
    pub const CONTROL_HEIGHT: f32 = 32.0;
    /// Width of left/right arrow hit zones on the auto-save stepper row.
    pub const STEPPER_ARROW_WIDTH: f32 = 44.0;

    /// Initializes quick-settings values from a loaded [`FrontendConfig`] using desktop mode.
    #[must_use]
    pub fn from_config(cfg: &FrontendConfig, resolved_idle_throttle: bool) -> Self {
        Self::from_config_for_mode(cfg, resolved_idle_throttle, false)
    }

    /// Initializes quick-settings values from a loaded [`FrontendConfig`] for the given
    /// `touch_mode`.
    #[must_use]
    pub fn from_config_for_mode(
        cfg: &FrontendConfig,
        resolved_idle_throttle: bool,
        touch_mode: bool,
    ) -> Self {
        Self {
            open: false,
            cursor: 0,
            hover_row: None,
            hover_segment: None,
            hover_close: false,
            touch_mode,
            eye_care: cfg.eye_care,
            scale_mode: cfg.scale_mode,
            auto_save_slot: cfg.auto_save_slot,
            remember_window: cfg.remember_window,
            dock_visible: cfg.dock_visible,
            idle_throttle: resolved_idle_throttle,
            fps_cap: cfg
                .target_fps
                .explicit_hz()
                .unwrap_or_else(|| cfg.fps_tier.target_fps()),
            fps_tiers: vec![60],
            pending_toast: None,
        }
    }

    /// Returns the logical [`QuickSettingsRow`] at vertical index `row` (`0..5`) for the
    /// current `touch_mode`.
    #[must_use]
    pub const fn row_kind(&self, row: usize) -> Option<QuickSettingsRow> {
        QuickSettingsRow::from_index_for_mode(row, self.touch_mode)
    }

    /// Writes current quick-settings values back into `cfg`.
    pub fn apply_to_config(&self, cfg: &mut FrontendConfig) {
        cfg.eye_care = self.eye_care;
        cfg.scale_mode = self.scale_mode;
        cfg.auto_save_slot = self.auto_save_slot;
        if self.touch_mode {
            cfg.dock_visible = self.dock_visible;
        } else {
            cfg.remember_window = self.remember_window;
        }
        cfg.idle_throttle = Some(self.idle_throttle);
    }

    /// Opens the panel and resets focus/hover state.
    pub fn open(&mut self) {
        self.open = true;
        self.cursor = 0;
        self.pending_toast = None;
        self.clear_hover();
    }

    /// Closes the panel and clears hover state.
    pub fn close(&mut self) {
        self.open = false;
        self.pending_toast = None;
        self.clear_hover();
    }

    /// Clears pointer hover indicators.
    pub fn clear_hover(&mut self) {
        self.hover_row = None;
        self.hover_segment = None;
        self.hover_close = false;
    }

    /// Updates available FPS tiers and current effective FPS for the `FpsCap` row.
    pub fn set_fps_cap_state(&mut self, mut tiers: Vec<u32>, effective_fps: u32) {
        tiers.retain(|&t| t > 0);
        tiers.sort_unstable();
        tiers.dedup();
        if tiers.is_empty() {
            tiers.push(60);
        }
        self.fps_tiers = tiers;
        self.fps_cap = effective_fps;
    }

    /// Returns `true` when the current screen only supports a single (60 Hz) tier.
    #[must_use]
    pub fn fps_cap_only_screen_limit(&self) -> bool {
        self.fps_tiers.len() <= 1
    }

    /// Formatted value text for the `FpsCap` row control.
    #[must_use]
    pub fn fps_cap_display_label(&self) -> String {
        if self.fps_cap_only_screen_limit() {
            "60 FPS（屏幕上限）".to_owned()
        } else {
            format!("{} FPS", self.fps_cap)
        }
    }

    /// Drains a queued informational toast (e.g. `当前屏幕仅支持 60 Hz`).
    pub fn take_pending_toast(&mut self) -> Option<String> {
        self.pending_toast.take()
    }

    fn step_fps_cap(&mut self, dir: i32) -> Option<QuickSettingsChange> {
        if self.fps_tiers.is_empty() {
            self.pending_toast = Some("当前屏幕仅支持 60 Hz".to_owned());
            return None;
        }
        let count = self.fps_tiers.len() as i32;
        if count <= 1 {
            self.pending_toast = Some("当前屏幕仅支持 60 Hz".to_owned());
            return None;
        }
        let current_idx = self
            .fps_tiers
            .iter()
            .position(|&t| t == self.fps_cap)
            .unwrap_or_else(|| {
                self.fps_tiers
                    .iter()
                    .position(|&t| t > self.fps_cap)
                    .unwrap_or(self.fps_tiers.len() - 1)
            }) as i32;
        let dir = if dir < 0 { -1 } else { 1 };
        let next_idx = (current_idx + dir).rem_euclid(count) as usize;
        let next = self.fps_tiers[next_idx];
        self.fps_cap = next;
        Some(QuickSettingsChange::FpsCap(next))
    }

    /// Moves the focused row cursor by `delta` with wrap-around across the 6 rows.
    pub fn move_cursor(&mut self, delta: i32) {
        let count = QuickSettingsRow::COUNT as i32;
        self.cursor = (self.cursor as i32 + delta).rem_euclid(count) as usize;
    }

    /// Steps the focused row left (`delta < 0`) or right (`delta > 0`).
    pub fn step_current(&mut self, delta: i32) -> Option<QuickSettingsChange> {
        let dir = if delta < 0 { -1 } else { 1 };
        self.step_row(self.cursor, dir)
    }

    /// Activates the focused row with Enter/Space (cycles every row including the
    /// auto-save slot `None -> 1 -> ... -> 20 -> None`).
    pub fn activate_current(&mut self) -> Option<QuickSettingsChange> {
        if self.cursor == QuickSettingsRow::AutoSaveSlot.row_index() {
            let next = match self.auto_save_slot {
                None => Some(AUTO_SAVE_SLOT_MIN),
                Some(slot) if slot >= AUTO_SAVE_SLOT_MAX => None,
                Some(slot) => Some(slot + 1),
            };
            self.auto_save_slot = next;
            return Some(QuickSettingsChange::AutoSaveSlot(next));
        }
        self.step_row(self.cursor, 1)
    }

    /// Bounding rectangle for row `row` (`0..5`).
    #[must_use]
    pub fn row_rect(row: usize) -> Rect {
        Rect::new(
            Self::PANEL_RECT.x + 24.0,
            Self::ROW_TOP + row as f32 * Self::ROW_HEIGHT,
            Self::PANEL_RECT.w - 48.0,
            Self::ROW_HEIGHT - 6.0,
        )
    }

    /// Bounding rectangle for the interactive control in row `row` (`0..5`).
    #[must_use]
    pub fn control_rect(row: usize) -> Rect {
        Rect::new(
            Self::CONTROL_X,
            Self::ROW_TOP + row as f32 * Self::ROW_HEIGHT + 5.0,
            Self::CONTROL_WIDTH,
            Self::CONTROL_HEIGHT,
        )
    }

    /// Returns which row contains `(x, y)`, if any.
    #[must_use]
    pub fn row_at(x: f32, y: f32) -> Option<usize> {
        (0..QuickSettingsRow::COUNT).find(|&row| Self::row_rect(row).contains(x, y))
    }

    /// Returns which segment inside `row`'s segmented control contains `(x, y)`.
    #[must_use]
    pub fn segment_at(row: usize, x: f32, y: f32) -> Option<usize> {
        let count = QuickSettingsRow::from_index(row)?.segment_count();
        if count == 0 {
            return None;
        }
        let rect = Self::control_rect(row);
        if !rect.contains(x, y) {
            return None;
        }
        let seg_w = rect.w / count as f32;
        let idx = ((x - rect.x) / seg_w).floor() as usize;
        Some(idx.min(count - 1))
    }

    /// Updates hover state from logical pointer coordinates.
    pub fn on_mouse_move(&mut self, x: f32, y: f32) {
        if !self.open {
            return;
        }
        self.hover_close = Self::CLOSE_RECT.contains(x, y);
        self.hover_row = Self::row_at(x, y);
        self.hover_segment = self.hover_row.and_then(|row| Self::segment_at(row, x, y));
    }

    /// Handles a left mouse click at logical coordinates `(x, y)`.
    pub fn on_mouse_click(&mut self, x: f32, y: f32) -> QuickSettingsClick {
        if !self.open {
            return QuickSettingsClick::Ignored;
        }
        if Self::CLOSE_RECT.contains(x, y) || !Self::PANEL_RECT.contains(x, y) {
            self.close();
            return QuickSettingsClick::Closed;
        }
        let Some(row) = Self::row_at(x, y) else {
            return QuickSettingsClick::Ignored;
        };
        self.cursor = row;

        if self.row_kind(row) == Some(QuickSettingsRow::FpsCap) {
            if Self::control_rect(row).contains(x, y) {
                if let Some(change) = self.step_fps_cap(1) {
                    return QuickSettingsClick::Changed(change);
                }
            }
            return QuickSettingsClick::Ignored;
        }

        if let Some(seg) = Self::segment_at(row, x, y) {
            if let Some(change) = self.set_segment(row, seg) {
                return QuickSettingsClick::Changed(change);
            }
            return QuickSettingsClick::Ignored;
        }

        if row == QuickSettingsRow::AutoSaveSlot.row_index() {
            let rect = Self::control_rect(row);
            if rect.contains(x, y) {
                if x < rect.x + Self::STEPPER_ARROW_WIDTH {
                    if let Some(change) = self.step_auto_save(-1) {
                        return QuickSettingsClick::Changed(change);
                    }
                } else if x >= rect.x + rect.w - Self::STEPPER_ARROW_WIDTH {
                    if let Some(change) = self.step_auto_save(1) {
                        return QuickSettingsClick::Changed(change);
                    }
                }
            }
        }
        QuickSettingsClick::Ignored
    }

    fn set_segment(&mut self, row: usize, segment: usize) -> Option<QuickSettingsChange> {
        match self.row_kind(row)? {
            QuickSettingsRow::EyeCare => {
                let next = EyeCarePreset::from_index(segment.min(2));
                if next == self.eye_care {
                    return None;
                }
                self.eye_care = next;
                Some(QuickSettingsChange::EyeCare(next))
            }
            QuickSettingsRow::ScaleMode => {
                let next = ScalePreset::from_index(segment.min(2));
                if next == self.scale_mode {
                    return None;
                }
                self.scale_mode = next;
                Some(QuickSettingsChange::ScaleMode(next))
            }
            QuickSettingsRow::AutoSaveSlot => None,
            QuickSettingsRow::RememberWindow => {
                let next = segment == 0;
                if next == self.remember_window {
                    return None;
                }
                self.remember_window = next;
                Some(QuickSettingsChange::RememberWindow(next))
            }
            QuickSettingsRow::TouchDock => {
                let next = segment == 0;
                if next == self.dock_visible {
                    return None;
                }
                self.dock_visible = next;
                Some(QuickSettingsChange::TouchDock(next))
            }
            QuickSettingsRow::IdleThrottle => {
                let next = segment == 0;
                if next == self.idle_throttle {
                    return None;
                }
                self.idle_throttle = next;
                Some(QuickSettingsChange::IdleThrottle(next))
            }
            QuickSettingsRow::FpsCap => None,
        }
    }

    fn step_row(&mut self, row: usize, dir: i32) -> Option<QuickSettingsChange> {
        let kind = self.row_kind(row)?;
        if kind == QuickSettingsRow::AutoSaveSlot {
            return self.step_auto_save(dir);
        }
        if kind == QuickSettingsRow::FpsCap {
            return self.step_fps_cap(dir);
        }
        let count = kind.segment_count() as i32;
        let current = match kind {
            QuickSettingsRow::EyeCare => self.eye_care.as_index(),
            QuickSettingsRow::ScaleMode => self.scale_mode.as_index(),
            QuickSettingsRow::RememberWindow => usize::from(!self.remember_window),
            QuickSettingsRow::TouchDock => usize::from(!self.dock_visible),
            QuickSettingsRow::IdleThrottle => usize::from(!self.idle_throttle),
            QuickSettingsRow::AutoSaveSlot | QuickSettingsRow::FpsCap => 0,
        } as i32;
        let next = (current + dir).rem_euclid(count) as usize;
        self.set_segment(row, next)
    }

    fn step_auto_save(&mut self, dir: i32) -> Option<QuickSettingsChange> {
        let current = self.auto_save_slot.unwrap_or(0) as i32;
        let next_raw = (current + dir).clamp(0, AUTO_SAVE_SLOT_MAX as i32) as u32;
        let next = (next_raw >= AUTO_SAVE_SLOT_MIN).then_some(next_raw);
        if next == self.auto_save_slot {
            return None;
        }
        self.auto_save_slot = next;
        Some(QuickSettingsChange::AutoSaveSlot(next))
    }
}

/// Scissor-clipped message list in panel coordinates, excluding the scrollbar.
pub const BACKLOG_CONTENT_RECT: Rect = Rect::new(100.0, 92.0, 816.0, 404.0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BacklogPointer {
    #[cfg(not(target_env = "ohos"))]
    Mouse,
    Touch(u64),
}

#[derive(Clone, Debug, PartialEq)]
struct BacklogDrag {
    pointer: BacklogPointer,
    y: f32,
    last_motion: Instant,
}

/// State and visible-window logic for the dialogue backlog overlay (`L` / wheel up).
#[derive(Clone, Debug, PartialEq)]
pub struct BacklogState {
    /// Whether the backlog overlay is open.
    pub open: bool,
    /// Retained transcript entries (oldest first, capped at [`Self::MAX_ENTRIES`]).
    pub entries: Vec<String>,
    /// Index of the first visible entry (`0..=max_scroll()`).
    pub scroll_offset: usize,
    /// Maximum number of entries displayed simultaneously.
    pub visible_rows: usize,
    pub(crate) row_fraction: f32,
    drag: Option<BacklogDrag>,
    velocity: f32,
    bottom_notch: bool,
}

impl Default for BacklogState {
    fn default() -> Self {
        Self::new()
    }
}

impl BacklogState {
    /// Maximum number of transcript lines retained in the backlog overlay.
    pub const MAX_ENTRIES: usize = wolf_game::game::HISTORY_LIMIT;
    /// Default number of visible rows per page.
    pub const DEFAULT_VISIBLE_ROWS: usize = 12;
    /// Lines scrolled per wheel notch.
    pub const WHEEL_STEP_ROWS: i32 = 3;

    /// Creates a closed, empty backlog state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            open: false,
            entries: Vec::new(),
            scroll_offset: 0,
            visible_rows: Self::DEFAULT_VISIBLE_ROWS,
            row_fraction: 0.0,
            drag: None,
            velocity: 0.0,
            bottom_notch: false,
        }
    }

    /// Opens the backlog populated with the newest non-empty entries from `history`
    /// and scrolls to the bottom (most recent dialogue).
    pub fn open_with(&mut self, history: &[String]) {
        self.open_lines(history.iter());
    }

    pub(crate) fn open_lines<'a>(&mut self, lines: impl DoubleEndedIterator<Item = &'a String>) {
        self.entries = lines
            .rev()
            .filter(|s| !s.trim().is_empty())
            .take(Self::MAX_ENTRIES)
            .cloned()
            .collect();
        self.entries.reverse();
        self.open = true;
        self.scroll_to_bottom();
    }

    /// Closes the backlog overlay and releases cloned transcript entries.
    pub fn close(&mut self) {
        self.open = false;
        self.scroll_to_top();
        self.entries.clear();
        self.entries.shrink_to_fit();
    }

    /// Largest valid `scroll_offset`.
    #[must_use]
    pub fn max_scroll(&self) -> usize {
        self.entries.len().saturating_sub(self.visible_rows.max(1))
    }

    /// Adjusts `scroll_offset` by `delta` (`<0` toward older entries, `>0` toward newer).
    pub fn scroll_lines(&mut self, delta: i32) {
        self.reset_input();
        self.row_fraction = 0.0;
        let max = self.max_scroll() as i64;
        let next = (self.scroll_offset as i64 + i64::from(delta)).clamp(0, max);
        self.scroll_offset = next as usize;
    }

    /// Applies mouse wheel input (`wheel_delta > 0` scrolls UP toward older entries).
    pub fn scroll_wheel(&mut self, wheel_delta: i32) {
        if wheel_delta == 0 || !self.open {
            return;
        }
        if wheel_delta < 0 && self.scroll_offset == self.max_scroll() {
            if self.bottom_notch {
                self.close();
            } else {
                self.reset_input();
                self.bottom_notch = true;
            }
            return;
        }
        self.scroll_lines(wheel_delta.saturating_mul(-Self::WHEEL_STEP_ROWS));
    }

    pub(crate) fn reset_input(&mut self) {
        self.drag = None;
        self.velocity = 0.0;
        self.bottom_notch = false;
    }

    pub(crate) fn begin_drag(&mut self, pointer: BacklogPointer, [x, y]: [f32; 2], now: Instant) {
        if !self.open || self.drag.is_some() {
            return;
        }
        self.reset_input();
        if BACKLOG_CONTENT_RECT.contains(x, y) {
            self.drag = Some(BacklogDrag {
                pointer,
                y,
                last_motion: now,
            });
        }
    }

    pub(crate) fn drag_to(&mut self, pointer: BacklogPointer, y: f32, now: Instant) {
        let Some(drag) = &mut self.drag else { return };
        if drag.pointer != pointer || !y.is_finite() || y == drag.y {
            return;
        }
        let distance = drag.y - y;
        let dt = now
            .saturating_duration_since(drag.last_motion)
            .as_secs_f32();
        drag.y = y;
        drag.last_motion = now;
        self.velocity = (distance / dt.max(0.001)).clamp(-2400.0, 2400.0);
        self.scroll_pixels(distance);
    }

    pub(crate) fn end_drag(&mut self, pointer: BacklogPointer, now: Instant) {
        let Some(drag) = &self.drag else { return };
        if drag.pointer != pointer {
            return;
        }
        if now.saturating_duration_since(drag.last_motion) > Duration::from_millis(100) {
            self.velocity = 0.0;
        }
        self.drag = None;
    }

    fn scroll_pixels(&mut self, distance: f32) {
        let stride = BACKLOG_CONTENT_RECT.h / self.visible_rows.max(1) as f32;
        let next = self.scroll_offset as f32 + self.row_fraction + distance / stride;
        let max = self.max_scroll() as f32;
        if next <= 0.0 || next >= max {
            self.velocity = 0.0;
        }
        let offset = next.clamp(0.0, max);
        self.scroll_offset = offset as usize;
        self.row_fraction = offset.fract();
    }

    fn tick(&mut self, dt: f32) {
        if self.drag.is_none() && self.velocity != 0.0 {
            self.scroll_pixels(self.velocity * dt);
            self.velocity *= 0.88_f32.powf(dt * 60.0);
            if self.velocity.abs() < 2.0 {
                self.velocity = 0.0;
            }
        }
    }

    /// Scrolls up by one full page toward older entries.
    pub fn page_up(&mut self) {
        let step = self.visible_rows.max(1) as i32;
        self.scroll_lines(-step);
    }

    /// Scrolls down by one full page toward newer entries.
    pub fn page_down(&mut self) {
        let step = self.visible_rows.max(1) as i32;
        self.scroll_lines(step);
    }

    /// Jumps to the oldest entry.
    pub fn scroll_to_top(&mut self) {
        self.reset_input();
        self.row_fraction = 0.0;
        self.scroll_offset = 0;
    }

    /// Jumps to the newest entries.
    pub fn scroll_to_bottom(&mut self) {
        self.reset_input();
        self.row_fraction = 0.0;
        self.scroll_offset = self.max_scroll();
    }

    /// Index range of entries visible in the current viewport.
    #[must_use]
    pub fn visible_range(&self) -> Range<usize> {
        let rows = self.visible_rows.max(1);
        let start = self.scroll_offset.min(self.max_scroll());
        let end = (start + rows + usize::from(self.row_fraction > 0.0)).min(self.entries.len());
        start..end
    }

    /// Slice of entries visible in the current viewport.
    #[must_use]
    pub fn visible_entries(&self) -> &[String] {
        let range = self.visible_range();
        &self.entries[range]
    }
}

/// Modal confirmation dialog variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModalKind {
    /// Confirmation before overwriting an occupied save slot.
    OverwriteSave {
        /// 1-based save slot number.
        slot: u32,
        /// Existing slot summary label.
        label: String,
    },
    /// Title load-grid action selector for an occupied save slot.
    TitleLoadSlot {
        /// 1-based save slot number.
        slot: u32,
    },
    /// Retry a failed numbered load with its validated previous save.
    RecoverSaveSlot {
        slot: u32,
    },
    /// Confirmation before permanently deleting a save slot file.
    ConfirmDeleteSave {
        /// 1-based save slot number.
        slot: u32,
    },
    /// Prompt to recover an interrupted background snapshot (`_bg_resume.sav`).
    RecoverBgResume {
        /// Absolute path to `_bg_resume.sav`.
        path: PathBuf,
    },
    /// Confirmation before returning to the title screen.
    ConfirmReturnToTitle,
    /// Confirmation before exiting the application.
    ConfirmQuit,
    ConfirmSaveImport {
        source_path: PathBuf,
        checksum_warning: bool,
        file_count: usize,
        /// Read-only impact summary shown before the destructive import.
        summary: String,
    },
    /// Target selector before importing a validated single `.sav` file.
    SelectSavImportTarget {
        /// Selected source `.sav` path.
        source_path: PathBuf,
        /// Selected destination index (`0` = `System.sav`, `1..=4` = `SaveData01..04.sav`).
        target_index: usize,
    },
    RestartRequired {
        detail: String,
    },
    /// Completion summary modal after a save export or import operation.
    SaveTransferDone {
        /// Modal header title.
        title: String,
        /// Multi-line transfer summary detail.
        detail: String,
        /// When true, confirm button offers hot-reloading the game to refresh saves.
        can_restart: bool,
    },
}

/// Decision produced by a modal dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModalDecision {
    /// Primary button (index 0): save/overwrite, return to title, quit, import, resume, restart.
    Confirm,
    /// Secondary button on 3-button modals (index 1 of 3): e.g. "读取此存档" on an occupied save slot.
    Secondary,
    /// Cancel / dismiss button (last button or clicking outside).
    Cancel,
}

/// State and hit-test geometry of an active modal dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModalState {
    /// Dialog variant and payload.
    pub kind: ModalKind,
    /// Focused button index (`0..button_count()`).
    pub selected: usize,
    /// Hovered button index, if any.
    pub hover_button: Option<usize>,
}

impl ModalState {
    /// Standard modal panel rectangle aligned with `_ModalLayer`.
    pub const PANEL_RECT: Rect = Rect::new(212.0, 160.0, 600.0, 250.0);
    /// Button width.
    pub const BUTTON_W: f32 = 160.0;
    /// Button height.
    pub const BUTTON_H: f32 = 44.0;
    /// Horizontal gap between adjacent buttons.
    pub const BUTTON_GAP: f32 = 30.0;
    /// Highlighted target-selector badge rectangle inside [`ModalKind::SelectSavImportTarget`].
    pub const TARGET_BADGE_RECT: Rect = Rect::new(282.0, 290.0, 460.0, 38.0);

    /// Constructs a modal dialog with safe default focus: destructive confirmations
    /// default to the cancel button so a held confirm key cannot discard progress.
    #[must_use]
    pub fn new(kind: ModalKind) -> Self {
        let selected = match &kind {
            ModalKind::OverwriteSave { .. } | ModalKind::TitleLoadSlot { .. } => 2,
            ModalKind::RecoverSaveSlot { .. }
            | ModalKind::ConfirmDeleteSave { .. }
            | ModalKind::ConfirmReturnToTitle
            | ModalKind::ConfirmQuit
            | ModalKind::RestartRequired { .. }
            | ModalKind::ConfirmSaveImport { .. }
            | ModalKind::SelectSavImportTarget { .. } => 1,
            ModalKind::RecoverBgResume { .. } | ModalKind::SaveTransferDone { .. } => 0,
        };
        Self {
            kind,
            selected,
            hover_button: None,
        }
    }

    /// Modal header title text.
    #[must_use]
    pub fn title(&self) -> String {
        match &self.kind {
            ModalKind::OverwriteSave { slot, .. } | ModalKind::TitleLoadSlot { slot } => {
                format!("存档槽 {slot}")
            }
            ModalKind::RecoverSaveSlot { slot } => format!("存档槽 {slot:02} 读取失败"),
            ModalKind::ConfirmDeleteSave { slot } => format!("删除存档槽 {slot}？"),
            ModalKind::RecoverBgResume { .. } => "恢复上次进度".to_owned(),
            ModalKind::ConfirmReturnToTitle => "返回标题画面？".to_owned(),
            ModalKind::ConfirmQuit => "退出游戏？".to_owned(),
            ModalKind::RestartRequired { .. } => "需要重新启动".to_owned(),
            ModalKind::ConfirmSaveImport { .. } => "导入存档确认".to_owned(),
            ModalKind::SelectSavImportTarget { .. } => "选择导入目标".to_owned(),
            ModalKind::SaveTransferDone { title, .. } => title.clone(),
        }
    }

    /// Modal body message text.
    #[must_use]
    pub fn body(&self) -> String {
        match &self.kind {
            ModalKind::OverwriteSave { .. } | ModalKind::TitleLoadSlot { .. } => {
                "该槽位已有存档。".to_owned()
            }
            ModalKind::RecoverSaveSlot { .. } => {
                "检测到上一次完好的备份。\n是否用备份替换当前存档并重新读取？".to_owned()
            }
            ModalKind::ConfirmDeleteSave { .. } => "删除后将无法恢复。".to_owned(),
            ModalKind::RecoverBgResume { .. } => {
                "检测到上次在后台意外中断，是否从中断处继续？".to_owned()
            }
            ModalKind::ConfirmReturnToTitle => "未保存的进度将会丢失。".to_owned(),
            ModalKind::ConfirmQuit => "确定要退出游戏吗？".to_owned(),
            ModalKind::ConfirmSaveImport {
                file_count,
                summary,
                ..
            } => format!("将导入 {file_count} 个文件（数字代表槽位）。\n{summary}"),
            ModalKind::SelectSavImportTarget { source_path, .. } => {
                let name = source_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("存档文件")
                    .replace(['\n', '\r', '\t', '\u{2028}', '\u{2029}'], " ");
                format!("文件：{name}\n使用 ↑/↓ 选择目标位置（导入前自动备份现有存档）")
            }
            ModalKind::RestartRequired { detail } | ModalKind::SaveTransferDone { detail, .. } => {
                detail.clone()
            }
        }
    }

    /// Labels for this modal's buttons (left to right).
    #[must_use]
    pub const fn button_labels(&self) -> &'static [&'static str] {
        match &self.kind {
            ModalKind::OverwriteSave { .. } => &["保存到此槽", "读取此存档", "取消"],
            ModalKind::TitleLoadSlot { .. } => &["读取存档", "删除存档", "取消"],
            ModalKind::RecoverSaveSlot { .. } => &["从备份恢复", "取消"],
            ModalKind::ConfirmDeleteSave { .. } => &["是", "否"],
            ModalKind::RecoverBgResume { .. } => &["继续上次进度", "回到标题"],
            ModalKind::ConfirmReturnToTitle => &["是", "否"],
            ModalKind::ConfirmQuit => &["是", "否"],
            ModalKind::RestartRequired { .. } => &["退出游戏", "保留提示"],
            ModalKind::ConfirmSaveImport {
                checksum_warning: true,
                ..
            } => &["仍要导入", "取消"],
            ModalKind::ConfirmSaveImport { .. } => &["确认导入", "取消"],
            ModalKind::SelectSavImportTarget { .. } => &["预览导入", "取消"],
            ModalKind::SaveTransferDone {
                can_restart: true, ..
            } => &["重启游戏", "稍后"],
            ModalKind::SaveTransferDone {
                can_restart: false, ..
            } => &["确定", "关闭"],
        }
    }

    /// Number of action buttons displayed by this modal (`2` or `3`).
    #[must_use]
    pub const fn button_count(&self) -> usize {
        self.button_labels().len()
    }

    /// Cycles the destination target (`0..=4`) when this modal is
    /// [`ModalKind::SelectSavImportTarget`].
    pub fn cycle_import_target(&mut self, delta: i32) {
        if let ModalKind::SelectSavImportTarget { target_index, .. } = &mut self.kind {
            let next = (*target_index as i32 + delta).rem_euclid(SAVE_IMPORT_TARGET_COUNT as i32);
            *target_index = next as usize;
        }
    }

    /// Logical bounding rectangles for `count` horizontally centered buttons along
    /// the bottom of [`Self::PANEL_RECT`].
    #[must_use]
    pub fn button_rects_for_count(count: usize) -> Vec<Rect> {
        if count == 0 {
            return Vec::new();
        }
        let total_w = count as f32 * Self::BUTTON_W + (count - 1) as f32 * Self::BUTTON_GAP;
        let left = Self::PANEL_RECT.x + (Self::PANEL_RECT.w - total_w) * 0.5;
        let top = Self::PANEL_RECT.y + Self::PANEL_RECT.h - Self::BUTTON_H - 18.0;
        (0..count)
            .map(|idx| {
                Rect::new(
                    left + idx as f32 * (Self::BUTTON_W + Self::BUTTON_GAP),
                    top,
                    Self::BUTTON_W,
                    Self::BUTTON_H,
                )
            })
            .collect()
    }

    /// Logical bounding rectangles for this modal's buttons (left to right).
    #[must_use]
    pub fn panel_rect(&self) -> Rect {
        match self.kind {
            ModalKind::ConfirmSaveImport { .. } => Rect::new(82.0, 58.0, 860.0, 460.0),
            _ => Self::PANEL_RECT,
        }
    }

    #[must_use]
    pub fn button_rects(&self) -> Vec<Rect> {
        let mut buttons = Self::button_rects_for_count(self.button_count());
        let panel = self.panel_rect();
        for rect in &mut buttons {
            rect.y = panel.y + panel.h - Self::BUTTON_H - 18.0;
        }
        buttons
    }

    /// Moves focused button selection by `delta`, wrapping across all buttons.
    pub fn move_selection(&mut self, delta: i32) {
        self.hover_button = None;
        let count = self.button_count().max(1) as i32;
        self.selected = (self.selected as i32 + delta).rem_euclid(count) as usize;
    }

    const fn decision_for_index(&self, index: usize) -> ModalDecision {
        let count = self.button_count();
        if index == 0 {
            ModalDecision::Confirm
        } else if count >= 3 && index + 1 < count {
            ModalDecision::Secondary
        } else {
            ModalDecision::Cancel
        }
    }

    /// Returns the decision corresponding to the currently focused button.
    #[must_use]
    pub const fn confirm_selected(&self) -> ModalDecision {
        self.decision_for_index(self.selected)
    }

    /// Restores a previously focused button without changing pointer hover.
    pub fn restore_focus(&mut self, selected: usize) {
        self.selected = selected.min(self.button_count().saturating_sub(1));
    }

    /// Updates button hover state from logical coordinates `(x, y)`.
    pub fn on_mouse_move(&mut self, x: f32, y: f32) {
        let rects = self.button_rects();
        self.hover_button = rects.iter().position(|r| r.contains(x, y));
        // A pointer passing over a restore, overwrite or delete button must
        // not arm it for a subsequent keyboard confirmation.
        if matches!(self.kind, ModalKind::ConfirmReturnToTitle) {
            if let Some(index) = self.hover_button {
                self.selected = index;
            }
        }
    }

    /// Handles a left mouse click at `(x, y)`.
    ///
    /// Clicking outside the panel dismisses the modal as [`ModalDecision::Cancel`].
    /// On [`ModalKind::SelectSavImportTarget`], clicking the left/right half of
    /// [`Self::TARGET_BADGE_RECT`] cycles the destination slot in place.
    pub fn on_mouse_click(&mut self, x: f32, y: f32) -> Option<ModalDecision> {
        let rects = self.button_rects();
        if let Some(idx) = rects.iter().position(|r| r.contains(x, y)) {
            self.selected = idx;
            return Some(self.decision_for_index(idx));
        }
        if matches!(self.kind, ModalKind::SelectSavImportTarget { .. })
            && Self::TARGET_BADGE_RECT.contains(x, y)
        {
            let mid = Self::TARGET_BADGE_RECT.x + Self::TARGET_BADGE_RECT.w * 0.5;
            self.cycle_import_target(if x < mid { -1 } else { 1 });
            return None;
        }
        if !self.panel_rect().contains(x, y) {
            return Some(ModalDecision::Cancel);
        }
        None
    }
}

/// Short-lived notification banner with smooth tail fade-out.
#[derive(Clone, Debug, PartialEq)]
pub struct ToastState {
    /// Banner message text.
    pub message: String,
    /// Remaining display duration in seconds.
    pub remaining_secs: f32,
    /// Initial display duration in seconds.
    pub total_secs: f32,
    /// Duration of the fade-out tail in seconds.
    pub fade_secs: f32,
}

impl ToastState {
    /// Creates a toast lasting `duration_secs` seconds.
    #[must_use]
    pub fn new(message: impl Into<String>, duration_secs: f32) -> Self {
        let total = duration_secs.max(0.0);
        Self {
            message: message.into(),
            remaining_secs: total,
            total_secs: total,
            fade_secs: 0.5_f32.min(total),
        }
    }

    /// Creates a toast specified in 60 Hz logic frames.
    #[must_use]
    pub fn from_frames(message: impl Into<String>, frames: u32) -> Self {
        Self::new(message, frames as f32 / 60.0)
    }

    /// Advances the toast timer by `dt_secs`. Returns `true` while still visible.
    pub fn tick(&mut self, dt_secs: f32) -> bool {
        self.remaining_secs = (self.remaining_secs - dt_secs.max(0.0)).max(0.0);
        !self.is_expired()
    }

    /// Advances the toast timer by one 60 Hz frame.
    pub fn tick_frame(&mut self) -> bool {
        self.tick(1.0 / 60.0)
    }

    /// Returns true once the toast has finished displaying.
    #[must_use]
    pub fn is_expired(&self) -> bool {
        self.remaining_secs <= 0.0
    }

    /// Computes normalized opacity in `0.0..=1.0`.
    #[must_use]
    pub fn alpha(&self) -> f32 {
        if self.remaining_secs <= 0.0 {
            return 0.0;
        }
        if self.fade_secs <= 0.0 || self.remaining_secs >= self.fade_secs {
            return 1.0;
        }
        (self.remaining_secs / self.fade_secs).clamp(0.0, 1.0)
    }
}

/// Tracks one-time `_bg_resume.sav` recovery probing on the title screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BgResumeState {
    /// Whether the title screen has already probed for `_bg_resume.sav`.
    pub checked: bool,
    /// Deferred deletion flag triggered once the player resumes or saves normally.
    pub pending_delete: bool,
}

impl BgResumeState {
    /// Probes `save_dir` at most once per session, returning `Some(path)` when a
    /// fresh `_bg_resume.sav` should be offered to the player.
    pub fn check_once(&mut self, save_dir: &Path) -> Option<PathBuf> {
        if self.checked {
            return None;
        }
        self.checked = true;
        should_prompt_bg_resume(save_dir)
    }
}

/// Determines whether `save_dir/_bg_resume.sav` is valid and strictly newer than
/// every formal `SaveData*.sav` file in `save_dir`.
///
/// Mirrors `GameView.gd::_maybe_offer_bg_resume_on_title`: ignores `System.sav` and
/// underscore-prefixed internal files, and suppresses recovery when any formal slot
/// save has a modification time greater than or equal to `_bg_resume.sav`.
#[must_use]
pub fn should_prompt_bg_resume(save_dir: &Path) -> Option<PathBuf> {
    let bg_path = save_dir.join(BG_RESUME_FILENAME);
    let bg_meta = fs::metadata(&bg_path).ok()?;
    if !bg_meta.is_file() || bg_meta.len() == 0 {
        return None;
    }
    let bg_mtime = bg_meta.modified().ok()?;

    if let Ok(entries) = fs::read_dir(save_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if lower.starts_with('_') || lower == "system.sav" || !lower.ends_with(".sav") {
                continue;
            }
            if !lower.starts_with("savedata") {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    if let Ok(slot_mtime) = meta.modified() {
                        if slot_mtime >= bg_mtime {
                            return None;
                        }
                    }
                }
            }
        }
    }

    Some(bg_path)
}

/// Unified state container for all host shell overlays.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayState {
    /// 5-row quick-settings panel state.
    pub quick_settings: QuickSettingsState,
    /// Dialogue backlog overlay state.
    pub backlog: BacklogState,
    /// Currently open modal dialog, if any.
    pub modal: Option<ModalState>,
    /// Currently visible toast notification, if any.
    pub toast: Option<ToastState>,
    /// Background-resume recovery probe state.
    pub bg_resume: BgResumeState,
    /// Clean-view mode (UI layers hidden for unobstructed CG viewing).
    pub clean_view: bool,
    /// Whether desktop window title displays live FPS telemetry (`F8`).
    pub show_fps_title: bool,
}

impl OverlayState {
    /// Creates default overlay state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Initializes overlay state from a loaded [`FrontendConfig`] using desktop mode.
    #[must_use]
    pub fn from_config(cfg: &FrontendConfig, resolved_idle_throttle: bool) -> Self {
        Self::from_config_for_mode(cfg, resolved_idle_throttle, false)
    }

    /// Initializes overlay state from a loaded [`FrontendConfig`] for the given `touch_mode`.
    #[must_use]
    pub fn from_config_for_mode(
        cfg: &FrontendConfig,
        resolved_idle_throttle: bool,
        touch_mode: bool,
    ) -> Self {
        Self {
            quick_settings: QuickSettingsState::from_config_for_mode(
                cfg,
                resolved_idle_throttle,
                touch_mode,
            ),
            backlog: BacklogState::new(),
            modal: None,
            toast: None,
            bg_resume: BgResumeState::default(),
            clean_view: false,
            show_fps_title: cfg.show_fps_title,
        }
    }

    /// Returns true if any modal, quick-settings, or backlog overlay is open and must
    /// intercept game input.
    #[must_use]
    pub fn any_blocking_overlay(&self) -> bool {
        self.modal.is_some() || self.quick_settings.open || self.backlog.open
    }

    /// Builds an [`EscapeContext`] from current overlay flags and runtime flags.
    #[must_use]
    pub fn escape_context(
        &self,
        in_submenu: bool,
        save_ui_active: bool,
        at_title: bool,
    ) -> EscapeContext {
        EscapeContext {
            modal_open: self.modal.is_some(),
            quick_settings_open: self.quick_settings.open,
            backlog_open: self.backlog.open,
            clean_view: self.clean_view,
            in_submenu,
            save_ui_active,
            at_title,
        }
    }

    /// Builds an [`crate::quick_dock::AndroidBackContext`] from current overlay flags.
    #[must_use]
    pub fn android_back_context(&self) -> crate::quick_dock::AndroidBackContext {
        crate::quick_dock::AndroidBackContext {
            modal_open: self.modal.is_some(),
            quick_settings_open: self.quick_settings.open,
            backlog_open: self.backlog.open,
            clean_view: self.clean_view,
        }
    }

    /// Builds a [`WheelContext`] from current overlay flags and runtime flags.
    #[must_use]
    pub fn wheel_context(
        &self,
        choices_active: bool,
        save_ui_active: bool,
        message_active: bool,
    ) -> WheelContext {
        WheelContext {
            modal_open: self.modal.is_some(),
            quick_settings_open: self.quick_settings.open,
            backlog_open: self.backlog.open,
            clean_view: self.clean_view && !self.backlog.open,
            choices_active,
            save_ui_active,
            message_active,
        }
    }

    /// Displays a toast notification replacing any active toast.
    pub fn show_toast(&mut self, message: impl Into<String>, duration_secs: f32) {
        self.toast = Some(ToastState::new(message, duration_secs));
    }

    /// Advances time-based overlay animations.
    pub fn tick(&mut self, dt_secs: f32) {
        if self.backlog.open && self.modal.is_none() && !self.quick_settings.open {
            self.backlog.tick(dt_secs);
        }
        if let Some(toast) = self.toast.as_mut() {
            if !toast.tick(dt_secs) {
                self.toast = None;
            }
        }
    }

    /// Toggles clean-view mode and returns the new state.
    pub fn toggle_clean_view(&mut self) -> bool {
        self.clean_view = !self.clean_view;
        self.clean_view
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wolf_shell_ui_{label}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_file_with_mtime(path: &Path, data: &[u8], epoch_secs: u64) {
        let mut f = File::create(path).expect("create test file");
        f.write_all(data).expect("write test data");
        f.flush().expect("flush");
        f.set_modified(UNIX_EPOCH + Duration::from_secs(epoch_secs))
            .expect("set mtime");
    }

    #[test]
    fn quick_settings_navigates_and_mutates_all_six_rows() {
        let mut qs = QuickSettingsState::default();
        qs.open();
        assert_eq!(qs.cursor, 0);

        // Row 0: Eye-care cycles Off -> WarmPaper -> Night -> Off.
        assert_eq!(
            qs.step_current(1),
            Some(QuickSettingsChange::EyeCare(EyeCarePreset::WarmPaper))
        );
        assert_eq!(
            qs.step_current(1),
            Some(QuickSettingsChange::EyeCare(EyeCarePreset::Night))
        );
        assert_eq!(
            qs.step_current(1),
            Some(QuickSettingsChange::EyeCare(EyeCarePreset::Off))
        );

        // Row 1: Scale mode defaults to FitNearest and cycles FitNearest -> FitLinear -> Integer -> FitNearest.
        qs.move_cursor(1);
        assert_eq!(qs.cursor, 1);
        assert_eq!(qs.scale_mode, ScalePreset::FitNearest);
        assert_eq!(
            qs.step_current(1),
            Some(QuickSettingsChange::ScaleMode(ScalePreset::FitLinear))
        );
        assert_eq!(
            qs.step_current(1),
            Some(QuickSettingsChange::ScaleMode(ScalePreset::Integer))
        );
        assert_eq!(
            qs.step_current(1),
            Some(QuickSettingsChange::ScaleMode(ScalePreset::FitNearest))
        );

        // Row 2: Daily auto-save slot steps 1..=20 and 0 (None).
        qs.move_cursor(1);
        assert_eq!(qs.cursor, 2);
        assert_eq!(
            qs.step_current(-1),
            Some(QuickSettingsChange::AutoSaveSlot(None))
        );
        assert_eq!(qs.step_current(-1), None);
        assert_eq!(
            qs.activate_current(),
            Some(QuickSettingsChange::AutoSaveSlot(Some(1)))
        );
        assert_eq!(
            qs.step_current(1),
            Some(QuickSettingsChange::AutoSaveSlot(Some(2)))
        );

        // Row 3: Remember window toggles.
        qs.move_cursor(1);
        assert_eq!(qs.cursor, 3);
        assert_eq!(
            qs.step_current(1),
            Some(QuickSettingsChange::RememberWindow(false))
        );

        // Row 4: Idle throttle toggles.
        qs.move_cursor(1);
        assert_eq!(qs.cursor, 4);
        assert_eq!(
            qs.step_current(1),
            Some(QuickSettingsChange::IdleThrottle(true))
        );

        // Row 5: FpsCap (default single 60 Hz tier queues a toast and stays 60).
        qs.move_cursor(1);
        assert_eq!(qs.cursor, 5);
        assert_eq!(qs.row_kind(qs.cursor), Some(QuickSettingsRow::FpsCap));
        assert_eq!(qs.step_current(1), None);
        assert!(qs.take_pending_toast().is_some());

        // Cursor wraps around 6 rows.
        qs.move_cursor(1);
        assert_eq!(qs.cursor, 0);
        qs.move_cursor(-1);
        assert_eq!(qs.cursor, 5);

        // Mouse hit-testing: click row 0 segment 2 (Night), then close button.
        let r0 = QuickSettingsState::control_rect(0);
        let click = qs.on_mouse_click(r0.x + r0.w * 0.85, r0.y + r0.h * 0.5);
        assert_eq!(
            click,
            QuickSettingsClick::Changed(QuickSettingsChange::EyeCare(EyeCarePreset::Night))
        );

        let close = QuickSettingsState::CLOSE_RECT;
        qs.on_mouse_move(close.x + 10.0, close.y + 10.0);
        assert!(qs.hover_close);
        assert_eq!(
            qs.on_mouse_click(close.x + 10.0, close.y + 10.0),
            QuickSettingsClick::Closed
        );
        assert!(!qs.open);
    }

    #[test]
    fn quick_settings_auto_save_slot_steps_and_wraps_1_through_20() {
        let mut qs = QuickSettingsState::default();
        qs.open();
        qs.cursor = QuickSettingsRow::AutoSaveSlot.row_index();
        assert_eq!(qs.auto_save_slot, Some(1));

        // Stepping up walks through 2..=20 and clamps cleanly at 20.
        for expected in 2..=AUTO_SAVE_SLOT_MAX {
            assert_eq!(
                qs.step_current(1),
                Some(QuickSettingsChange::AutoSaveSlot(Some(expected)))
            );
        }
        assert_eq!(qs.auto_save_slot, Some(20));
        assert_eq!(qs.step_current(1), None);

        // Enter/Space wraps 20 -> None -> 1.
        assert_eq!(
            qs.activate_current(),
            Some(QuickSettingsChange::AutoSaveSlot(None))
        );
        assert_eq!(
            qs.activate_current(),
            Some(QuickSettingsChange::AutoSaveSlot(Some(1)))
        );

        // Clicking right arrow advances across 4 -> 5 and stops at 20.
        qs.auto_save_slot = Some(4);
        let ctrl = QuickSettingsState::control_rect(QuickSettingsRow::AutoSaveSlot.row_index());
        let right_x = ctrl.x + ctrl.w - 10.0;
        let left_x = ctrl.x + 10.0;
        let mid_y = ctrl.y + ctrl.h * 0.5;
        assert_eq!(
            qs.on_mouse_click(right_x, mid_y),
            QuickSettingsClick::Changed(QuickSettingsChange::AutoSaveSlot(Some(5)))
        );
        qs.auto_save_slot = Some(19);
        assert_eq!(
            qs.on_mouse_click(right_x, mid_y),
            QuickSettingsClick::Changed(QuickSettingsChange::AutoSaveSlot(Some(20)))
        );
        assert_eq!(
            qs.on_mouse_click(right_x, mid_y),
            QuickSettingsClick::Ignored
        );
        assert_eq!(
            qs.on_mouse_click(left_x, mid_y),
            QuickSettingsClick::Changed(QuickSettingsChange::AutoSaveSlot(Some(19)))
        );
    }

    #[test]
    fn quick_settings_row_3_switches_between_remember_window_and_touch_dock() {
        // Desktop mode (`touch_mode = false`): row 3 is RememberWindow and never touches dock_visible.
        let mut desktop_cfg = FrontendConfig {
            remember_window: true,
            dock_visible: true,
            ..FrontendConfig::default()
        };
        let mut desktop_qs = QuickSettingsState::from_config_for_mode(&desktop_cfg, false, false);
        desktop_qs.open();
        assert_eq!(
            desktop_qs.row_kind(3),
            Some(QuickSettingsRow::RememberWindow)
        );
        assert_eq!(QuickSettingsRow::RememberWindow.label(), "记住窗口位置");
        assert_eq!(
            QuickSettingsRow::RememberWindow.segment_labels(),
            &["记住", "不记住"]
        );

        desktop_qs.cursor = 3;
        assert_eq!(
            desktop_qs.step_current(1),
            Some(QuickSettingsChange::RememberWindow(false))
        );
        assert!(!desktop_qs.remember_window);
        assert!(desktop_qs.dock_visible);
        desktop_qs.apply_to_config(&mut desktop_cfg);
        assert!(!desktop_cfg.remember_window);
        assert!(desktop_cfg.dock_visible);

        // Touch mode (`touch_mode = true`): row 3 is TouchDock (`自动淡出` / `隐藏`) and never touches remember_window.
        let mut touch_cfg = FrontendConfig {
            remember_window: false,
            dock_visible: true,
            ..FrontendConfig::default()
        };
        let mut touch_qs = QuickSettingsState::from_config_for_mode(&touch_cfg, true, true);
        touch_qs.open();
        assert_eq!(touch_qs.row_kind(3), Some(QuickSettingsRow::TouchDock));
        assert_eq!(QuickSettingsRow::TouchDock.label(), "快捷悬浮条");
        assert_eq!(
            QuickSettingsRow::TouchDock.segment_labels(),
            &["自动淡出", "隐藏"]
        );

        // Mouse click on segment 1 ("隐藏") sets dock_visible = false.
        let ctrl3 = QuickSettingsState::control_rect(3);
        assert_eq!(
            touch_qs.on_mouse_click(ctrl3.x + ctrl3.w * 0.75, ctrl3.y + ctrl3.h * 0.5),
            QuickSettingsClick::Changed(QuickSettingsChange::TouchDock(false))
        );
        assert!(!touch_qs.dock_visible);
        assert!(!touch_qs.remember_window);
        // Clicking the already-active segment is a no-op.
        assert_eq!(
            touch_qs.on_mouse_click(ctrl3.x + ctrl3.w * 0.75, ctrl3.y + ctrl3.h * 0.5),
            QuickSettingsClick::Ignored
        );
        touch_qs.apply_to_config(&mut touch_cfg);
        assert!(!touch_cfg.dock_visible);
        assert!(!touch_cfg.remember_window);

        // Keyboard activate toggles back to segment 0 ("自动淡出") -> dock_visible = true.
        touch_qs.cursor = 3;
        assert_eq!(
            touch_qs.activate_current(),
            Some(QuickSettingsChange::TouchDock(true))
        );
        assert!(touch_qs.dock_visible);
        touch_qs.apply_to_config(&mut touch_cfg);
        assert!(touch_cfg.dock_visible);
        assert!(!touch_cfg.remember_window);
    }

    #[test]
    fn backlog_opens_at_bottom_and_scrolls_clamped() {
        let history: Vec<String> = (0..30).map(|i| format!("line {i}")).collect();
        let mut bl = BacklogState::new();
        bl.visible_rows = 10;
        bl.open_with(&history);

        assert!(bl.open);
        assert_eq!(bl.visible_range(), 20..30);
        assert_eq!(bl.visible_entries().first().unwrap(), "line 20");
        assert_eq!(bl.visible_entries().last().unwrap(), "line 29");

        bl.page_up();
        assert_eq!(bl.visible_range(), 10..20);

        bl.scroll_wheel(2); // 2 notches up = -6 lines
        assert_eq!(bl.visible_range(), 4..14);

        bl.page_up(); // clamps to 0
        assert_eq!(bl.visible_range(), 0..10);

        bl.scroll_to_bottom();
        assert_eq!(bl.visible_range(), 20..30);

        bl.close();
        assert!(!bl.open);
    }

    #[test]
    fn backlog_close_clears_entries_and_releases_capacity() {
        let history: Vec<String> = (0..BacklogState::MAX_ENTRIES)
            .map(|i| format!("dialogue line {i}"))
            .collect();
        let mut bl = BacklogState::new();
        bl.open_with(&history);
        assert!(bl.open);
        assert_eq!(bl.entries.len(), BacklogState::MAX_ENTRIES);
        assert!(bl.entries.capacity() >= BacklogState::MAX_ENTRIES);

        bl.close();
        assert!(!bl.open);
        assert!(bl.entries.is_empty());
        assert_eq!(bl.entries.capacity(), 0);
    }

    #[test]
    fn overwrite_save_modal_has_three_buttons_safe_default_and_hit_testing() {
        let mut modal = ModalState::new(ModalKind::OverwriteSave {
            slot: 2,
            label: "Day 5".to_owned(),
        });
        assert_eq!(modal.title(), "存档槽 2");
        assert_eq!(modal.body(), "该槽位已有存档。");
        assert_eq!(modal.button_labels(), &["保存到此槽", "读取此存档", "取消"]);
        assert_eq!(modal.button_count(), 3);
        assert_eq!(modal.selected, 2);
        assert_eq!(modal.confirm_selected(), ModalDecision::Cancel);

        // Right wraps 2 -> 0 -> 1 -> 2; left wraps 2 -> 1 -> 0 -> 2.
        modal.move_selection(1);
        assert_eq!(modal.selected, 0);
        assert_eq!(modal.confirm_selected(), ModalDecision::Confirm);
        modal.move_selection(1);
        assert_eq!(modal.selected, 1);
        assert_eq!(modal.confirm_selected(), ModalDecision::Secondary);
        modal.move_selection(1);
        assert_eq!(modal.selected, 2);
        assert_eq!(modal.confirm_selected(), ModalDecision::Cancel);
        modal.move_selection(-1);
        assert_eq!(modal.selected, 1);
        assert_eq!(modal.confirm_selected(), ModalDecision::Secondary);

        let rects = modal.button_rects();
        assert_eq!(rects.len(), 3);
        // Three buttons are horizontally centered inside PANEL_RECT.
        let left_margin = rects[0].x - ModalState::PANEL_RECT.x;
        let right_margin =
            (ModalState::PANEL_RECT.x + ModalState::PANEL_RECT.w) - (rects[2].x + rects[2].w);
        assert!((left_margin - right_margin).abs() < 1e-3);
        assert!((rects[1].x - (rects[0].x + rects[0].w) - ModalState::BUTTON_GAP).abs() < 1e-3);
        assert!((rects[2].x - (rects[1].x + rects[1].w) - ModalState::BUTTON_GAP).abs() < 1e-3);

        for (idx, expected) in [
            (0usize, ModalDecision::Confirm),
            (1usize, ModalDecision::Secondary),
            (2usize, ModalDecision::Cancel),
        ] {
            let cx = rects[idx].x + rects[idx].w * 0.5;
            let cy = rects[idx].y + rects[idx].h * 0.5;
            modal.on_mouse_move(cx, cy);
            assert_eq!(modal.hover_button, Some(idx));
            assert_eq!(modal.on_mouse_click(cx, cy), Some(expected));
            assert_eq!(modal.selected, idx);
        }

        // Hovering neutral panel area clears hover_button; clicking outside dismisses as Cancel.
        modal.on_mouse_move(
            ModalState::PANEL_RECT.x + 10.0,
            ModalState::PANEL_RECT.y + 10.0,
        );
        assert_eq!(modal.hover_button, None);
        assert_eq!(modal.on_mouse_click(5.0, 5.0), Some(ModalDecision::Cancel));
    }

    #[test]
    fn title_load_slot_and_confirm_delete_modals_have_safe_defaults() {
        let mut load_modal = ModalState::new(ModalKind::TitleLoadSlot { slot: 1 });
        assert_eq!(load_modal.title(), "存档槽 1");
        assert_eq!(load_modal.body(), "该槽位已有存档。");
        assert_eq!(
            load_modal.button_labels(),
            &["读取存档", "删除存档", "取消"]
        );
        assert_eq!(load_modal.button_count(), 3);
        assert_eq!(load_modal.selected, 2);
        assert_eq!(load_modal.confirm_selected(), ModalDecision::Cancel);

        load_modal.move_selection(1);
        assert_eq!(load_modal.confirm_selected(), ModalDecision::Confirm);
        load_modal.move_selection(1);
        assert_eq!(load_modal.confirm_selected(), ModalDecision::Secondary);
        load_modal.move_selection(1);
        assert_eq!(load_modal.confirm_selected(), ModalDecision::Cancel);

        let delete_modal = ModalState::new(ModalKind::ConfirmDeleteSave { slot: 1 });
        assert_eq!(delete_modal.title(), "删除存档槽 1？");
        assert_eq!(delete_modal.body(), "删除后将无法恢复。");
        assert_eq!(delete_modal.button_labels(), &["是", "否"]);
        assert_eq!(delete_modal.button_count(), 2);
        assert_eq!(delete_modal.selected, 1);
        assert_eq!(delete_modal.confirm_selected(), ModalDecision::Cancel);
    }

    #[test]
    fn return_to_title_quit_and_import_modals_use_safe_default_focus_and_copy() {
        let mut ret = ModalState::new(ModalKind::ConfirmReturnToTitle);
        assert_eq!(ret.title(), "返回标题画面？");
        assert_eq!(ret.body(), "未保存的进度将会丢失。");
        assert_eq!(ret.button_labels(), &["是", "否"]);
        assert_eq!(ret.button_count(), 2);
        assert_eq!(ret.selected, 1);
        assert_eq!(ret.confirm_selected(), ModalDecision::Cancel);
        ret.move_selection(1);
        assert_eq!(ret.selected, 0);
        assert_eq!(ret.confirm_selected(), ModalDecision::Confirm);
        let ret_rects = ret.button_rects();
        assert_eq!(ret_rects.len(), 2);
        assert_eq!(
            ret.on_mouse_click(ret_rects[0].x + 5.0, ret_rects[0].y + 5.0),
            Some(ModalDecision::Confirm)
        );
        assert_eq!(
            ret.on_mouse_click(ret_rects[1].x + 5.0, ret_rects[1].y + 5.0),
            Some(ModalDecision::Cancel)
        );

        let quit = ModalState::new(ModalKind::ConfirmQuit);
        assert_eq!(quit.title(), "退出游戏？");
        assert_eq!(quit.body(), "确定要退出游戏吗？");
        assert_eq!(quit.button_labels(), &["是", "否"]);
        assert_eq!(quit.selected, 1);
        assert_eq!(quit.confirm_selected(), ModalDecision::Cancel);

        let import_zip = ModalState::new(ModalKind::ConfirmSaveImport {
            source_path: PathBuf::from("saves.zip"),
            file_count: 2,
            checksum_warning: false,
            summary: "新增：01\n备份：../Save-backup-*".to_owned(),
        });
        assert_eq!(import_zip.selected, 1);
        assert_eq!(import_zip.confirm_selected(), ModalDecision::Cancel);

        let import_sav = ModalState::new(ModalKind::SelectSavImportTarget {
            source_path: PathBuf::from("SaveData01.sav"),
            target_index: 1,
        });
        assert_eq!(import_sav.selected, 1);
        assert_eq!(import_sav.confirm_selected(), ModalDecision::Cancel);

        let resume = ModalState::new(ModalKind::RecoverBgResume {
            path: PathBuf::from("_bg_resume.sav"),
        });
        assert_eq!(resume.selected, 0);
        assert_eq!(resume.confirm_selected(), ModalDecision::Confirm);

        let done = ModalState::new(ModalKind::SaveTransferDone {
            title: "导入完成".to_owned(),
            detail: "完成".to_owned(),
            can_restart: true,
        });
        assert_eq!(done.selected, 0);
        assert_eq!(done.confirm_selected(), ModalDecision::Confirm);
    }

    #[test]
    fn modal_touch_focus_restores_without_clearing_hover() {
        let mut modal = ModalState::new(ModalKind::ConfirmReturnToTitle);
        let yes = modal.button_rects()[0];
        modal.on_mouse_move(yes.x + 1.0, yes.y + 1.0);
        assert_eq!(modal.selected, 0);
        assert_eq!(modal.hover_button, Some(0));

        modal.restore_focus(1);
        assert_eq!(modal.selected, 1);
        assert_eq!(modal.hover_button, Some(0));
        assert_eq!(modal.confirm_selected(), ModalDecision::Cancel);
    }

    #[test]
    fn toast_fades_and_expires() {
        let mut overlay = OverlayState::new();
        overlay.show_toast("已自动保存到存档槽 1", 1.0);
        assert_eq!(overlay.toast.as_ref().unwrap().alpha(), 1.0);

        overlay.tick(0.75);
        let alpha = overlay.toast.as_ref().unwrap().alpha();
        assert!(
            alpha > 0.4 && alpha < 0.6,
            "expected ~0.5 fade alpha, got {alpha}"
        );

        overlay.tick(0.30);
        assert!(overlay.toast.is_none());
    }

    #[test]
    fn bg_resume_prompts_only_when_newer_than_all_savedata_files() {
        let dir = unique_temp_dir("bg_resume");
        assert_eq!(should_prompt_bg_resume(&dir), None);

        let bg = dir.join(BG_RESUME_FILENAME);
        let slot1 = dir.join("SaveData01.sav");
        let system = dir.join("System.sav");

        // _bg_resume.sav newer than SaveData01.sav (System.sav newer is ignored).
        write_file_with_mtime(&slot1, b"slot1", 1_700_000_100);
        write_file_with_mtime(&bg, b"resume", 1_700_000_200);
        write_file_with_mtime(&system, b"sys", 1_700_000_500);
        assert_eq!(should_prompt_bg_resume(&dir), Some(bg.clone()));

        // Once SaveData01.sav is at least as new as _bg_resume.sav, suppress prompt.
        write_file_with_mtime(&slot1, b"slot1-newer", 1_700_000_200);
        assert_eq!(should_prompt_bg_resume(&dir), None);

        write_file_with_mtime(&slot1, b"slot1-newest", 1_700_000_300);
        assert_eq!(should_prompt_bg_resume(&dir), None);

        // BgResumeState::check_once only returns Some once.
        write_file_with_mtime(&bg, b"resume-newer", 1_700_000_400);
        let mut state = BgResumeState::default();
        assert_eq!(state.check_once(&dir), Some(bg));
        assert_eq!(state.check_once(&dir), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_notice_return_and_transfer_rects_align_with_right_column_without_overlap() {
        assert_eq!(SAVE_NOTICE_RECT, Rect::new(716.0, 96.0, 276.0, 216.0));
        assert_eq!(SAVE_RETURN_RECT, Rect::new(892.0, 330.0, 90.0, 70.0));
        assert_eq!(SAVE_IMPORT_RECT, Rect::new(800.0, 330.0, 90.0, 70.0));
        assert_eq!(SAVE_EXPORT_RECT, Rect::new(898.0, 330.0, 90.0, 70.0));
        assert_eq!(SAVE_NOTICE_LINES.len(), 6);
        assert_eq!(SAVE_NOTICE_LINES[0], "烦请注意：");
        assert_eq!(SAVE_NOTICE_LINES[5], "重新保存至合适位置。");

        const {
            // Notice panel sits above all three right-column action buttons.
            assert!(SAVE_NOTICE_RECT.y + SAVE_NOTICE_RECT.h < SAVE_RETURN_RECT.y);
            assert!(SAVE_NOTICE_RECT.y + SAVE_NOTICE_RECT.h < SAVE_IMPORT_RECT.y);
            assert!(SAVE_NOTICE_RECT.y + SAVE_NOTICE_RECT.h < SAVE_EXPORT_RECT.y);
            // Title transfer buttons sit side-by-side: Import on the left, Export on the right.
            assert!(SAVE_IMPORT_RECT.x + SAVE_IMPORT_RECT.w < SAVE_EXPORT_RECT.x);
            assert!(SAVE_EXPORT_RECT.x + SAVE_EXPORT_RECT.w <= 1024.0);
            assert!(SAVE_RETURN_RECT.x + SAVE_RETURN_RECT.w <= 1024.0);
        }

        // Hit-test notice panel.
        assert!(SAVE_NOTICE_RECT.contains(716.0, 96.0));
        assert!(SAVE_NOTICE_RECT.contains(850.0, 200.0));
        assert!(!SAVE_NOTICE_RECT.contains(715.0, 200.0));
        assert!(!SAVE_NOTICE_RECT.contains(716.0 + 276.0, 200.0));

        // Hit-test in-game return button.
        assert!(SAVE_RETURN_RECT.contains(930.0, 365.0));
        assert!(!SAVE_RETURN_RECT.contains(891.0, 365.0));
        assert!(!SAVE_RETURN_RECT.contains(982.0, 365.0));

        // Hit-test title left (Import) and right (Export) buttons with clear separation.
        assert!(SAVE_IMPORT_RECT.contains(845.0, 365.0));
        assert!(!SAVE_EXPORT_RECT.contains(845.0, 365.0));
        assert!(SAVE_EXPORT_RECT.contains(943.0, 365.0));
        assert!(!SAVE_IMPORT_RECT.contains(943.0, 365.0));
        // 8 px gap between left and right buttons hits neither.
        assert!(!SAVE_IMPORT_RECT.contains(894.0, 365.0));
        assert!(!SAVE_EXPORT_RECT.contains(894.0, 365.0));
    }

    #[test]
    fn select_sav_import_target_cycles_and_modal_button_labels_match_variants() {
        let confirm_zip = ModalState::new(ModalKind::ConfirmSaveImport {
            source_path: PathBuf::from("saves.zip"),
            file_count: 3,
            checksum_warning: false,
            summary: "新增：01\n备份：../Save-backup-*".to_owned(),
        });
        assert_eq!(confirm_zip.title(), "导入存档确认");
        assert!(confirm_zip.body().contains("3"));
        assert!(confirm_zip.body().contains("Save-backup-*"));
        assert_eq!(confirm_zip.button_labels(), &["确认导入", "取消"]);

        let mut select = ModalState::new(ModalKind::SelectSavImportTarget {
            source_path: PathBuf::from("SaveData02.sav"),
            target_index: 1,
        });
        assert_eq!(select.title(), "选择导入目标");
        assert_eq!(select.button_labels(), &["预览导入", "取消"]);
        assert_eq!(save_import_target_label(0), "系统设置 (System.sav)");
        assert_eq!(save_import_target_label(1), "存档槽 01 (SaveData01.sav)");
        assert_eq!(save_import_target_label(4), "存档槽 04 (SaveData04.sav)");

        select.cycle_import_target(-1);
        assert!(matches!(
            select.kind,
            ModalKind::SelectSavImportTarget {
                target_index: 0,
                ..
            }
        ));
        select.cycle_import_target(-1);
        assert!(matches!(
            select.kind,
            ModalKind::SelectSavImportTarget {
                target_index: 4,
                ..
            }
        ));
        select.cycle_import_target(1);
        assert!(matches!(
            select.kind,
            ModalKind::SelectSavImportTarget {
                target_index: 0,
                ..
            }
        ));

        // Clicking right/left half of TARGET_BADGE_RECT cycles without dismissing modal.
        let badge = ModalState::TARGET_BADGE_RECT;
        assert_eq!(
            select.on_mouse_click(badge.x + badge.w * 0.75, badge.y + 10.0),
            None
        );
        assert!(matches!(
            select.kind,
            ModalKind::SelectSavImportTarget {
                target_index: 1,
                ..
            }
        ));
        assert_eq!(
            select.on_mouse_click(badge.x + badge.w * 0.25, badge.y + 10.0),
            None
        );
        assert!(matches!(
            select.kind,
            ModalKind::SelectSavImportTarget {
                target_index: 0,
                ..
            }
        ));

        let done_restart = ModalState::new(ModalKind::SaveTransferDone {
            title: "导入完成".to_owned(),
            detail: "已导入 2 个存档".to_owned(),
            can_restart: true,
        });
        assert_eq!(done_restart.title(), "导入完成");
        assert_eq!(done_restart.body(), "已导入 2 个存档");
        assert_eq!(done_restart.button_labels(), &["重启游戏", "稍后"]);

        let done_export = ModalState::new(ModalKind::SaveTransferDone {
            title: "导出完成".to_owned(),
            detail: "已导出".to_owned(),
            can_restart: false,
        });
        assert_eq!(done_export.button_labels(), &["确定", "关闭"]);
    }

    #[test]
    fn overlay_context_helpers_route_root_title_vs_load_grid() {
        use crate::input::{route_escape, EscapeAction};
        use crate::quick_dock::{
            is_root_title_menu, route_android_back_with_title, AndroidBackOutcome,
        };

        let overlay = OverlayState::new();
        // Root title menu: `Game::in_submenu()` is true due to the 3-row title choices,
        // so desktop Escape opens QuickSettings and Android Back opens ConfirmQuit.
        assert_eq!(
            route_escape(overlay.escape_context(true, false, true)),
            EscapeAction::OpenQuickSettings
        );
        assert_eq!(
            route_android_back_with_title(
                overlay.android_back_context(),
                is_root_title_menu(true, false, false),
            ),
            AndroidBackOutcome::ConfirmQuit
        );

        // Title load-game grid (CE131): both desktop Escape and Android Back forward Cancel.
        assert_eq!(
            route_escape(overlay.escape_context(true, true, true)),
            EscapeAction::ForwardCancelToGame
        );
        assert_eq!(
            route_android_back_with_title(
                overlay.android_back_context(),
                is_root_title_menu(true, true, false),
            ),
            AndroidBackOutcome::ForwardCancelToGame
        );
    }
}

#[cfg(test)]
mod fps_cap_ui_tests {
    use super::*;
    use wolf_render::LOGICAL_H;

    #[test]
    fn fps_cap_row_6_layout_has_no_overlap_and_stays_in_panel() {
        assert_eq!(QuickSettingsRow::COUNT, 6);
        assert_eq!(QuickSettingsRow::FpsCap.label(), "帧率上限");
        assert_eq!(QuickSettingsRow::FpsCap.segment_count(), 0);
        for touch_mode in [false, true] {
            assert_eq!(
                QuickSettingsRow::from_index_for_mode(5, touch_mode),
                Some(QuickSettingsRow::FpsCap)
            );
            assert_eq!(QuickSettingsRow::from_index_for_mode(6, touch_mode), None);
        }
        assert_eq!(QuickSettingsRow::FpsCap.row_index(), 5);

        let panel = QuickSettingsState::PANEL_RECT;
        assert!(panel.y + panel.h <= LOGICAL_H as f32);
        let footer_divider_y = panel.y + panel.h - 46.0;
        for row in 0..QuickSettingsRow::COUNT {
            let r = QuickSettingsState::row_rect(row);
            let c = QuickSettingsState::control_rect(row);
            assert!(r.y >= panel.y);
            assert!(r.y + r.h <= panel.y + panel.h);
            assert!(
                r.y + r.h < footer_divider_y,
                "row {row} overlaps footer divider"
            );
            assert!(c.x >= r.x && c.x + c.w <= r.x + r.w);
            assert!(c.y >= r.y && c.y + c.h <= r.y + r.h);
            // Hit test maps the row center and control center to this exact row only.
            assert_eq!(
                QuickSettingsState::row_at(r.x + r.w * 0.5, r.y + r.h * 0.5),
                Some(row)
            );
            assert_eq!(
                QuickSettingsState::row_at(c.x + c.w * 0.5, c.y + c.h * 0.5),
                Some(row)
            );
            if row + 1 < QuickSettingsRow::COUNT {
                let next = QuickSettingsState::row_rect(row + 1);
                assert!(r.y + r.h <= next.y, "rows {row} and {} overlap", row + 1);
                let next_c = QuickSettingsState::control_rect(row + 1);
                assert!(c.y + c.h <= next_c.y);
            }
        }
    }

    #[test]
    fn fps_cap_cycles_tiers_and_shows_hint_on_60hz_only_screen() {
        let mut qs = QuickSettingsState::default();
        qs.open();
        qs.set_fps_cap_state(vec![60, 90, 120], 120);
        assert_eq!(qs.fps_cap_display_label(), "120 FPS");
        assert_eq!(qs.row_kind(5), Some(QuickSettingsRow::FpsCap));
        qs.cursor = 5;
        assert_eq!(qs.step_current(1), Some(QuickSettingsChange::FpsCap(60)));
        assert_eq!(qs.fps_cap, 60);
        assert_eq!(qs.fps_cap_display_label(), "60 FPS");
        assert_eq!(qs.step_current(1), Some(QuickSettingsChange::FpsCap(90)));
        assert_eq!(
            qs.activate_current(),
            Some(QuickSettingsChange::FpsCap(120))
        );
        assert_eq!(qs.step_current(-1), Some(QuickSettingsChange::FpsCap(90)));

        // Mouse click anywhere inside the FpsCap control cycles +1.
        let ctrl = QuickSettingsState::control_rect(5);
        assert_eq!(
            qs.on_mouse_click(ctrl.x + ctrl.w * 0.5, ctrl.y + ctrl.h * 0.5),
            QuickSettingsClick::Changed(QuickSettingsChange::FpsCap(120))
        );
        assert!(qs.open);

        // iOS tiers never include 90.
        qs.set_fps_cap_state(vec![60, 80, 120], 60);
        assert_eq!(qs.step_current(1), Some(QuickSettingsChange::FpsCap(80)));
        assert_eq!(qs.step_current(1), Some(QuickSettingsChange::FpsCap(120)));
        assert_eq!(qs.step_current(1), Some(QuickSettingsChange::FpsCap(60)));

        // 60 Hz-only screen: does not switch, shows hint toast via mouse and keyboard.
        qs.set_fps_cap_state(vec![60], 60);
        assert_eq!(qs.fps_cap_display_label(), "60 FPS（屏幕上限）");
        assert_eq!(
            qs.on_mouse_click(ctrl.x + ctrl.w * 0.5, ctrl.y + ctrl.h * 0.5),
            QuickSettingsClick::Ignored
        );
        assert_eq!(qs.fps_cap, 60);
        assert_eq!(
            qs.take_pending_toast().as_deref(),
            Some("当前屏幕仅支持 60 Hz")
        );
        assert_eq!(qs.take_pending_toast(), None);
        assert_eq!(qs.step_current(1), None);
        assert!(qs.take_pending_toast().is_some());
        assert_eq!(qs.activate_current(), None);
        assert!(qs.take_pending_toast().is_some());
    }
}
