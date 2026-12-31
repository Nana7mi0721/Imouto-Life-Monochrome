//! Pure 2D SDF and text geometry builder for Pass 4 native-DPI shell overlays
//! and Pass 1 logical in-game vector HUD widgets.
//!
//! All hit-test geometry comes directly from [`crate::ui_state`] (`1024x576`
//! logical space) and is mapped through [`ViewportTransform`] into native
//! physical swapchain pixels so rendered panels, row highlights, segmented
//! controls, modal buttons, and scissor rectangles align pixel-for-pixel with
//! mouse hit-testing at any window size or DPI scale.

use wolf_game::{Game, Message};
use wolf_render::{
    fit_scale, integer_scale, FitScaler, ScaleMode, Scaler, SdfBatch, SdfPrimitive, TextAlign,
    TextItem, LINE_HEIGHT_FACTOR, LOGICAL_H, LOGICAL_W, MAX_SIZE_PX, MIN_SIZE_PX,
};

use crate::config::FrontendConfig;
use crate::ui_state::{
    save_import_target_label, BacklogState, ModalKind, ModalState, OverlayState, QuickSettingsRow,
    QuickSettingsState, Rect, ToastState, SAVE_EXPORT_RECT, SAVE_IMPORT_RECT, SAVE_NOTICE_LINES,
    SAVE_NOTICE_RECT, SAVE_RETURN_RECT,
};

/// Backlog panel bounding rectangle in `1024x576` logical coordinates.
pub const BACKLOG_PANEL_RECT: Rect = Rect::new(84.0, 40.0, 856.0, 496.0);
pub use crate::ui_state::BACKLOG_CONTENT_RECT;
/// Backlog header close button rectangle in `1024x576` logical coordinates.
pub const BACKLOG_CLOSE_RECT: Rect = Rect::new(856.0, 50.0, 68.0, 28.0);
/// Backlog vertical scrollbar track rectangle in `1024x576` logical coordinates.
pub const BACKLOG_SCROLL_TRACK_RECT: Rect = Rect::new(922.0, 96.0, 6.0, 396.0);
/// Minimum horizontal gap between clipped backlog text/content and the scrollbar track.
const BACKLOG_SCROLLBAR_GAP: f32 = 6.0;
/// Default Toast pill Y coordinate in `1024x576` logical coordinates (when bottom inset is 0).
const TOAST_BASE_Y: f32 = 524.0;
/// Minimum top margin when a huge bottom safe-area inset pushes Toast upward.
const TOAST_MIN_Y: f32 = 16.0;
/// Minimum gap retained below Toast above the bottom edge.
const TOAST_BOTTOM_SAFE_GAP: f32 = 16.0;
/// Toast pill height in logical pixels.
const TOAST_PILL_H: f32 = 36.0;
/// Minimum Toast pill width in logical pixels.
const TOAST_MIN_W: f32 = 220.0;
/// Maximum Toast pill width in logical pixels.
const TOAST_MAX_W: f32 = 760.0;

/// Subtle full-surface backdrop scrim for blocking overlays.
const INK_SCRIM: [f32; 4] = [0.00, 0.00, 0.00, 0.62];
/// Primary dark-slate rounded panel background.
const INK_PANEL_BG: [f32; 4] = [0.09, 0.10, 0.12, 0.96];
/// Secondary control / button resting background.
const INK_SURFACE_ALT: [f32; 4] = [0.14, 0.15, 0.18, 0.96];
/// Selected row highlight pill fill.
const INK_ROW_SELECTED: [f32; 4] = [0.82, 0.84, 0.88, 0.12];
/// Hovered (non-focused) row highlight pill fill.
const INK_ROW_HOVER: [f32; 4] = [0.82, 0.84, 0.88, 0.06];
/// Hovered button / segment background.
const INK_CTRL_HOVER_BG: [f32; 4] = [0.26, 0.27, 0.32, 0.98];
/// Active segment / focused primary button fill.
const INK_CTRL_ACTIVE_BG: [f32; 4] = [0.92, 0.93, 0.96, 0.98];
/// Primary panel and active control border.
const INK_BORDER_MAIN: [f32; 4] = [0.82, 0.84, 0.88, 0.95];
/// Subtle divider and inactive control border.
const INK_BORDER_SUB: [f32; 4] = [0.42, 0.44, 0.50, 0.85];
/// Highlighted border for focused rows and hovered buttons.
const INK_BORDER_FOCUS: [f32; 4] = [0.95, 0.96, 0.99, 0.72];
/// Thin internal horizontal divider fill.
const INK_DIVIDER: [f32; 4] = [0.82, 0.84, 0.88, 0.22];
/// Backlog scrollbar track fill.
const INK_SCROLL_TRACK: [f32; 4] = [1.00, 1.00, 1.00, 0.10];
/// Backlog scrollbar thumb fill.
const INK_SCROLL_THUMB: [f32; 4] = [0.82, 0.84, 0.88, 0.72];
/// Backlog per-entry leading accent bar.
const INK_ENTRY_BAR: [f32; 4] = [0.82, 0.84, 0.88, 0.50];
/// Backlog alternating entry subtle tint.
const INK_ENTRY_TINT: [f32; 4] = [1.00, 1.00, 1.00, 0.03];
/// Floating toast banner background base colour.
const INK_TOAST_BG: [f32; 4] = [0.09, 0.10, 0.12, 0.92];
/// Save-grid right-hand notice panel fill.
const INK_SAVE_NOTICE_BG: [f32; 4] = [0.07, 0.07, 0.09, 0.88];
/// Save-grid right-hand notice panel border.
const INK_SAVE_NOTICE_BORDER: [f32; 4] = [0.78, 0.80, 0.84, 0.90];
/// Save-grid sharp-corner action button resting fill.
const INK_SAVE_BTN_BG: [f32; 4] = [0.09, 0.09, 0.11, 0.94];
/// Save-grid sharp-corner action button resting border.
const INK_SAVE_BTN_BORDER: [f32; 4] = [0.82, 0.82, 0.86, 0.95];
/// Save-grid sharp-corner action button hovered fill.
const INK_SAVE_BTN_HOVER_BG: [f32; 4] = [0.16, 0.16, 0.20, 0.96];
/// Save-grid sharp-corner action button hovered border.
const INK_SAVE_BTN_HOVER_BORDER: [f32; 4] = [0.95, 0.95, 0.98, 1.0];
/// Modal panel fill.
const INK_MODAL_BG: [f32; 4] = [0.09, 0.09, 0.11, 0.97];
/// Modal panel border.
const INK_MODAL_BORDER: [f32; 4] = [0.82, 0.82, 0.86, 0.95];
/// Modal button focused fill.
const INK_MODAL_BTN_FOCUS_BG: [f32; 4] = [0.26, 0.26, 0.30, 0.98];
/// Modal button focused border.
const INK_MODAL_BTN_FOCUS_BORDER: [f32; 4] = [0.95, 0.95, 0.98, 1.0];
/// Modal button hovered (non-focused) fill.
const INK_MODAL_BTN_HOVER_BG: [f32; 4] = [0.18, 0.18, 0.22, 0.98];
/// Modal button hovered (non-focused) border.
const INK_MODAL_BTN_HOVER_BORDER: [f32; 4] = [0.78, 0.78, 0.84, 1.0];
/// Modal button resting fill.
const INK_MODAL_BTN_IDLE_BG: [f32; 4] = [0.14, 0.14, 0.16, 0.98];
/// Modal button resting border.
const INK_MODAL_BTN_IDLE_BORDER: [f32; 4] = [0.52, 0.52, 0.58, 1.0];
/// Touch ripple ring stroke colour base.
const INK_RIPPLE: [f32; 4] = [0.94, 0.95, 0.98, 0.78];
/// Logical AP gauge empty track fill (`#646464` matching `v0.1.5`).
const INK_AP_TRACK: [f32; 4] = [100.0 / 255.0, 100.0 / 255.0, 100.0 / 255.0, 1.0];
/// Logical AP gauge solid white frame and active fill.
const INK_AP_FILL: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
/// Logical AP gauge subtle segment divider.
const INK_AP_DIVIDER: [f32; 4] = [0.14, 0.14, 0.16, 0.55];

/// Primary light ink for overlay labels.
const TEXT_PRIMARY: [u8; 3] = [242, 243, 247];
/// Muted secondary ink for hints and range indicators.
const TEXT_MUTED: [u8; 3] = [174, 176, 188];
/// High-contrast dark ink drawn on bright active pills.
const TEXT_ACTIVE_DARK: [u8; 3] = [23, 24, 28];
/// Notice panel text colour (`0.95` luminance).
const TEXT_SAVE_NOTICE: [u8; 3] = [242, 242, 242];
/// Save-grid button label colour.
const TEXT_SAVE_BTN: [u8; 3] = [245, 245, 250];
/// Modal title and button label colour (`[0.95, 0.95, 0.98]`).
const TEXT_MODAL_PRIMARY: [u8; 3] = [242, 242, 250];
/// Modal multi-line body text colour.
const TEXT_MODAL_BODY_MULTI: [u8; 3] = [209, 209, 224];
/// Modal single-line body text colour (`[0.72, 0.72, 0.78]`).
const TEXT_MODAL_BODY_SINGLE: [u8; 3] = [184, 184, 199];
/// Solid black outline colour for outlined overlay labels.
const TEXT_OUTLINE_BLACK: [u8; 3] = [0, 0, 0];

/// Affine transform mapping `1024x576` logical coordinates into native HiDPI
/// physical swapchain pixels for Pass 4 overlays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportTransform {
    /// Physical swapchain surface size `[width, height]`.
    pub surface_size: [u32; 2],
    /// Top-left origin `[x, y]` of the blitted `1024x576` game frame in physical pixels.
    pub offset: [f32; 2],
    /// Uniform logical-to-physical scale factor.
    pub scale: f32,
}

impl ViewportTransform {
    /// Constructs a transform with explicit surface dimensions, origin offset, and scale.
    #[must_use]
    pub const fn new(surface_size: [u32; 2], offset: [f32; 2], scale: f32) -> Self {
        Self {
            surface_size,
            offset,
            scale,
        }
    }

    /// 1:1 identity transform over the `1024x576` logical canvas.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            surface_size: [LOGICAL_W, LOGICAL_H],
            offset: [0.0, 0.0],
            scale: 1.0,
        }
    }

    /// Builds a transform matching an integer [`Scaler`].
    #[must_use]
    pub fn from_scaler(surface_size: [u32; 2], scaler: Scaler) -> Self {
        Self {
            surface_size,
            offset: [scaler.offset[0] as f32, scaler.offset[1] as f32],
            scale: scaler.scale.max(1) as f32,
        }
    }

    /// Builds a transform matching a fractional [`FitScaler`].
    #[must_use]
    pub fn from_fit_scaler(surface_size: [u32; 2], scaler: FitScaler) -> Self {
        Self {
            surface_size,
            offset: scaler.offset,
            scale: scaler.scale.max(f32::EPSILON),
        }
    }

    /// Computes the transform for `surface_size` under `mode`, matching `wolf-render`'s blit.
    #[must_use]
    pub fn from_surface_and_mode(surface_size: [u32; 2], mode: ScaleMode) -> Self {
        let [w, h] = surface_size;
        if mode.is_fit() {
            Self::from_fit_scaler(surface_size, fit_scale(w, h))
        } else {
            Self::from_scaler(surface_size, integer_scale(w, h))
        }
    }

    // Invert this transform only for blocking panels. Game and 12xxx save-grid
    // hit tests must stay in the original logical space.
    #[must_use]
    pub fn for_blocking_overlay(self, overlay: &OverlayState, insets: [f32; 4]) -> Self {
        use crate::quick_dock::{safe_area_insets_logical, visible_insets};
        let panel = if let Some(modal) = &overlay.modal {
            modal.panel_rect()
        } else if overlay.quick_settings.open {
            QuickSettingsState::PANEL_RECT
        } else if overlay.backlog.open {
            BACKLOG_PANEL_RECT
        } else {
            return self;
        };
        let crop = safe_area_insets_logical(Default::default(), self);
        let [left, top, right, bottom] = visible_insets(insets, crop);
        let right = LOGICAL_W as f32 - right;
        let bottom = LOGICAL_H as f32 - bottom;
        let scale = ((right - left) / panel.w)
            .min((bottom - top) / panel.h)
            .min(1.0);
        let place = |origin: f32, extent: f32, min: f32, max: f32| {
            let centered = origin + extent * (1.0 - scale) * 0.5;
            centered.clamp(min, (max - extent * scale).max(min)) - origin * scale
        };
        Self {
            offset: self.map_pt(
                place(panel.x, panel.w, left, right),
                place(panel.y, panel.h, top, bottom),
            ),
            scale: self.scale * scale,
            ..self
        }
    }

    /// Full physical swapchain rectangle `[0, 0, width, height]`.
    #[must_use]
    pub fn surface_rect(&self) -> [f32; 4] {
        [
            0.0,
            0.0,
            self.surface_size[0] as f32,
            self.surface_size[1] as f32,
        ]
    }

    /// Maps a logical `(x, y)` point into physical swapchain pixels.
    #[must_use]
    pub fn map_pt(&self, x: f32, y: f32) -> [f32; 2] {
        [
            self.offset[0] + x * self.scale,
            self.offset[1] + y * self.scale,
        ]
    }

    /// Scales a logical length into physical swapchain pixels.
    #[must_use]
    pub fn map_len(&self, len: f32) -> f32 {
        len * self.scale
    }

    /// Maps a logical [`Rect`] into a physical `[x, y, w, h]` rectangle.
    #[must_use]
    pub fn map_rect(&self, rect: Rect) -> [f32; 4] {
        [
            self.offset[0] + rect.x * self.scale,
            self.offset[1] + rect.y * self.scale,
            rect.w * self.scale,
            rect.h * self.scale,
        ]
    }

    /// Maps a logical [`Rect`] to an integer scissor `[x, y, w, h]` clamped within `surface_size`.
    ///
    /// Guarantees `x + w <= surface_size[0]` and `y + h <= surface_size[1]`; returns
    /// `[0, 0, 0, 0]` when the mapped rectangle is empty or lies entirely outside the surface.
    #[must_use]
    pub fn map_clip_u32(&self, rect: Rect) -> [u32; 4] {
        let [x, y, w, h] = self.map_rect(rect);
        let sw = self.surface_size[0] as f32;
        let sh = self.surface_size[1] as f32;
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite())
            || w <= 0.0
            || h <= 0.0
            || self.surface_size[0] == 0
            || self.surface_size[1] == 0
        {
            return [0, 0, 0, 0];
        }
        let x0 = x.floor().clamp(0.0, sw) as u32;
        let y0 = y.floor().clamp(0.0, sh) as u32;
        let x1 = (x + w).ceil().clamp(0.0, sw) as u32;
        let y1 = (y + h).ceil().clamp(0.0, sh) as u32;
        let cw = x1.saturating_sub(x0);
        let ch = y1.saturating_sub(y0);
        if cw == 0 || ch == 0 {
            [0, 0, 0, 0]
        } else {
            [x0, y0, cw, ch]
        }
    }

    fn stroke_px(&self, logical_px: f32) -> f32 {
        self.map_len(logical_px).max(1.0)
    }

    fn font_px(&self, logical_px: f32) -> f32 {
        self.map_len(logical_px).clamp(MIN_SIZE_PX, MAX_SIZE_PX)
    }

    fn outline_px(&self, logical_px: f32) -> u8 {
        (self.map_len(logical_px).round() as u8).max(1)
    }
}

/// One Z-ordered Pass 4 overlay layer whose SDF batches render behind its own text items.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiOverlayLayer {
    /// SDF vector batches (unclipped and scissor-clipped) in draw order.
    pub sdf_batches: Vec<SdfBatch>,
    /// Native physical-pixel text items drawn directly above `sdf_batches`.
    pub text_items: Vec<TextItem>,
}

impl UiOverlayLayer {
    /// Returns `true` when neither SDF batches nor text items were emitted in this layer.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sdf_batches.is_empty() && self.text_items.is_empty()
    }
}

/// Complete Pass 4 native-DPI shell overlay submission for one frame.
///
/// Separates Pass 4 into four ordered layers so higher layers never suffer
/// text-over-SDF Z-inversion against lower layers:
/// 0. `chrome_layer`: non-blocking save-grid notice panel and right-column buttons
///    (dimmed cleanly beneath any modal scrim).
/// 1. `base_layer`: blocking panels (modal, quick settings, backlog).
/// 2. `floating_layer`: transient floating chrome (Toast, QuickDock).
/// 3. `top_layer`: topmost pointer feedback (touch ripple, gamepad virtual reticle).
///
/// The flat `sdf_batches` / `text_items` fields stay populated for callers and tests
/// that inspect or append to them directly (e.g. `quick_dock::append_quick_dock_sdf`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiOverlayFrame {
    /// Flattened SDF batches (compatibility view).
    pub sdf_batches: Vec<SdfBatch>,
    /// Flattened text items (compatibility view).
    pub text_items: Vec<TextItem>,
    /// Layer 0: non-blocking save-grid chrome rendered beneath blocking modal scrims.
    pub chrome_layer: UiOverlayLayer,
    /// Layer 1: blocking panels (modal, quick settings, backlog).
    pub base_layer: UiOverlayLayer,
    /// Layer 2: floating Toast and QuickDock overlay elements.
    pub floating_layer: UiOverlayLayer,
    /// Layer 3: topmost touch ripple and gamepad virtual reticle.
    pub top_layer: UiOverlayLayer,
    tracked_sdf_count: usize,
    tracked_text_count: usize,
}

impl UiOverlayFrame {
    /// Returns `true` when neither SDF batches nor text items were emitted in any layer.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sdf_batches.is_empty()
            && self.text_items.is_empty()
            && self.chrome_layer.is_empty()
            && self.base_layer.is_empty()
            && self.floating_layer.is_empty()
            && self.top_layer.is_empty()
    }

    /// Absorbs any items pushed directly to `sdf_batches`/`text_items` by external
    /// builders (such as `quick_dock::append_quick_dock_sdf`) into `floating_layer`.
    pub fn absorb_untracked_into_floating(&mut self) {
        if self.sdf_batches.len() > self.tracked_sdf_count {
            self.floating_layer
                .sdf_batches
                .extend_from_slice(&self.sdf_batches[self.tracked_sdf_count..]);
            self.tracked_sdf_count = self.sdf_batches.len();
        }
        if self.text_items.len() > self.tracked_text_count {
            self.floating_layer
                .text_items
                .extend_from_slice(&self.text_items[self.tracked_text_count..]);
            self.tracked_text_count = self.text_items.len();
        }
    }

    /// Appends an SDF batch to Layer 0 (non-blocking save-grid chrome beneath modals).
    pub fn push_chrome_sdf(&mut self, batch: SdfBatch) {
        self.absorb_untracked_into_floating();
        self.chrome_layer.sdf_batches.push(batch.clone());
        self.sdf_batches.push(batch);
        self.tracked_sdf_count = self.sdf_batches.len();
    }

    /// Appends a text item to Layer 0 (non-blocking save-grid chrome beneath modals).
    pub fn push_chrome_text(&mut self, item: TextItem) {
        self.absorb_untracked_into_floating();
        self.chrome_layer.text_items.push(item.clone());
        self.text_items.push(item);
        self.tracked_text_count = self.text_items.len();
    }

    /// Appends an SDF batch to Layer 1 (blocking panel).
    pub fn push_base_sdf(&mut self, batch: SdfBatch) {
        self.absorb_untracked_into_floating();
        self.base_layer.sdf_batches.push(batch.clone());
        self.sdf_batches.push(batch);
        self.tracked_sdf_count = self.sdf_batches.len();
    }

    /// Appends a text item to Layer 1 (blocking panel).
    pub fn push_base_text(&mut self, item: TextItem) {
        self.absorb_untracked_into_floating();
        self.base_layer.text_items.push(item.clone());
        self.text_items.push(item);
        self.tracked_text_count = self.text_items.len();
    }

    /// Appends an SDF batch to Layer 2 (floating Toast / QuickDock).
    pub fn push_floating_sdf(&mut self, batch: SdfBatch) {
        self.absorb_untracked_into_floating();
        self.floating_layer.sdf_batches.push(batch.clone());
        self.sdf_batches.push(batch);
        self.tracked_sdf_count = self.sdf_batches.len();
    }

    /// Appends a text item to Layer 2 (floating Toast / QuickDock).
    pub fn push_floating_text(&mut self, item: TextItem) {
        self.absorb_untracked_into_floating();
        self.floating_layer.text_items.push(item.clone());
        self.text_items.push(item);
        self.tracked_text_count = self.text_items.len();
    }

    /// Appends an SDF batch to Layer 3 (topmost touch ripple / gamepad reticle).
    pub fn push_top_sdf(&mut self, batch: SdfBatch) {
        self.absorb_untracked_into_floating();
        self.top_layer.sdf_batches.push(batch.clone());
        self.sdf_batches.push(batch);
        self.tracked_sdf_count = self.sdf_batches.len();
    }

    /// Appends a text item to Layer 3 (topmost overlay).
    pub fn push_top_text(&mut self, item: TextItem) {
        self.absorb_untracked_into_floating();
        self.top_layer.text_items.push(item.clone());
        self.text_items.push(item);
        self.tracked_text_count = self.text_items.len();
    }

    /// Returns the ordered non-empty Pass 4 layers (`chrome -> base -> floating -> top`),
    /// folding any directly appended flat items into `floating`.
    #[must_use]
    pub fn ordered_layers(&self) -> Vec<UiOverlayLayer> {
        let mut floating = self.floating_layer.clone();
        if self.sdf_batches.len() > self.tracked_sdf_count {
            floating
                .sdf_batches
                .extend_from_slice(&self.sdf_batches[self.tracked_sdf_count..]);
        }
        if self.text_items.len() > self.tracked_text_count {
            floating
                .text_items
                .extend_from_slice(&self.text_items[self.tracked_text_count..]);
        }

        let mut layers = Vec::with_capacity(4);
        if !self.chrome_layer.is_empty() {
            layers.push(self.chrome_layer.clone());
        }
        if !self.base_layer.is_empty() {
            layers.push(self.base_layer.clone());
        }
        if !floating.is_empty() {
            layers.push(floating);
        }
        if !self.top_layer.is_empty() {
            layers.push(self.top_layer.clone());
        }
        layers
    }

    /// Submits this frame's ordered Pass 4 layers to `renderer` using
    /// [`wolf_render::Renderer::set_ui_overlay_layers`] (or clears Pass 4 if empty).
    pub fn submit_to_renderer(&self, renderer: &mut wolf_render::Renderer) {
        let layers = self.ordered_layers();
        if layers.is_empty() {
            renderer.clear_ui_overlay();
            return;
        }
        let slices: Vec<(&[SdfBatch], &[TextItem])> = layers
            .iter()
            .map(|layer| (layer.sdf_batches.as_slice(), layer.text_items.as_slice()))
            .collect();
        renderer.set_ui_overlay_layers(&slices);
    }
}

/// Runtime chrome visibility context for non-blocking `12xxx` save-grid chrome.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChromeContext {
    /// True while the runtime is on the title screen.
    pub on_title: bool,
    /// True while the `12xxx` save-grid (CE131) is open.
    pub save_grid_open: bool,
    /// True while the open save-grid is in load mode (`CSelf600 == 1`).
    pub save_grid_loading: bool,
    /// True while a dialog, menu, or other secondary screen owns the input.
    pub in_submenu: bool,
    /// True when clean-view mode (`H` / middle-click) is active.
    pub clean_view: bool,
    /// True when the pointer is hovering over [`SAVE_RETURN_RECT`].
    pub save_return_hovered: bool,
    /// True when Pass 1 has rendered `Picture/endbutton.png` at [`SAVE_RETURN_RECT`].
    pub save_return_textured: bool,
    /// True when the pointer is hovering over [`SAVE_EXPORT_RECT`].
    pub save_export_hovered: bool,
    /// True when the pointer is hovering over [`SAVE_IMPORT_RECT`].
    pub save_import_hovered: bool,
}

/// Builds Pass 4 native-HiDPI shell overlay SDF batches and text items without
/// in-game chrome widgets (backwards-compatible entry point).
///
/// Blocking overlays follow `route_escape` precedence (`modal > quick_settings > backlog`)
/// so Pass 4's single text-over-SDF draw order never bleeds lower-layer text through a
/// higher modal card. Non-blocking `toast` and `touch_ripple` layers compose on top.
///
/// Returns an empty [`UiOverlayFrame`] when nothing is visible so steady gameplay incurs
/// zero GPU overlay overhead.
#[must_use]
pub fn build_ui_overlay(
    overlay: &OverlayState,
    config: &FrontendConfig,
    history: &[Message],
    idle_throttle_effective: bool,
    viewport: ViewportTransform,
    touch_ripple: Option<([f32; 2], f32)>,
) -> UiOverlayFrame {
    build_ui_overlay_with_chrome(
        overlay,
        config,
        history,
        idle_throttle_effective,
        viewport,
        touch_ripple,
        ChromeContext {
            on_title: true,
            ..ChromeContext::default()
        },
    )
}

/// Builds Pass 4 native-HiDPI shell overlay SDF batches and text items including
/// non-blocking `12xxx` save-grid chrome.
#[must_use]
pub fn build_ui_overlay_with_chrome(
    overlay: &OverlayState,
    config: &FrontendConfig,
    history: &[Message],
    idle_throttle_effective: bool,
    viewport: ViewportTransform,
    touch_ripple: Option<([f32; 2], f32)>,
    chrome: ChromeContext,
) -> UiOverlayFrame {
    build_ui_overlay_with_insets(
        overlay,
        config,
        history,
        idle_throttle_effective,
        viewport,
        touch_ripple,
        chrome,
        [0.0; 4],
    )
}

/// Builds Pass 4 native-HiDPI shell overlay SDF batches and text items including
/// non-blocking `12xxx` save-grid chrome and logical safe-area insets
/// (`[left, top, right, bottom]`).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn build_ui_overlay_with_insets(
    overlay: &OverlayState,
    config: &FrontendConfig,
    history: &[Message],
    idle_throttle_effective: bool,
    viewport: ViewportTransform,
    touch_ripple: Option<([f32; 2], f32)>,
    chrome: ChromeContext,
    safe_area_insets_logical: [f32; 4],
) -> UiOverlayFrame {
    let mut frame = UiOverlayFrame::default();

    // Non-blocking save-grid chrome renders in `chrome_layer` behind modal scrims;
    // hidden in clean-view or while QuickSettings / Backlog replaces the viewport.
    if !chrome.clean_view
        && chrome.save_grid_open
        && !overlay.quick_settings.open
        && !overlay.backlog.open
    {
        build_save_grid_chrome(
            chrome.on_title,
            chrome.save_export_hovered,
            chrome.save_import_hovered,
            chrome.save_return_hovered,
            chrome.save_return_textured,
            viewport,
            &mut frame,
        );
    }

    let panel_viewport = viewport.for_blocking_overlay(overlay, safe_area_insets_logical);
    // Blocking overlays (at most one active layer rendered, highest precedence wins).
    if let Some(modal) = overlay.modal.as_ref() {
        build_modal(modal, panel_viewport, &mut frame);
    } else if overlay.quick_settings.open {
        build_quick_settings(
            &overlay.quick_settings,
            config,
            idle_throttle_effective,
            panel_viewport,
            &mut frame,
        );
    } else if overlay.backlog.open {
        build_backlog(&overlay.backlog, history, panel_viewport, &mut frame);
    }

    // Non-blocking transient overlays.
    if let Some(toast) = overlay.toast.as_ref() {
        if toast.alpha() > 0.0 && !toast.message.is_empty() {
            build_toast(toast, viewport, safe_area_insets_logical, &mut frame);
        }
    }

    if let Some((logical_pos, progress)) = touch_ripple {
        build_touch_ripple(logical_pos, progress, viewport, &mut frame);
    }

    frame
}

/// Builds Pass 1 logical-canvas (`1024x576`) vector HUD widgets.
///
/// When `clean_view` is `false` and `ap` is `Some((cur, max))` with `max > 0`, emits a
/// compact rounded action-point gauge aligned with `Game::hud_action_bar_rect()`
/// (background track + filled bar + segment dividers). Returns an empty vector when
/// `clean_view` is `true` or `ap` is absent / invalid.
#[must_use]
pub fn build_logical_hud(ap: Option<(i32, i32)>, clean_view: bool) -> Vec<SdfBatch> {
    if clean_view {
        return Vec::new();
    }
    let Some((cur, max)) = ap else {
        return Vec::new();
    };
    if max <= 0 {
        return Vec::new();
    }

    let clamped = cur.clamp(0, max);
    let ratio = clamped as f32 / max as f32;
    let bar = Game::hud_action_bar_rect();
    let inner_x = bar[0] + 1.0;
    let inner_y = bar[1] + 1.0;
    let inner_w = (bar[2] - 2.0).max(0.0);
    let inner_h = (bar[3] - 2.0).max(0.0);

    let mut prims = Vec::with_capacity(2 + max.min(20) as usize);
    // Outer rounded track with 1 px white frame and #646464 empty interior.
    prims.push(SdfPrimitive::rounded_rect(
        bar,
        2.0,
        INK_AP_TRACK,
        1.0,
        INK_AP_FILL,
    ));

    // Active filled portion.
    if ratio > 0.0 && inner_w > 0.0 && inner_h > 0.0 {
        let fill_w = (inner_w * ratio).min(inner_w);
        prims.push(SdfPrimitive::rounded_rect(
            [inner_x, inner_y, fill_w, inner_h],
            1.0,
            INK_AP_FILL,
            0.0,
            [0.0; 4],
        ));
    }

    // Discrete segment dividers when each segment is wide enough to stay readable.
    if max > 1 && inner_w / max as f32 >= 6.0 {
        for seg in 1..max {
            let div_x = inner_x + inner_w * (seg as f32 / max as f32) - 0.5;
            prims.push(SdfPrimitive::rounded_rect(
                [div_x, inner_y, 1.0, inner_h],
                0.0,
                INK_AP_DIVIDER,
                0.0,
                [0.0; 4],
            ));
        }
    }

    vec![SdfBatch::new(prims)]
}

fn build_quick_settings(
    qs: &QuickSettingsState,
    config: &FrontendConfig,
    idle_throttle_effective: bool,
    viewport: ViewportTransform,
    frame: &mut UiOverlayFrame,
) {
    let panel = QuickSettingsState::PANEL_RECT;
    let close = QuickSettingsState::CLOSE_RECT;
    let mut prims = Vec::with_capacity(48);

    // Full-surface dim backdrop.
    prims.push(SdfPrimitive::rounded_rect(
        viewport.surface_rect(),
        0.0,
        INK_SCRIM,
        0.0,
        [0.0; 4],
    ));

    // Main rounded panel matching QuickSettingsState::PANEL_RECT.
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(panel),
        viewport.map_len(10.0),
        INK_PANEL_BG,
        viewport.stroke_px(1.5),
        INK_BORDER_MAIN,
    ));

    // Header title and close button.
    let mut texts = Vec::with_capacity(20);
    let title_rect = Rect::new(panel.x + 24.0, panel.y + 12.0, 360.0, 34.0);
    texts.push(centered_text(
        "快捷设置",
        title_rect,
        21.0,
        TextAlign::Left,
        TEXT_PRIMARY,
        700,
        1.0,
        viewport,
    ));

    let close_fill = if qs.hover_close {
        INK_CTRL_HOVER_BG
    } else {
        INK_SURFACE_ALT
    };
    let close_border = if qs.hover_close {
        INK_BORDER_FOCUS
    } else {
        INK_BORDER_SUB
    };
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(close),
        viewport.map_len(6.0),
        close_fill,
        viewport.stroke_px(1.0),
        close_border,
    ));
    texts.push(centered_text(
        "关闭",
        close,
        15.0,
        TextAlign::Center,
        TEXT_PRIMARY,
        700,
        1.0,
        viewport,
    ));

    // Header divider.
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(Rect::new(
            panel.x + 18.0,
            panel.y + 52.0,
            panel.w - 36.0,
            1.0,
        )),
        0.0,
        INK_DIVIDER,
        0.0,
        [0.0; 4],
    ));

    // Six setting rows aligned with QuickSettingsState::row_rect / control_rect.
    for row_idx in 0..QuickSettingsRow::COUNT {
        let Some(row_kind) = qs.row_kind(row_idx) else {
            continue;
        };
        let row_rect = QuickSettingsState::row_rect(row_idx);
        let ctrl_rect = QuickSettingsState::control_rect(row_idx);
        let is_selected = qs.cursor == row_idx;
        let is_hovered = qs.hover_row == Some(row_idx);

        if is_selected || is_hovered {
            let fill = if is_selected {
                INK_ROW_SELECTED
            } else {
                INK_ROW_HOVER
            };
            let (bw, bc) = if is_selected {
                (viewport.stroke_px(1.0), INK_BORDER_FOCUS)
            } else {
                (0.0, [0.0; 4])
            };
            prims.push(SdfPrimitive::rounded_rect(
                viewport.map_rect(row_rect),
                viewport.map_len(6.0),
                fill,
                bw,
                bc,
            ));
        }

        // Left-aligned row label.
        let label_rect = Rect::new(
            row_rect.x + 10.0,
            row_rect.y,
            (ctrl_rect.x - row_rect.x - 18.0).max(40.0),
            row_rect.h,
        );
        texts.push(centered_text(
            row_kind.label(),
            label_rect,
            17.0,
            TextAlign::Left,
            TEXT_PRIMARY,
            700,
            1.0,
            viewport,
        ));

        // Right-aligned interactive control matching QuickSettingsState hit-testing.
        match row_kind {
            QuickSettingsRow::AutoSaveSlot => {
                build_auto_save_stepper(
                    ctrl_rect,
                    config.auto_save_slot,
                    is_selected,
                    viewport,
                    &mut prims,
                    &mut texts,
                );
            }
            QuickSettingsRow::EyeCare => {
                build_segmented_control(
                    ctrl_rect,
                    row_kind.segment_labels(),
                    config.eye_care.as_index(),
                    if is_hovered { qs.hover_segment } else { None },
                    viewport,
                    &mut prims,
                    &mut texts,
                );
            }
            QuickSettingsRow::ScaleMode => {
                build_segmented_control(
                    ctrl_rect,
                    row_kind.segment_labels(),
                    config.scale_mode.as_index(),
                    if is_hovered { qs.hover_segment } else { None },
                    viewport,
                    &mut prims,
                    &mut texts,
                );
            }
            QuickSettingsRow::RememberWindow => {
                build_segmented_control(
                    ctrl_rect,
                    row_kind.segment_labels(),
                    usize::from(!config.remember_window),
                    if is_hovered { qs.hover_segment } else { None },
                    viewport,
                    &mut prims,
                    &mut texts,
                );
            }
            QuickSettingsRow::TouchDock => {
                build_segmented_control(
                    ctrl_rect,
                    row_kind.segment_labels(),
                    usize::from(!config.dock_visible),
                    if is_hovered { qs.hover_segment } else { None },
                    viewport,
                    &mut prims,
                    &mut texts,
                );
            }
            QuickSettingsRow::IdleThrottle => {
                build_segmented_control(
                    ctrl_rect,
                    row_kind.segment_labels(),
                    usize::from(!idle_throttle_effective),
                    if is_hovered { qs.hover_segment } else { None },
                    viewport,
                    &mut prims,
                    &mut texts,
                );
            }
            QuickSettingsRow::FpsCap => {
                let only_limit = qs.fps_cap_only_screen_limit();
                let fill = if !only_limit && is_hovered {
                    INK_CTRL_HOVER_BG
                } else {
                    INK_SURFACE_ALT
                };
                let border = if is_selected {
                    INK_BORDER_FOCUS
                } else {
                    INK_BORDER_SUB
                };
                prims.push(SdfPrimitive::rounded_rect(
                    viewport.map_rect(ctrl_rect),
                    viewport.map_len(6.0),
                    fill,
                    viewport.stroke_px(1.0),
                    border,
                ));
                texts.push(centered_text(
                    qs.fps_cap_display_label(),
                    ctrl_rect,
                    16.0,
                    TextAlign::Center,
                    if only_limit { TEXT_MUTED } else { TEXT_PRIMARY },
                    600,
                    1.0,
                    viewport,
                ));
            }
        }
    }

    // Footer divider and navigation hint.
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(Rect::new(
            panel.x + 18.0,
            panel.y + panel.h - 46.0,
            panel.w - 36.0,
            1.0,
        )),
        0.0,
        INK_DIVIDER,
        0.0,
        [0.0; 4],
    ));
    let hint_rect = Rect::new(
        panel.x + 16.0,
        panel.y + panel.h - 38.0,
        panel.w - 32.0,
        26.0,
    );
    texts.push(centered_text(
        "↑↓ 选择  ←→/Enter 切换  Esc 关闭",
        hint_rect,
        14.0,
        TextAlign::Center,
        TEXT_MUTED,
        400,
        1.0,
        viewport,
    ));

    frame.push_base_sdf(SdfBatch::new(prims));
    for item in texts {
        frame.push_base_text(item);
    }
}

fn build_segmented_control(
    ctrl_rect: Rect,
    labels: &[&str],
    active_idx: usize,
    hover_idx: Option<usize>,
    viewport: ViewportTransform,
    prims: &mut Vec<SdfPrimitive>,
    texts: &mut Vec<TextItem>,
) {
    let count = labels.len();
    if count == 0 {
        return;
    }
    let seg_w = ctrl_rect.w / count as f32;
    for (idx, label) in labels.iter().enumerate() {
        let seg_rect = Rect::new(
            ctrl_rect.x + idx as f32 * seg_w,
            ctrl_rect.y,
            seg_w,
            ctrl_rect.h,
        );
        let active = idx == active_idx;
        let hovered = hover_idx == Some(idx);

        let (fill, border_w, border_col, text_col, weight) = if active {
            (
                INK_CTRL_ACTIVE_BG,
                viewport.stroke_px(1.5),
                INK_BORDER_MAIN,
                TEXT_ACTIVE_DARK,
                700,
            )
        } else if hovered {
            (
                INK_CTRL_HOVER_BG,
                viewport.stroke_px(1.0),
                INK_BORDER_FOCUS,
                TEXT_PRIMARY,
                700,
            )
        } else {
            (
                INK_SURFACE_ALT,
                viewport.stroke_px(1.0),
                INK_BORDER_SUB,
                TEXT_PRIMARY,
                400,
            )
        };

        prims.push(SdfPrimitive::rounded_rect(
            viewport.map_rect(seg_rect),
            viewport.map_len(5.0),
            fill,
            border_w,
            border_col,
        ));
        texts.push(centered_text(
            *label,
            seg_rect,
            15.0,
            TextAlign::Center,
            text_col,
            weight,
            1.0,
            viewport,
        ));
    }
}

fn build_auto_save_stepper(
    ctrl_rect: Rect,
    slot: Option<u32>,
    is_selected: bool,
    viewport: ViewportTransform,
    prims: &mut Vec<SdfPrimitive>,
    texts: &mut Vec<TextItem>,
) {
    let arrow_w = QuickSettingsState::STEPPER_ARROW_WIDTH;
    let border_col = if is_selected {
        INK_BORDER_FOCUS
    } else {
        INK_BORDER_SUB
    };

    // Outer stepper pill.
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(ctrl_rect),
        viewport.map_len(5.0),
        INK_SURFACE_ALT,
        viewport.stroke_px(1.0),
        border_col,
    ));

    // Left / right arrow dividers matching QuickSettingsState::STEPPER_ARROW_WIDTH.
    let left_rect = Rect::new(ctrl_rect.x, ctrl_rect.y, arrow_w, ctrl_rect.h);
    let right_rect = Rect::new(
        ctrl_rect.x + ctrl_rect.w - arrow_w,
        ctrl_rect.y,
        arrow_w,
        ctrl_rect.h,
    );
    let value_rect = Rect::new(
        ctrl_rect.x + arrow_w,
        ctrl_rect.y,
        (ctrl_rect.w - arrow_w * 2.0).max(20.0),
        ctrl_rect.h,
    );

    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(Rect::new(
            ctrl_rect.x + arrow_w,
            ctrl_rect.y + 4.0,
            1.0,
            (ctrl_rect.h - 8.0).max(1.0),
        )),
        0.0,
        INK_DIVIDER,
        0.0,
        [0.0; 4],
    ));
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(Rect::new(
            ctrl_rect.x + ctrl_rect.w - arrow_w,
            ctrl_rect.y + 4.0,
            1.0,
            (ctrl_rect.h - 8.0).max(1.0),
        )),
        0.0,
        INK_DIVIDER,
        0.0,
        [0.0; 4],
    ));

    texts.push(centered_text(
        "<",
        left_rect,
        16.0,
        TextAlign::Center,
        TEXT_PRIMARY,
        700,
        1.0,
        viewport,
    ));
    texts.push(centered_text(
        ">",
        right_rect,
        16.0,
        TextAlign::Center,
        TEXT_PRIMARY,
        700,
        1.0,
        viewport,
    ));

    let value_label = match slot {
        Some(n) => format!("槽位 {n}"),
        None => "关闭".to_owned(),
    };
    texts.push(centered_text(
        value_label,
        value_rect,
        15.0,
        TextAlign::Center,
        TEXT_PRIMARY,
        700,
        1.0,
        viewport,
    ));
}

fn resolve_backlog_lines<'a>(
    backlog: &'a BacklogState,
    history: &'a [Message],
) -> (Vec<&'a str>, usize, usize, usize) {
    let all: Vec<&'a str> = if !backlog.entries.is_empty() {
        backlog.entries.iter().map(String::as_str).collect()
    } else {
        let non_empty: Vec<&'a str> = history
            .iter()
            .map(|msg| msg.text.as_str())
            .filter(|line| !line.trim().is_empty())
            .collect();
        let tail = non_empty.len().saturating_sub(BacklogState::MAX_ENTRIES);
        non_empty[tail..].to_vec()
    };

    let rows = backlog.visible_rows.max(1);
    let max_scroll = all.len().saturating_sub(rows);
    let start = backlog.scroll_offset.min(max_scroll);
    let end = (start + rows + usize::from(backlog.row_fraction > 0.0)).min(all.len());
    (all, start, end, max_scroll)
}

fn build_backlog(
    backlog: &BacklogState,
    history: &[Message],
    viewport: ViewportTransform,
    frame: &mut UiOverlayFrame,
) {
    let panel = BACKLOG_PANEL_RECT;
    let content = BACKLOG_CONTENT_RECT;
    let close = BACKLOG_CLOSE_RECT;
    let track = BACKLOG_SCROLL_TRACK_RECT;

    let (all, start, end, max_scroll) = resolve_backlog_lines(backlog, history);
    let total = all.len();
    let visible = &all[start..end];

    let mut chrome = Vec::with_capacity(10);
    // Full-surface dim backdrop.
    chrome.push(SdfPrimitive::rounded_rect(
        viewport.surface_rect(),
        0.0,
        INK_SCRIM,
        0.0,
        [0.0; 4],
    ));
    // Rounded backlog panel.
    chrome.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(panel),
        viewport.map_len(10.0),
        INK_PANEL_BG,
        viewport.stroke_px(1.5),
        INK_BORDER_MAIN,
    ));
    // Close button.
    chrome.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(close),
        viewport.map_len(6.0),
        INK_SURFACE_ALT,
        viewport.stroke_px(1.0),
        INK_BORDER_SUB,
    ));
    // Header & footer dividers.
    chrome.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(Rect::new(panel.x + 18.0, 86.0, panel.w - 36.0, 1.0)),
        0.0,
        INK_DIVIDER,
        0.0,
        [0.0; 4],
    ));
    chrome.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(Rect::new(panel.x + 18.0, 500.0, panel.w - 36.0, 1.0)),
        0.0,
        INK_DIVIDER,
        0.0,
        [0.0; 4],
    ));

    // Vertical scrollbar track + proportional thumb.
    chrome.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(track),
        viewport.map_len(3.0),
        INK_SCROLL_TRACK,
        0.0,
        [0.0; 4],
    ));
    if total > 0 {
        let visible_count = backlog.visible_rows.max(1).min(total);
        let thumb_frac = (visible_count as f32 / total as f32).clamp(0.08, 1.0);
        let thumb_h = (track.h * thumb_frac).clamp(24.0, track.h);
        let travel = (track.h - thumb_h).max(0.0);
        let scroll_frac = if max_scroll == 0 {
            1.0
        } else {
            ((start as f32 + backlog.row_fraction) / max_scroll as f32).clamp(0.0, 1.0)
        };
        let thumb_rect = Rect::new(track.x, track.y + travel * scroll_frac, track.w, thumb_h);
        chrome.push(SdfPrimitive::rounded_rect(
            viewport.map_rect(thumb_rect),
            viewport.map_len(3.0),
            INK_SCROLL_THUMB,
            0.0,
            [0.0; 4],
        ));
    }
    frame.push_base_sdf(SdfBatch::new(chrome));

    // Header title, visible range readout, close button label, footer hint.
    frame.push_base_text(centered_text(
        "消息回顾",
        Rect::new(panel.x + 24.0, panel.y + 8.0, 240.0, 34.0),
        21.0,
        TextAlign::Left,
        TEXT_PRIMARY,
        700,
        1.0,
        viewport,
    ));
    let range_text = if total == 0 {
        "0..0 / 0".to_owned()
    } else {
        format!("{}..{} / {}", start + 1, end, total)
    };
    frame.push_base_text(centered_text(
        range_text,
        Rect::new(580.0, panel.y + 12.0, 260.0, 26.0),
        14.0,
        TextAlign::Right,
        TEXT_MUTED,
        400,
        1.0,
        viewport,
    ));
    frame.push_base_text(centered_text(
        "关闭",
        close,
        15.0,
        TextAlign::Center,
        TEXT_PRIMARY,
        700,
        1.0,
        viewport,
    ));
    frame.push_base_text(centered_text(
        "滚轮 / ↑↓ 翻页  PgUp/PgDn 整页  Esc 关闭",
        Rect::new(panel.x + 18.0, 504.0, panel.w - 36.0, 24.0),
        14.0,
        TextAlign::Center,
        TEXT_MUTED,
        400,
        1.0,
        viewport,
    ));

    // Scissor-clipped message list area guaranteed not to overlap the scrollbar track.
    let content_right = (content.x + content.w).min(track.x - BACKLOG_SCROLLBAR_GAP);
    let safe_content = Rect::new(
        content.x,
        content.y,
        (content_right - content.x).max(0.0),
        content.h,
    );
    let clip = viewport.map_clip_u32(safe_content);
    let mut clipped_prims = Vec::with_capacity(visible.len() * 2 + 1);
    if visible.is_empty() {
        clipped_prims.push(SdfPrimitive::rounded_rect(
            viewport.map_rect(Rect::new(
                safe_content.x + 8.0,
                safe_content.y + 8.0,
                (safe_content.w - 16.0).max(0.0),
                safe_content.h - 16.0,
            )),
            viewport.map_len(6.0),
            INK_ENTRY_TINT,
            0.0,
            [0.0; 4],
        ));
        frame.push_base_text(centered_text(
            "暂无消息记录",
            safe_content,
            17.0,
            TextAlign::Center,
            TEXT_MUTED,
            400,
            1.0,
            viewport,
        ));
    } else {
        let rows_per_page = backlog.visible_rows.max(1);
        let row_stride = safe_content.h / rows_per_page as f32;
        let text_x = safe_content.x + 18.0;
        let text_w = (content_right - text_x - 6.0).max(20.0);
        let max_line_units = (text_w / 16.0).max(4.0);
        let content_bottom = safe_content.y + safe_content.h;

        for (idx, entry) in visible.iter().enumerate() {
            let row_y = safe_content.y + (idx as f32 - backlog.row_fraction) * row_stride;
            if (start + idx) % 2 == 1 {
                clipped_prims.push(SdfPrimitive::rounded_rect(
                    viewport.map_rect(Rect::new(
                        safe_content.x + 2.0,
                        row_y + 1.0,
                        (safe_content.w - 4.0).max(0.0),
                        (row_stride - 2.0).max(4.0),
                    )),
                    viewport.map_len(4.0),
                    INK_ENTRY_TINT,
                    0.0,
                    [0.0; 4],
                ));
            }
            clipped_prims.push(SdfPrimitive::rounded_rect(
                viewport.map_rect(Rect::new(
                    safe_content.x + 6.0,
                    row_y + 5.0,
                    3.0,
                    (row_stride - 10.0).max(4.0),
                )),
                viewport.map_len(1.5),
                INK_ENTRY_BAR,
                0.0,
                [0.0; 4],
            ));

            let row_top = (row_y + 2.0).clamp(safe_content.y, content_bottom);
            let row_bottom = (row_y + row_stride - 2.0).clamp(row_top, content_bottom);
            // Only the SDF batch has a scissor. Keep glyphs out of the header and footer.
            if backlog.row_fraction > 0.0
                && (idx == 0 || idx + 1 == visible.len())
                && row_bottom - row_top < 16.0 * LINE_HEIGHT_FACTOR
            {
                continue;
            }
            let compact = truncate_tail_ellipsis(entry, max_line_units);
            let text_rect = Rect::new(text_x, row_top, text_w, (row_bottom - row_top).max(1.0));
            frame.push_base_text(centered_text(
                compact,
                text_rect,
                16.0,
                TextAlign::Left,
                TEXT_PRIMARY,
                400,
                1.0,
                viewport,
            ));
        }
    }
    frame.push_base_sdf(SdfBatch::clipped(clip, clipped_prims));
}

fn build_modal(modal: &ModalState, viewport: ViewportTransform, frame: &mut UiOverlayFrame) {
    let card = modal.panel_rect();
    let buttons = modal.button_rects();
    let labels = modal.button_labels();
    let outline_px = viewport.outline_px(2.0);

    let mut prims = Vec::with_capacity(2 + buttons.len() + 1);
    // Full-surface dim backdrop.
    prims.push(SdfPrimitive::rounded_rect(
        viewport.surface_rect(),
        0.0,
        INK_SCRIM,
        0.0,
        [0.0; 4],
    ));
    // Centered sharp-corner modal card matching ModalState::PANEL_RECT.
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(card),
        0.0,
        INK_MODAL_BG,
        viewport.stroke_px(2.0),
        INK_MODAL_BORDER,
    ));

    // Title text.
    frame.push_base_text(
        centered_text(
            truncate_tail_ellipsis(&modal.title(), (card.w - 48.0) / 26.0),
            Rect::new(card.x + 24.0, card.y + 26.0, card.w - 48.0, 34.0),
            26.0,
            TextAlign::Center,
            TEXT_MODAL_PRIMARY,
            700,
            1.0,
            viewport,
        )
        .with_outline(outline_px, TEXT_OUTLINE_BLACK),
    );

    let body = modal.body();
    if let ModalKind::SelectSavImportTarget { target_index, .. } = &modal.kind {
        let body_w = card.w - 64.0;
        let line_units = ((body_w - 16.0) / 15.5).max(6.0);
        let mut lines = body.lines();
        let first_line = lines.next().unwrap_or("");
        let rest: Vec<&str> = lines.collect();
        let display_first = if let Some(name) = first_line.strip_prefix("文件：") {
            let prefix = "文件：";
            let avail = (line_units - string_visual_units(prefix)).max(4.0);
            format!("{prefix}{}", truncate_middle_ellipsis(name, avail))
        } else {
            truncate_middle_ellipsis(first_line, line_units)
        };
        let display_body = if rest.is_empty() {
            display_first
        } else {
            format!("{display_first}\n{}", rest.join("\n"))
        };

        frame.push_base_text(
            TextItem::new(
                display_body,
                viewport.map_rect(Rect::new(card.x + 32.0, card.y + 72.0, body_w, 50.0)),
                viewport.font_px(15.5),
            )
            .with_align(TextAlign::Center)
            .with_colour(TEXT_MUTED)
            .with_weight(400)
            .with_outline(outline_px, TEXT_OUTLINE_BLACK),
        );

        let badge = ModalState::TARGET_BADGE_RECT;
        prims.push(SdfPrimitive::rounded_rect(
            viewport.map_rect(badge),
            0.0,
            INK_MODAL_BTN_IDLE_BG,
            viewport.stroke_px(1.5),
            INK_MODAL_BTN_FOCUS_BORDER,
        ));
        frame.push_base_text(
            centered_text(
                format!("◀ {} ▶", save_import_target_label(*target_index)),
                badge,
                16.0,
                TextAlign::Center,
                TEXT_MODAL_PRIMARY,
                700,
                1.0,
                viewport,
            )
            .with_outline(outline_px, TEXT_OUTLINE_BLACK),
        );
    } else if matches!(modal.kind, ModalKind::ConfirmSaveImport { .. }) {
        let width = card.w - 48.0;
        let units = (width - 24.0) / 16.0;
        // Preserve the complete slot list and checksum warnings before the path.
        let lines = if let Some((details, path)) = body.split_once("\n备份：") {
            let path = path.replace(['\r', '\n', '\t'], " ");
            format!(
                "{details}\n备份：{}",
                truncate_middle_ellipsis(&path, units - 3.0)
            )
        } else {
            body
        };
        frame.push_base_text(
            TextItem::new(
                lines,
                viewport.map_rect(Rect::new(
                    card.x + 24.0,
                    card.y + 72.0,
                    width,
                    card.h - 146.0,
                )),
                viewport.font_px(16.0),
            )
            .with_align(TextAlign::Center)
            .with_colour(TEXT_MODAL_BODY_MULTI)
            .with_weight(400)
            .with_outline(outline_px, TEXT_OUTLINE_BLACK),
        );
    } else if body.contains('\n') {
        let body_w = card.w - 48.0;
        let display_body = truncate_modal_multiline(&body, body_w, 18.0, 3);
        frame.push_base_text(
            TextItem::new(
                display_body,
                viewport.map_rect(Rect::new(card.x + 24.0, card.y + 78.0, body_w, 72.0)),
                viewport.font_px(18.0),
            )
            .with_align(TextAlign::Center)
            .with_colour(TEXT_MODAL_BODY_MULTI)
            .with_weight(400)
            .with_outline(outline_px, TEXT_OUTLINE_BLACK),
        );
    } else if !body.is_empty() {
        let body_w = card.w - 48.0;
        let max_units = ((body_w - 16.0) / 19.0).max(6.0);
        let display_body = truncate_middle_ellipsis(&body, max_units);
        frame.push_base_text(
            centered_text(
                display_body,
                Rect::new(card.x + 24.0, card.y + 84.0, body_w, 26.0),
                19.0,
                TextAlign::Center,
                TEXT_MODAL_BODY_SINGLE,
                400,
                1.0,
                viewport,
            )
            .with_outline(outline_px, TEXT_OUTLINE_BLACK),
        );
    }

    // Action buttons (2 or 3) aligned with modal.button_rects().
    for (idx, (rect, label)) in buttons.iter().zip(labels.iter()).enumerate() {
        let focused = modal.selected == idx;
        let hovered = modal.hover_button == Some(idx);
        let (fill, border_w, border_col) = if focused {
            (
                INK_MODAL_BTN_FOCUS_BG,
                viewport.stroke_px(2.0),
                INK_MODAL_BTN_FOCUS_BORDER,
            )
        } else if hovered {
            (
                INK_MODAL_BTN_HOVER_BG,
                viewport.stroke_px(1.5),
                INK_MODAL_BTN_HOVER_BORDER,
            )
        } else {
            (
                INK_MODAL_BTN_IDLE_BG,
                viewport.stroke_px(1.0),
                INK_MODAL_BTN_IDLE_BORDER,
            )
        };

        prims.push(SdfPrimitive::rounded_rect(
            viewport.map_rect(*rect),
            0.0,
            fill,
            border_w,
            border_col,
        ));
        frame.push_base_text(
            centered_text(
                *label,
                *rect,
                20.0,
                TextAlign::Center,
                TEXT_MODAL_PRIMARY,
                700,
                1.0,
                viewport,
            )
            .with_outline(outline_px, TEXT_OUTLINE_BLACK),
        );
    }

    frame.push_base_sdf(SdfBatch::new(prims));
}

fn push_save_grid_button(
    rect: Rect,
    label: &str,
    hovered: bool,
    outline_px: u8,
    viewport: ViewportTransform,
    prims: &mut Vec<SdfPrimitive>,
    frame: &mut UiOverlayFrame,
) {
    let (fill, border) = if hovered {
        (INK_SAVE_BTN_HOVER_BG, INK_SAVE_BTN_HOVER_BORDER)
    } else {
        (INK_SAVE_BTN_BG, INK_SAVE_BTN_BORDER)
    };
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(rect),
        0.0,
        fill,
        viewport.stroke_px(1.5),
        border,
    ));
    frame.push_chrome_text(
        centered_text(
            label,
            rect,
            20.0,
            TextAlign::Center,
            TEXT_SAVE_BTN,
            700,
            1.0,
            viewport,
        )
        .with_outline(outline_px, TEXT_OUTLINE_BLACK),
    );
}

fn build_save_grid_chrome(
    on_title: bool,
    export_hovered: bool,
    import_hovered: bool,
    save_return_hovered: bool,
    save_return_textured: bool,
    viewport: ViewportTransform,
    frame: &mut UiOverlayFrame,
) {
    let outline_px = viewport.outline_px(2.0);
    let mut prims = Vec::with_capacity(if on_title { 3 } else { 2 });

    // Right-hand sharp-corner notice panel (`716, 96, 276, 216`).
    prims.push(SdfPrimitive::rounded_rect(
        viewport.map_rect(SAVE_NOTICE_RECT),
        0.0,
        INK_SAVE_NOTICE_BG,
        viewport.stroke_px(1.0),
        INK_SAVE_NOTICE_BORDER,
    ));

    for (idx, line) in SAVE_NOTICE_LINES.iter().enumerate() {
        let line_rect = Rect::new(
            SAVE_NOTICE_RECT.x + 16.0,
            SAVE_NOTICE_RECT.y + 16.0 + idx as f32 * 30.0,
            244.0,
            26.0,
        );
        frame.push_chrome_text(
            TextItem::new(*line, viewport.map_rect(line_rect), viewport.font_px(18.0))
                .with_align(TextAlign::Left)
                .with_colour(TEXT_SAVE_NOTICE)
                .with_weight(400)
                .with_outline(outline_px, TEXT_OUTLINE_BLACK),
        );
    }

    if on_title {
        // Title save-grid: left "导入" (`800, 330, 90, 70`), right "导出" (`898, 330, 90, 70`).
        push_save_grid_button(
            SAVE_IMPORT_RECT,
            "导入",
            import_hovered,
            outline_px,
            viewport,
            &mut prims,
            frame,
        );
        push_save_grid_button(
            SAVE_EXPORT_RECT,
            "导出",
            export_hovered,
            outline_px,
            viewport,
            &mut prims,
            frame,
        );
    } else if !save_return_textured {
        // In-game save-grid fallback when `Picture/endbutton.png` is unavailable in Pass 1.
        push_save_grid_button(
            SAVE_RETURN_RECT,
            "结束",
            save_return_hovered,
            outline_px,
            viewport,
            &mut prims,
            frame,
        );
    }

    frame.push_chrome_sdf(SdfBatch::new(prims));
}

/// Appends the double-ring virtual right-stick gamepad reticle matching
/// `GamepadCursorOverlay.gd` (`ring_radius = 8.5` pressed / `10.5` idle, dark backing
/// ring + bright white inner ring, dark backing center dot + white center dot).
///
/// Emits nothing when `alpha <= 0.0` or non-finite.
pub fn append_gamepad_cursor(
    frame: &mut UiOverlayFrame,
    pos: [f32; 2],
    alpha: f32,
    pressed: bool,
    viewport: ViewportTransform,
) {
    if !alpha.is_finite() || alpha <= 0.0 {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let center = viewport.map_pt(pos[0], pos[1]);
    let ring_radius_logical = if pressed { 8.5 } else { 10.5 };
    let ring_radius_px = viewport.map_len(ring_radius_logical);

    let outer_color = [0.04, 0.04, 0.06, 0.86 * a];
    let inner_color = [1.0, 1.0, 1.0, 0.98 * a];

    // SdfPrimitive::ring draws an inset band `[r - stroke, r]`, so add half the stroke width
    // to center both rings on `ring_radius_px` matching Godot's `draw_arc`.
    let outer_stroke = viewport.stroke_px(4.0);
    let inner_stroke = viewport.stroke_px(1.8);
    let outer_ring = SdfPrimitive::ring(
        center,
        ring_radius_px + outer_stroke * 0.5,
        outer_stroke,
        outer_color,
    );
    let inner_ring = SdfPrimitive::ring(
        center,
        ring_radius_px + inner_stroke * 0.5,
        inner_stroke,
        inner_color,
    );
    let outer_dot = SdfPrimitive::circle(center, viewport.map_len(2.8).max(1.0), outer_color);
    let inner_dot = SdfPrimitive::circle(center, viewport.map_len(1.5).max(0.75), inner_color);

    frame.push_top_sdf(SdfBatch::new(vec![
        outer_ring, inner_ring, outer_dot, inner_dot,
    ]));
}

fn build_toast(
    toast: &ToastState,
    viewport: ViewportTransform,
    safe_area_insets_logical: [f32; 4],
    frame: &mut UiOverlayFrame,
) {
    let alpha = toast.alpha().clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }

    let sanitize = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
    let left_inset = sanitize(safe_area_insets_logical[0]);
    let right_inset = sanitize(safe_area_insets_logical[2]);
    let bottom_inset = sanitize(safe_area_insets_logical[3]);

    let avail_w = (LOGICAL_W as f32 - left_inset - right_inset - 32.0).max(TOAST_MIN_W);
    let max_w = avail_w.min(TOAST_MAX_W);
    let max_units = ((max_w - 48.0) / 16.0).max(4.0);
    let display_text = truncate_tail_ellipsis(&toast.message, max_units);
    let visual_units = string_visual_units(&display_text);
    let pill_w = (visual_units * 16.0 + 48.0).clamp(TOAST_MIN_W.min(max_w), max_w);
    let pill_h = TOAST_PILL_H;

    let max_y = (LOGICAL_H as f32 - pill_h - TOAST_BOTTOM_SAFE_GAP).max(TOAST_MIN_Y);
    let pill_y = (TOAST_BASE_Y - bottom_inset).clamp(TOAST_MIN_Y, max_y);
    let center_x = left_inset + (LOGICAL_W as f32 - left_inset - right_inset - pill_w) * 0.5;
    let pill_x = center_x.clamp(0.0, (LOGICAL_W as f32 - pill_w).max(0.0));
    let pill_rect = Rect::new(pill_x, pill_y, pill_w, pill_h);
    let text_rect = Rect::new(
        pill_rect.x + 20.0,
        pill_rect.y,
        (pill_rect.w - 40.0).max(20.0),
        pill_rect.h,
    );

    let fill = [
        INK_TOAST_BG[0],
        INK_TOAST_BG[1],
        INK_TOAST_BG[2],
        INK_TOAST_BG[3] * alpha,
    ];
    let border = [
        INK_BORDER_MAIN[0],
        INK_BORDER_MAIN[1],
        INK_BORDER_MAIN[2],
        0.55 * alpha,
    ];

    frame.push_floating_sdf(SdfBatch::new(vec![SdfPrimitive::rounded_rect(
        viewport.map_rect(pill_rect),
        viewport.map_len(pill_h * 0.5),
        fill,
        viewport.stroke_px(1.0),
        border,
    )]));

    frame.push_floating_text(centered_text(
        display_text,
        text_rect,
        15.0,
        TextAlign::Center,
        TEXT_PRIMARY,
        700,
        alpha,
        viewport,
    ));
}

/// Estimates display width in units of `font_px` (ASCII ≈ 0.58, CJK/fullwidth ≈ 1.0).
fn char_visual_units(ch: char) -> f32 {
    if ch.is_ascii() {
        0.58
    } else {
        1.0
    }
}

fn string_visual_units(s: &str) -> f32 {
    s.chars().map(char_visual_units).sum()
}

fn truncate_tail_ellipsis(text: &str, max_units: f32) -> String {
    let sanitized = text.replace(['\r', '\n', '\t'], " ");
    if string_visual_units(&sanitized) <= max_units {
        return sanitized;
    }
    let ellipsis = '…';
    let budget = (max_units - char_visual_units(ellipsis)).max(0.0);
    let mut out = String::new();
    let mut used = 0.0;
    for ch in sanitized.chars() {
        let w = char_visual_units(ch);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push(ellipsis);
    out
}

fn truncate_middle_ellipsis(text: &str, max_units: f32) -> String {
    if string_visual_units(text) <= max_units {
        return text.to_owned();
    }
    let ellipsis = '…';
    let avail = (max_units - char_visual_units(ellipsis)).max(0.0);
    // Keep slightly more of the tail so filenames and extensions remain legible.
    let head_budget = avail * 0.42;
    let tail_budget = avail - head_budget;
    let mut head_end = 0;
    let mut head_used = 0.0;
    for (idx, ch) in text.char_indices() {
        head_used += char_visual_units(ch);
        if head_used > head_budget {
            break;
        }
        head_end = idx + ch.len_utf8();
    }

    let mut tail_start = text.len();
    let mut tail_used = 0.0;
    for (idx, ch) in text.char_indices().rev() {
        tail_used += char_visual_units(ch);
        if idx < head_end || tail_used > tail_budget {
            break;
        }
        tail_start = idx;
    }
    format!("{}{ellipsis}{}", &text[..head_end], &text[tail_start..])
}

fn truncate_modal_multiline(
    body: &str,
    max_width_px: f32,
    font_px: f32,
    max_lines: usize,
) -> String {
    let line_units = ((max_width_px - 16.0) / font_px).max(6.0);
    let lines: Vec<&str> = body.lines().collect();
    if lines.is_empty() {
        return String::new();
    }
    let total_wrapped: usize = lines
        .iter()
        .map(|l| (string_visual_units(l) / line_units).ceil().max(1.0) as usize)
        .sum();
    if total_wrapped <= max_lines {
        return body.to_owned();
    }

    let kept = lines.len().min(max_lines);
    let mut out = Vec::with_capacity(kept);
    let mut remaining_lines = max_lines;
    for (idx, line) in lines.iter().take(kept).enumerate() {
        let remaining_entries = kept - idx;
        let line_budget = if remaining_entries == 1 {
            remaining_lines.max(1)
        } else {
            1
        };
        let budget_units = line_units * line_budget as f32;
        let truncated = if string_visual_units(line) > budget_units {
            truncate_middle_ellipsis(line, budget_units)
        } else {
            (*line).to_owned()
        };
        let used = (string_visual_units(&truncated) / line_units)
            .ceil()
            .max(1.0) as usize;
        remaining_lines = remaining_lines.saturating_sub(used.min(remaining_lines));
        out.push(truncated);
    }
    if lines.len() > kept {
        if let Some(last) = out.last_mut() {
            *last = truncate_tail_ellipsis(last, (line_units - 1.0).max(4.0));
        }
    }
    out.join("\n")
}

fn build_touch_ripple(
    logical_pos: [f32; 2],
    progress: f32,
    viewport: ViewportTransform,
    frame: &mut UiOverlayFrame,
) {
    if !progress.is_finite() || !(0.0..1.0).contains(&progress) {
        return;
    }
    let t = progress.clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t) * (1.0 - t);
    let radius = viewport.map_len(8.0 + 26.0 * eased).max(1.0);
    let stroke = viewport.map_len(3.0 - 1.8 * t).max(1.0);
    let alpha = INK_RIPPLE[3] * (1.0 - t);
    let center = viewport.map_pt(logical_pos[0], logical_pos[1]);

    frame.push_top_sdf(SdfBatch::new(vec![SdfPrimitive::ring(
        center,
        radius,
        stroke,
        [INK_RIPPLE[0], INK_RIPPLE[1], INK_RIPPLE[2], alpha],
    )]));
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
        viewport.font_px(logical_font_px),
    )
    .with_align(align)
    .with_colour(colour)
    .with_weight(weight)
    .with_alpha(alpha)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::cli::{EyeCarePreset, ScalePreset};

    fn sample_history(count: usize) -> Vec<Message> {
        (0..count)
            .map(|i| Message {
                text: format!("对话内容 #{i}"),
                face: None,
                frames: 1,
            })
            .collect()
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
    fn idle_overlay_produces_zero_batches_and_zero_text_items() {
        let overlay = OverlayState::new();
        let cfg = FrontendConfig::default();
        let frame = build_ui_overlay(
            &overlay,
            &cfg,
            &[],
            false,
            ViewportTransform::identity(),
            None,
        );
        assert!(frame.is_empty());
        assert_eq!(frame.sdf_batches.len(), 0);
        assert_eq!(frame.text_items.len(), 0);
    }

    #[test]
    fn cropped_integer_panels_fit_and_hit_test_in_the_visible_canvas() {
        use crate::android_entry::SafeAreaInsets;
        use crate::quick_dock::{safe_area_insets_logical, QuickDockState};
        use crate::ui_state::{ModalDecision, QuickSettingsClick};

        for (size, device, center) in [
            ([640, 360], SafeAreaInsets::default(), [512, 288]),
            ([512, 288], SafeAreaInsets::default(), [512, 288]),
            (
                [513, 289],
                SafeAreaInsets {
                    left: 14,
                    top: 7,
                    right: 23,
                    bottom: 11,
                },
                [511, 287],
            ),
        ] {
            let [w, h] = size;
            let scaler = integer_scale(w, h);
            let viewport = ViewportTransform::from_surface_and_mode(size, ScaleMode::Integer);
            let insets = safe_area_insets_logical(device, viewport);
            let mut dock = QuickDockState::new();
            dock.set_safe_area_insets_logical(insets);
            let mut overlay = OverlayState::new();
            assert_eq!(viewport.for_blocking_overlay(&overlay, insets), viewport);
            assert_eq!(
                scaler.game_point(f64::from(w / 2), f64::from(h / 2)),
                center
            );

            let first_button_hit = |overlay: &OverlayState| {
                let frame = build_ui_overlay_with_insets(
                    overlay,
                    &FrontendConfig::default(),
                    &[],
                    false,
                    viewport,
                    None,
                    ChromeContext {
                        on_title: true,
                        save_grid_open: true,
                        ..Default::default()
                    },
                    insets,
                );
                if overlay.modal.is_some() {
                    let chrome = &frame.chrome_layer.sdf_batches[0].primitives;
                    approx_rect(chrome[0].rect, viewport.map_rect(SAVE_NOTICE_RECT));
                    approx_rect(chrome[1].rect, viewport.map_rect(SAVE_IMPORT_RECT));
                    approx_rect(chrome[2].rect, viewport.map_rect(SAVE_EXPORT_RECT));
                }
                let prims = &frame.base_layer.sdf_batches[0].primitives;
                for prim in &prims[1..] {
                    let [x, y, width, height] = prim.rect;
                    assert!(width > 0.0 && height > 0.0);
                    assert!(
                        x >= device.left as f32 - 0.001 && y >= device.top as f32 - 0.001,
                        "size={size:?} rect={:?}",
                        prim.rect
                    );
                    assert!(x + width <= w as f32 - device.right as f32 + 0.001);
                    assert!(y + height <= h as f32 - device.bottom as f32 + 0.001);
                }
                let [x, y, width, height] = prims[2].rect;
                let [lx, ly] =
                    scaler.game_point(f64::from(x + width * 0.5), f64::from(y + height * 0.5));
                let panel = ViewportTransform::identity()
                    .for_blocking_overlay(overlay, dock.safe_area_insets_logical());
                [
                    (lx as f32 - panel.offset[0]) / panel.scale,
                    (ly as f32 - panel.offset[1]) / panel.scale,
                ]
            };

            overlay.backlog.open_with(&[]);
            let [x, y] = first_button_hit(&overlay);
            assert!(BACKLOG_PANEL_RECT.contains(x, y) && BACKLOG_CLOSE_RECT.contains(x, y));
            overlay.backlog.close();

            overlay.quick_settings.open();
            let [x, y] = first_button_hit(&overlay);
            overlay.quick_settings.on_mouse_move(x, y);
            assert!(overlay.quick_settings.hover_close);
            assert_eq!(
                overlay.quick_settings.on_mouse_click(x, y),
                QuickSettingsClick::Closed
            );

            overlay.modal = Some(ModalState::new(ModalKind::ConfirmSaveImport {
                source_path: PathBuf::from("backup.zip"),
                file_count: 1,
                checksum_warning: false,
                summary: String::new(),
            }));
            let [x, y] = first_button_hit(&overlay);
            assert_eq!(
                overlay.modal.as_mut().unwrap().on_mouse_click(x, y),
                Some(ModalDecision::Confirm)
            );
        }
    }

    #[test]
    fn quick_settings_renders_panel_six_rows_and_matches_viewport_transform() {
        let mut overlay = OverlayState::new();
        overlay.quick_settings.open();
        overlay.quick_settings.cursor = 2;
        overlay.quick_settings.hover_row = Some(0);
        overlay.quick_settings.hover_segment = Some(1);

        let cfg = FrontendConfig {
            eye_care: EyeCarePreset::WarmPaper,
            scale_mode: ScalePreset::FitLinear,
            auto_save_slot: Some(3),
            remember_window: false,
            idle_throttle: Some(true),
            ..FrontendConfig::default()
        };
        let viewport = ViewportTransform::new([2560, 1440], [256.0, 144.0], 2.0);
        let frame = build_ui_overlay(&overlay, &cfg, &[], true, viewport, None);

        assert_eq!(frame.sdf_batches.len(), 1);
        let prims = &frame.sdf_batches[0].primitives;
        // Full-surface backdrop matches swapchain physical size.
        approx_rect(prims[0].rect, [0.0, 0.0, 2560.0, 1440.0]);
        // Panel card aligns pixel-for-pixel with QuickSettingsState::PANEL_RECT.
        approx_rect(
            prims[1].rect,
            viewport.map_rect(QuickSettingsState::PANEL_RECT),
        );
        // Close button aligns with QuickSettingsState::CLOSE_RECT.
        approx_rect(
            prims[2].rect,
            viewport.map_rect(QuickSettingsState::CLOSE_RECT),
        );

        // Selected row 2 highlight pill aligns with QuickSettingsState::row_rect(2).
        let expected_row2 = viewport.map_rect(QuickSettingsState::row_rect(2));
        assert!(
            prims
                .iter()
                .any(|p| p.rect == expected_row2 && p.fill_color == INK_ROW_SELECTED),
            "expected selected row pill aligned with QuickSettingsState::row_rect(2)"
        );

        // Stepper box aligns with QuickSettingsState::control_rect(2).
        let expected_ctrl2 = viewport.map_rect(QuickSettingsState::control_rect(2));
        assert!(
            prims.iter().any(|p| p.rect == expected_ctrl2),
            "expected auto-save stepper aligned with QuickSettingsState::control_rect(2)"
        );

        // Verify all 6 row labels, title, value badges, and footer hint exist.
        let texts: Vec<&str> = frame.text_items.iter().map(|t| t.text.as_str()).collect();
        assert!(texts.contains(&"快捷设置"));
        assert!(texts.contains(&"护眼色调"));
        assert!(texts.contains(&"画面缩放"));
        assert!(texts.contains(&"每日自动存档"));
        assert!(texts.contains(&"记住窗口位置"));
        assert!(texts.contains(&"静止节能降帧"));
        assert!(texts.contains(&"帧率上限"));
        assert!(texts.contains(&"60 FPS（屏幕上限）"));
        assert!(texts.contains(&"槽位 3"));
        assert!(texts.contains(&"↑↓ 选择  ←→/Enter 切换  Esc 关闭"));
    }

    #[test]
    fn quick_settings_renders_touch_dock_row_in_touch_mode() {
        let cfg_visible = FrontendConfig {
            dock_visible: true,
            ..FrontendConfig::default()
        };
        let mut overlay = OverlayState::from_config_for_mode(&cfg_visible, true, true);
        overlay.quick_settings.open();
        let viewport = ViewportTransform::identity();

        let visible_frame = build_ui_overlay(&overlay, &cfg_visible, &[], true, viewport, None);
        let texts: Vec<&str> = visible_frame
            .text_items
            .iter()
            .map(|t| t.text.as_str())
            .collect();
        assert!(texts.contains(&"快捷悬浮条"));
        assert!(texts.contains(&"自动淡出"));
        assert!(texts.contains(&"隐藏"));
        assert!(!texts.contains(&"记住窗口位置"));

        let ctrl3 = QuickSettingsState::control_rect(3);
        let seg0_rect = viewport.map_rect(Rect::new(ctrl3.x, ctrl3.y, ctrl3.w * 0.5, ctrl3.h));
        let seg1_rect = viewport.map_rect(Rect::new(
            ctrl3.x + ctrl3.w * 0.5,
            ctrl3.y,
            ctrl3.w * 0.5,
            ctrl3.h,
        ));
        assert!(visible_frame.sdf_batches[0]
            .primitives
            .iter()
            .any(|p| p.rect == seg0_rect && p.fill_color == INK_CTRL_ACTIVE_BG));
        assert!(visible_frame.sdf_batches[0]
            .primitives
            .iter()
            .any(|p| p.rect == seg1_rect && p.fill_color == INK_SURFACE_ALT));

        let cfg_hidden = FrontendConfig {
            dock_visible: false,
            ..cfg_visible
        };
        let hidden_frame = build_ui_overlay(&overlay, &cfg_hidden, &[], true, viewport, None);
        assert!(hidden_frame.sdf_batches[0]
            .primitives
            .iter()
            .any(|p| p.rect == seg0_rect && p.fill_color == INK_SURFACE_ALT));
        assert!(hidden_frame.sdf_batches[0]
            .primitives
            .iter()
            .any(|p| p.rect == seg1_rect && p.fill_color == INK_CTRL_ACTIVE_BG));
    }

    #[test]
    fn backlog_partial_drag_moves_text_and_scrollbar_together() {
        use crate::ui_state::BacklogPointer;
        use std::time::{Duration, Instant};

        let history = sample_history(24);
        let mut overlay = OverlayState::new();
        overlay
            .backlog
            .open_lines(history.iter().map(|msg| &msg.text));
        let positions = |state: &OverlayState| {
            let frame = build_ui_overlay(
                state,
                &FrontendConfig::default(),
                &history,
                false,
                ViewportTransform::identity(),
                None,
            );
            let text = frame
                .text_items
                .iter()
                .find(|item| item.text == "对话内容 #18")
                .unwrap();
            let thumb = frame.sdf_batches[0]
                .primitives
                .iter()
                .find(|p| p.fill_color == INK_SCROLL_THUMB)
                .unwrap();
            (text.rect[1], thumb.rect)
        };
        let (y, thumb) = positions(&overlay);
        let now = Instant::now();
        overlay
            .backlog
            .begin_drag(BacklogPointer::Mouse, [420.0, 200.0], now);
        overlay.backlog.drag_to(
            BacklogPointer::Mouse,
            207.0,
            now + Duration::from_millis(10),
        );
        let (moved_y, moved_thumb) = positions(&overlay);
        assert!((moved_y - y - 7.0).abs() < 0.01);
        assert!(moved_thumb[1] < thumb[1]);
        assert_eq!(moved_thumb[3], thumb[3]);
        assert_eq!(overlay.backlog.visible_range(), 11..24);
    }

    #[test]
    fn backlog_renders_clipped_batch_scrollbar_messages_and_clamps_scissor() {
        let history = sample_history(25);
        let mut overlay = OverlayState::new();
        let lines: Vec<String> = history.iter().map(|m| m.text.clone()).collect();
        overlay.backlog.visible_rows = 10;
        overlay.backlog.open_with(&lines);
        overlay.backlog.page_up(); // range 5..15

        // Oversized offset so BACKLOG_CONTENT_RECT partially extends outside surface_size.
        let viewport = ViewportTransform::new([800, 500], [-120.0, -40.0], 1.25);
        let frame = build_ui_overlay(
            &overlay,
            &FrontendConfig::default(),
            &history,
            false,
            viewport,
            None,
        );

        assert_eq!(frame.sdf_batches.len(), 2);
        assert_eq!(frame.sdf_batches[0].clip, None);
        let clip = frame.sdf_batches[1]
            .clip
            .expect("backlog list batch must carry a scissor clip");
        assert!(clip[0] + clip[2] <= viewport.surface_size[0]);
        assert!(clip[1] + clip[3] <= viewport.surface_size[1]);
        assert!(clip[2] > 0 && clip[3] > 0);

        // Chrome batch includes both scrollbar track and thumb.
        let chrome = &frame.sdf_batches[0].primitives;
        assert!(chrome.iter().any(|p| p.fill_color == INK_SCROLL_TRACK));
        assert!(chrome.iter().any(|p| p.fill_color == INK_SCROLL_THUMB));

        let texts: Vec<&str> = frame.text_items.iter().map(|t| t.text.as_str()).collect();
        assert!(texts.contains(&"消息回顾"));
        assert!(texts.contains(&"6..15 / 25"));
        assert!(texts.contains(&"对话内容 #5"));
        assert!(texts.contains(&"对话内容 #14"));
        assert!(!texts.contains(&"对话内容 #15"));
    }

    #[test]
    fn backlog_empty_and_history_fallback_work() {
        let mut overlay = OverlayState::new();
        overlay.backlog.open = true;
        let viewport = ViewportTransform::identity();

        // Completely empty history renders empty-state placeholder.
        let empty_frame = build_ui_overlay(
            &overlay,
            &FrontendConfig::default(),
            &[],
            false,
            viewport,
            None,
        );
        assert!(empty_frame
            .text_items
            .iter()
            .any(|t| t.text == "暂无消息记录"));
        assert!(empty_frame.text_items.iter().any(|t| t.text == "0..0 / 0"));

        // When backlog.entries was not pre-populated, falls back to history slice.
        let history = sample_history(3);
        let fallback_frame = build_ui_overlay(
            &overlay,
            &FrontendConfig::default(),
            &history,
            false,
            viewport,
            None,
        );
        assert!(fallback_frame
            .text_items
            .iter()
            .any(|t| t.text == "对话内容 #0"));
        assert!(fallback_frame
            .text_items
            .iter()
            .any(|t| t.text == "对话内容 #2"));
        assert!(fallback_frame
            .text_items
            .iter()
            .any(|t| t.text == "1..3 / 3"));
    }

    #[test]
    fn modal_renders_sharp_card_no_divider_and_variable_buttons_for_all_variants() {
        let kinds = [
            ModalKind::OverwriteSave {
                slot: 2,
                label: "Day 4".to_owned(),
            },
            ModalKind::TitleLoadSlot { slot: 1 },
            ModalKind::RecoverSaveSlot { slot: 20 },
            ModalKind::ConfirmDeleteSave { slot: 1 },
            ModalKind::RecoverBgResume {
                path: PathBuf::from("_bg_resume.sav"),
            },
            ModalKind::ConfirmReturnToTitle,
            ModalKind::ConfirmQuit,
            ModalKind::ConfirmSaveImport {
                source_path: PathBuf::from("backup.zip"),
                file_count: 2,
                checksum_warning:true,
                summary: "新增：01\n覆盖：系统\n保留：02\n将删除：03\n校验和异常：01\n来源或版本未确认\n备份：../Save-backup-*".to_owned(),
            },
            ModalKind::SelectSavImportTarget {
                source_path: PathBuf::from("SaveData01.sav"),
                target_index: 3,
            },
            ModalKind::SaveTransferDone {
                title: "导入完成".to_owned(),
                detail: "已导入 2 个存档。".to_owned(),
                can_restart: true,
            },
        ];
        let viewport = ViewportTransform::new([1920, 1080], [0.0, 0.0], 1.875);
        for kind in kinds {
            let is_select = matches!(kind, ModalKind::SelectSavImportTarget { .. });
            let modal = ModalState::new(kind);
            let expected_card = viewport.map_rect(modal.panel_rect());
            let expected_title = modal.title();
            let expected_body = modal.body();
            let expected_labels = modal.button_labels();
            let expected_buttons = modal.button_rects();
            let focused_idx = modal.selected;

            let mut overlay = OverlayState::new();
            overlay.modal = Some(modal);

            let frame = build_ui_overlay(
                &overlay,
                &FrontendConfig::default(),
                &[],
                false,
                viewport,
                None,
            );
            assert_eq!(frame.sdf_batches.len(), 1);
            let prims = &frame.sdf_batches[0].primitives;
            // Exact primitive count: scrim + card + optional target badge + buttons (no title divider).
            let expected_prim_count = 2 + usize::from(is_select) + expected_buttons.len();
            assert_eq!(prims.len(), expected_prim_count);
            approx_rect(prims[1].rect, expected_card);
            assert_eq!(prims[1].fill_color, INK_MODAL_BG);
            assert_eq!(prims[1].border_color, INK_MODAL_BORDER);

            // Every modal primitive uses sharp corners (radius == 0.0) and never emits INK_DIVIDER.
            for prim in prims {
                assert_eq!(prim.params[0], 0.0, "expected sharp corner radius 0.0");
                assert_ne!(
                    prim.fill_color, INK_DIVIDER,
                    "modal must not draw a title divider"
                );
            }

            // Every button matches modal.button_rects() with focused dark-grey fill `[0.26, 0.26, 0.30, 0.98]`.
            for (idx, rect) in expected_buttons.iter().enumerate() {
                let phys_rect = viewport.map_rect(*rect);
                let btn = prims
                    .iter()
                    .find(|p| p.rect == phys_rect)
                    .expect("missing rendered modal button");
                if idx == focused_idx {
                    assert_eq!(btn.fill_color, [0.26, 0.26, 0.30, 0.98]);
                    assert_eq!(btn.border_color, [0.95, 0.95, 0.98, 1.0]);
                } else {
                    assert_eq!(btn.fill_color, [0.14, 0.14, 0.16, 0.98]);
                    assert_eq!(btn.border_color, [0.52, 0.52, 0.58, 1.0]);
                }
            }

            let texts: Vec<&str> = frame.text_items.iter().map(|t| t.text.as_str()).collect();
            assert!(texts.contains(&expected_title.as_str()));
            assert!(texts.contains(&expected_body.as_str()));
            for label in expected_labels {
                assert!(texts.contains(label));
            }
            // All modal labels use white/light ink with black outline (never dark-on-white active fill).
            for item in &frame.text_items {
                assert!(item.outline.is_some(), "modal text should carry outline");
                assert_ne!(item.colour, TEXT_ACTIVE_DARK);
            }
            if is_select {
                assert!(texts
                    .iter()
                    .any(|t| t.contains("◀") && t.contains("SaveData03.sav") && t.contains("▶")));
            }
        }
    }

    #[test]
    fn overwrite_save_and_return_title_modals_match_godot_copy_and_default_focus() {
        let viewport = ViewportTransform::identity();

        let mut overwrite_overlay = OverlayState::new();
        overwrite_overlay.modal = Some(ModalState::new(ModalKind::OverwriteSave {
            slot: 2,
            label: "存档槽 02".to_owned(),
        }));
        let overwrite_frame = build_ui_overlay(
            &overwrite_overlay,
            &FrontendConfig::default(),
            &[],
            false,
            viewport,
            None,
        );
        let ow_texts: Vec<&str> = overwrite_frame
            .text_items
            .iter()
            .map(|t| t.text.as_str())
            .collect();
        assert!(ow_texts.contains(&"存档槽 2"));
        assert!(ow_texts.contains(&"该槽位已有存档。"));
        assert!(ow_texts.contains(&"保存到此槽"));
        assert!(ow_texts.contains(&"读取此存档"));
        assert!(ow_texts.contains(&"取消"));
        assert!(!ow_texts.contains(&"覆盖存档确认"));
        let ow_buttons = overwrite_overlay.modal.as_ref().unwrap().button_rects();
        assert_eq!(ow_buttons.len(), 3);
        let cancel_prim = overwrite_frame.sdf_batches[0]
            .primitives
            .iter()
            .find(|p| p.rect == viewport.map_rect(ow_buttons[2]))
            .expect("cancel button");
        assert_eq!(cancel_prim.fill_color, [0.26, 0.26, 0.30, 0.98]);

        let mut title_load_overlay = OverlayState::new();
        title_load_overlay.modal = Some(ModalState::new(ModalKind::TitleLoadSlot { slot: 1 }));
        let title_load_frame = build_ui_overlay(
            &title_load_overlay,
            &FrontendConfig::default(),
            &[],
            false,
            viewport,
            None,
        );
        let tl_texts: Vec<&str> = title_load_frame
            .text_items
            .iter()
            .map(|t| t.text.as_str())
            .collect();
        assert!(tl_texts.contains(&"存档槽 1"));
        assert!(tl_texts.contains(&"该槽位已有存档。"));
        assert!(tl_texts.contains(&"读取存档"));
        assert!(tl_texts.contains(&"删除存档"));
        assert!(tl_texts.contains(&"取消"));
        let tl_buttons = title_load_overlay.modal.as_ref().unwrap().button_rects();
        assert_eq!(tl_buttons.len(), 3);
        let tl_cancel_prim = title_load_frame.sdf_batches[0]
            .primitives
            .iter()
            .find(|p| p.rect == viewport.map_rect(tl_buttons[2]))
            .expect("title load cancel button");
        assert_eq!(tl_cancel_prim.fill_color, [0.26, 0.26, 0.30, 0.98]);
        assert_eq!(tl_cancel_prim.border_color, [0.95, 0.95, 0.98, 1.0]);
        assert_eq!(tl_cancel_prim.params[0], 0.0);

        let mut ret_overlay = OverlayState::new();
        ret_overlay.modal = Some(ModalState::new(ModalKind::ConfirmReturnToTitle));
        let ret_frame = build_ui_overlay(
            &ret_overlay,
            &FrontendConfig::default(),
            &[],
            false,
            viewport,
            None,
        );
        let ret_texts: Vec<&str> = ret_frame
            .text_items
            .iter()
            .map(|t| t.text.as_str())
            .collect();
        assert!(ret_texts.contains(&"返回标题画面？"));
        assert!(ret_texts.contains(&"未保存的进度将会丢失。"));
        assert!(ret_texts.contains(&"是"));
        assert!(ret_texts.contains(&"否"));
        let ret_buttons = ret_overlay.modal.as_ref().unwrap().button_rects();
        let no_prim = ret_frame.sdf_batches[0]
            .primitives
            .iter()
            .find(|p| p.rect == viewport.map_rect(ret_buttons[1]))
            .expect("default '否' button");
        assert_eq!(no_prim.fill_color, [0.26, 0.26, 0.30, 0.98]);
    }

    #[test]
    fn toast_respects_alpha_fade_and_suppresses_when_expired() {
        let mut overlay = OverlayState::new();
        overlay.show_toast("已自动保存到槽位 1", 1.0);
        overlay.tick(0.75); // remaining = 0.25, fade = 0.5 -> alpha = 0.5

        let viewport = ViewportTransform::identity();
        let mid_frame = build_ui_overlay(
            &overlay,
            &FrontendConfig::default(),
            &[],
            false,
            viewport,
            None,
        );
        assert_eq!(mid_frame.sdf_batches.len(), 1);
        assert_eq!(mid_frame.text_items.len(), 1);
        let pill = mid_frame.sdf_batches[0].primitives[0];
        assert!((pill.fill_color[3] - INK_TOAST_BG[3] * 0.5).abs() < 1e-3);
        assert!((mid_frame.text_items[0].alpha - 0.5).abs() < 1e-3);

        // Expired toast emits nothing.
        let mut expired = OverlayState::new();
        expired.toast = Some(ToastState::new("expired", 0.0));
        let empty = build_ui_overlay(
            &expired,
            &FrontendConfig::default(),
            &[],
            false,
            viewport,
            None,
        );
        assert!(empty.is_empty());
    }

    #[test]
    fn touch_ripple_expands_and_fades_as_ring_primitive() {
        let overlay = OverlayState::new();
        let cfg = FrontendConfig::default();
        let viewport = ViewportTransform::new([2048, 1152], [0.0, 0.0], 2.0);

        let early = build_ui_overlay(
            &overlay,
            &cfg,
            &[],
            false,
            viewport,
            Some(([512.0, 288.0], 0.1)),
        );
        let late = build_ui_overlay(
            &overlay,
            &cfg,
            &[],
            false,
            viewport,
            Some(([512.0, 288.0], 0.8)),
        );
        let done = build_ui_overlay(
            &overlay,
            &cfg,
            &[],
            false,
            viewport,
            Some(([512.0, 288.0], 1.0)),
        );

        assert_eq!(early.sdf_batches.len(), 1);
        assert_eq!(late.sdf_batches.len(), 1);
        assert!(done.is_empty());

        let p_early = early.sdf_batches[0].primitives[0];
        let p_late = late.sdf_batches[0].primitives[0];
        assert_eq!(p_early.params[3], SdfPrimitive::SHAPE_RING);
        assert_eq!(p_late.params[3], SdfPrimitive::SHAPE_RING);
        // Radius expands while stroke alpha fades smoothly toward zero.
        assert!(p_late.params[0] > p_early.params[0]);
        assert!(p_late.border_color[3] < p_early.border_color[3]);
        assert!(p_late.border_color[3] > 0.0);
    }

    #[test]
    fn viewport_transform_maps_and_clamps_scissor_edges() {
        let vp = ViewportTransform::from_surface_and_mode([1920, 1080], ScaleMode::FitLinear);
        assert_eq!(vp.surface_size, [1920, 1080]);
        assert!((vp.scale - 1.875).abs() < 1e-4);
        assert_eq!(vp.map_pt(0.0, 0.0), vp.offset);
        assert!((vp.map_len(100.0) - 187.5).abs() < 1e-3);

        // Partially out-of-bounds rect clamps cleanly within surface_size.
        let shifted = ViewportTransform::new([640, 360], [-50.0, -20.0], 1.0);
        let clip = shifted.map_clip_u32(Rect::new(0.0, 0.0, 800.0, 500.0));
        assert_eq!(clip, [0, 0, 640, 360]);

        // Completely outside or zero-sized rect yields [0, 0, 0, 0].
        assert_eq!(
            shifted.map_clip_u32(Rect::new(900.0, 0.0, 100.0, 100.0)),
            [0, 0, 0, 0]
        );
        assert_eq!(
            shifted.map_clip_u32(Rect::new(100.0, 100.0, 0.0, 50.0)),
            [0, 0, 0, 0]
        );
    }

    #[test]
    fn quick_settings_rendered_segments_match_hit_testing() {
        let mut overlay = OverlayState::new();
        overlay.quick_settings.open();
        let cfg = FrontendConfig {
            auto_save_slot: None,
            ..FrontendConfig::default()
        };
        let viewport = ViewportTransform::new([2560, 1440], [256.0, 144.0], 2.0);
        let frame = build_ui_overlay(&overlay, &cfg, &[], false, viewport, None);
        let prims = &frame.sdf_batches[0].primitives;

        // Verify every segmented row's rendered rectangles hit-test back to the same segment index.
        for row in [0usize, 1, 3, 4] {
            let count = QuickSettingsRow::from_index(row).unwrap().segment_count();
            let ctrl = QuickSettingsState::control_rect(row);
            let seg_w = ctrl.w / count as f32;
            for seg in 0..count {
                let logical_seg = Rect::new(ctrl.x + seg as f32 * seg_w, ctrl.y, seg_w, ctrl.h);
                let phys_seg = viewport.map_rect(logical_seg);
                assert!(
                    prims.iter().any(|p| p.rect == phys_seg),
                    "missing rendered segment ({row}, {seg})"
                );
                let cx = logical_seg.x + logical_seg.w * 0.5;
                let cy = logical_seg.y + logical_seg.h * 0.5;
                assert_eq!(QuickSettingsState::segment_at(row, cx, cy), Some(seg));
            }
        }
        assert!(frame.text_items.iter().any(|t| t.text == "关闭"));
    }

    #[test]
    fn logical_hud_builds_ap_bar_and_respects_clean_view() {
        assert!(build_logical_hud(None, false).is_empty());
        assert!(build_logical_hud(Some((3, 0)), false).is_empty());
        assert!(build_logical_hud(Some((3, 5)), true).is_empty());

        let batches = build_logical_hud(Some((3, 5)), false);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].clip, None);
        let prims = &batches[0].primitives;
        // 1 outer track + 1 filled bar + 4 segment dividers for max=5.
        assert_eq!(prims.len(), 6);
        assert_eq!(prims[0].rect, Game::hud_action_bar_rect());
        assert!(prims[1].rect[2] > 0.0 && prims[1].rect[2] < prims[0].rect[2]);

        // Zero current AP omits the fill bar while keeping track + dividers.
        let zero_ap = build_logical_hud(Some((0, 5)), false);
        assert_eq!(zero_ap[0].primitives.len(), 5);
    }

    #[test]
    fn bedroom_gameplay_emits_no_floating_return_title_pill() {
        let overlay = OverlayState::new();
        let cfg = FrontendConfig::default();
        let viewport = ViewportTransform::new([2048, 1152], [0.0, 0.0], 2.0);

        let in_game = build_ui_overlay_with_chrome(
            &overlay,
            &cfg,
            &[],
            false,
            viewport,
            None,
            ChromeContext::default(),
        );
        assert!(in_game.is_empty());
        assert!(!in_game
            .text_items
            .iter()
            .any(|t| t.text.contains("返回标题")));

        let on_title = build_ui_overlay_with_chrome(
            &overlay,
            &cfg,
            &[],
            false,
            viewport,
            None,
            ChromeContext {
                on_title: true,
                ..ChromeContext::default()
            },
        );
        assert!(on_title.is_empty());
    }

    #[test]
    fn in_game_save_grid_renders_notice_panel_and_end_button_fallback_only_when_untextured() {
        let overlay = OverlayState::new();
        let cfg = FrontendConfig::default();
        let viewport = ViewportTransform::new([2048, 1152], [0.0, 0.0], 2.0);

        // Untextured fallback: notice panel + sharp "结束" button at SAVE_RETURN_RECT.
        let untextured = build_ui_overlay_with_chrome(
            &overlay,
            &cfg,
            &[],
            false,
            viewport,
            None,
            ChromeContext {
                on_title: false,
                save_grid_open: true,
                save_grid_loading: false,
                save_return_hovered: true,
                save_return_textured: false,
                ..ChromeContext::default()
            },
        );
        assert_eq!(untextured.chrome_layer.sdf_batches.len(), 1);
        let prims = &untextured.chrome_layer.sdf_batches[0].primitives;
        assert_eq!(prims.len(), 2);
        approx_rect(prims[0].rect, viewport.map_rect(SAVE_NOTICE_RECT));
        assert_eq!(prims[0].params[0], 0.0);
        assert_eq!(prims[0].fill_color, INK_SAVE_NOTICE_BG);
        approx_rect(prims[1].rect, viewport.map_rect(SAVE_RETURN_RECT));
        assert_eq!(prims[1].params[0], 0.0);
        assert_eq!(prims[1].fill_color, INK_SAVE_BTN_HOVER_BG);

        let texts: Vec<&str> = untextured
            .chrome_layer
            .text_items
            .iter()
            .map(|t| t.text.as_str())
            .collect();
        for line in SAVE_NOTICE_LINES {
            assert!(texts.contains(&line), "missing notice line: {line}");
        }
        assert!(texts.contains(&"结束"));
        assert!(!texts.iter().any(|t| t.contains("保存模式")));
        assert!(!texts.iter().any(|t| t.contains("读取模式")));
        assert!(!texts.contains(&"导入"));
        assert!(!texts.contains(&"导出"));

        // Textured (`Picture/endbutton.png` drawn in Pass 1): Pass 4 omits the fallback button.
        let textured = build_ui_overlay_with_chrome(
            &overlay,
            &cfg,
            &[],
            false,
            viewport,
            None,
            ChromeContext {
                on_title: false,
                save_grid_open: true,
                save_grid_loading: false,
                save_return_textured: true,
                ..ChromeContext::default()
            },
        );
        assert_eq!(textured.chrome_layer.sdf_batches[0].primitives.len(), 1);
        assert_eq!(textured.chrome_layer.text_items.len(), 6);
        assert!(!textured.text_items.iter().any(|t| t.text == "结束"));

        // Clean-view hides save-grid chrome completely.
        let clean = build_ui_overlay_with_chrome(
            &overlay,
            &cfg,
            &[],
            false,
            viewport,
            None,
            ChromeContext {
                on_title: false,
                save_grid_open: true,
                clean_view: true,
                ..ChromeContext::default()
            },
        );
        assert!(clean.is_empty());
    }

    #[test]
    fn title_save_grid_renders_notice_and_side_by_side_import_export_buttons() {
        let overlay = OverlayState::new();
        let cfg = FrontendConfig::default();
        let viewport = ViewportTransform::new([2048, 1152], [0.0, 0.0], 2.0);

        let title_grid = build_ui_overlay_with_chrome(
            &overlay,
            &cfg,
            &[],
            false,
            viewport,
            None,
            ChromeContext {
                on_title: true,
                save_grid_open: true,
                save_grid_loading: true,
                save_import_hovered: true,
                save_export_hovered: false,
                ..ChromeContext::default()
            },
        );
        assert_eq!(title_grid.chrome_layer.sdf_batches.len(), 1);
        let prims = &title_grid.chrome_layer.sdf_batches[0].primitives;
        assert_eq!(prims.len(), 3);
        approx_rect(prims[0].rect, viewport.map_rect(SAVE_NOTICE_RECT));
        approx_rect(prims[1].rect, viewport.map_rect(SAVE_IMPORT_RECT));
        approx_rect(prims[2].rect, viewport.map_rect(SAVE_EXPORT_RECT));
        for prim in prims {
            assert_eq!(prim.params[0], 0.0);
        }
        assert_eq!(prims[1].fill_color, INK_SAVE_BTN_HOVER_BG);
        assert_eq!(prims[2].fill_color, INK_SAVE_BTN_BG);

        let texts: Vec<&str> = title_grid
            .chrome_layer
            .text_items
            .iter()
            .map(|t| t.text.as_str())
            .collect();
        for line in SAVE_NOTICE_LINES {
            assert!(texts.contains(&line));
        }
        assert!(texts.contains(&"导入"));
        assert!(texts.contains(&"导出"));
        assert!(!texts.contains(&"导入存档"));
        assert!(!texts.contains(&"导出存档"));
        assert!(!texts.contains(&"结束"));
        assert!(!texts.iter().any(|t| t.contains("读取模式")));
    }

    #[test]
    fn modal_over_save_grid_orders_chrome_layer_beneath_modal_base_layer() {
        let mut overlay = OverlayState::new();
        overlay.modal = Some(ModalState::new(ModalKind::OverwriteSave {
            slot: 2,
            label: "存档槽 02".to_owned(),
        }));
        let cfg = FrontendConfig::default();
        let viewport = ViewportTransform::identity();

        let frame = build_ui_overlay_with_chrome(
            &overlay,
            &cfg,
            &[],
            false,
            viewport,
            None,
            ChromeContext {
                on_title: false,
                save_grid_open: true,
                save_return_textured: true,
                ..ChromeContext::default()
            },
        );
        let layers = frame.ordered_layers();
        assert_eq!(
            layers.len(),
            2,
            "expected chrome_layer followed by base_layer"
        );
        assert!(layers[0].text_items.iter().any(|t| t.text == "烦请注意："));
        assert!(layers[1].text_items.iter().any(|t| t.text == "存档槽 2"));
        // Modal scrim is the first primitive of layer 1, dimming layer 0 cleanly.
        assert_eq!(layers[1].sdf_batches[0].primitives[0].fill_color, INK_SCRIM);
    }

    #[test]
    fn append_gamepad_cursor_emits_double_ring_reticle_and_skips_zero_alpha() {
        let viewport = ViewportTransform::new([2048, 1152], [0.0, 0.0], 2.0);

        let mut hidden = UiOverlayFrame::default();
        append_gamepad_cursor(&mut hidden, [512.0, 288.0], 0.0, false, viewport);
        append_gamepad_cursor(&mut hidden, [512.0, 288.0], -0.5, false, viewport);
        append_gamepad_cursor(&mut hidden, [512.0, 288.0], f32::NAN, false, viewport);
        assert!(hidden.is_empty());

        let mut idle = UiOverlayFrame::default();
        append_gamepad_cursor(&mut idle, [512.0, 288.0], 1.0, false, viewport);
        assert_eq!(idle.sdf_batches.len(), 1);
        let idle_prims = &idle.sdf_batches[0].primitives;
        assert_eq!(idle_prims.len(), 4);
        assert_eq!(idle_prims[0].params[3], SdfPrimitive::SHAPE_RING);
        assert_eq!(idle_prims[1].params[3], SdfPrimitive::SHAPE_RING);
        assert_eq!(idle_prims[2].params[3], SdfPrimitive::SHAPE_CIRCLE);
        assert_eq!(idle_prims[3].params[3], SdfPrimitive::SHAPE_CIRCLE);
        assert!((idle_prims[0].border_color[3] - 0.86).abs() < 1e-4);
        assert!((idle_prims[1].border_color[3] - 0.98).abs() < 1e-4);

        let mut pressed = UiOverlayFrame::default();
        append_gamepad_cursor(&mut pressed, [512.0, 288.0], 0.5, true, viewport);
        let pressed_prims = &pressed.sdf_batches[0].primitives;
        // Pressed ring shrinks (8.5 vs 10.5 logical px) and scales alpha by 0.5.
        assert!(pressed_prims[0].params[0] < idle_prims[0].params[0]);
        assert!(pressed_prims[1].params[0] < idle_prims[1].params[0]);
        assert!((pressed_prims[0].border_color[3] - 0.86 * 0.5).abs() < 1e-4);
        assert!((pressed_prims[1].border_color[3] - 0.98 * 0.5).abs() < 1e-4);
        assert!((pressed_prims[2].fill_color[3] - 0.86 * 0.5).abs() < 1e-4);
        assert!((pressed_prims[3].fill_color[3] - 0.98 * 0.5).abs() < 1e-4);
    }

    #[test]
    fn ordered_layers_separate_chrome_base_floating_and_top_reticle() {
        let mut overlay = OverlayState::new();
        overlay.modal = Some(ModalState::new(ModalKind::ConfirmReturnToTitle));
        overlay.show_toast("保存成功", 2.0);
        let cfg = FrontendConfig::default();
        let viewport = ViewportTransform::identity();

        // Save-grid chrome (Layer 0) + Modal (Layer 1) + Toast (Layer 2) + touch ripple (Layer 3).
        let mut frame = build_ui_overlay_with_chrome(
            &overlay,
            &cfg,
            &[],
            false,
            viewport,
            Some(([400.0, 300.0], 0.25)),
            ChromeContext {
                save_grid_open: true,
                save_grid_loading: false,
                ..ChromeContext::default()
            },
        );
        // Simulate external QuickDock append into flat fields (routed into floating Layer 2).
        frame
            .sdf_batches
            .push(SdfBatch::new(vec![SdfPrimitive::circle(
                [960.0, 120.0],
                12.0,
                INK_PANEL_BG,
            )]));
        frame
            .text_items
            .push(TextItem::new("工具", [940.0, 110.0, 48.0, 24.0], 15.0));
        // Gamepad virtual reticle must land in Layer 3 above chrome, modal, and floating text.
        append_gamepad_cursor(&mut frame, [512.0, 288.0], 1.0, false, viewport);

        let layers = frame.ordered_layers();
        assert_eq!(
            layers.len(),
            4,
            "expected chrome + base + floating + top layers"
        );
        assert!(layers[0].text_items.iter().any(|t| t.text == "烦请注意："));
        assert!(layers[1]
            .text_items
            .iter()
            .any(|t| t.text == "返回标题画面？"));
        assert!(layers[2].text_items.iter().any(|t| t.text == "保存成功"));
        assert!(layers[2].text_items.iter().any(|t| t.text == "工具"));
        assert!(layers[3].text_items.is_empty());
        assert_eq!(layers[3].sdf_batches.len(), 2); // touch ripple + gamepad cursor
    }

    #[test]
    fn toast_shifts_above_bottom_inset_and_truncates_overlong_text() {
        let mut overlay = OverlayState::new();
        let long_msg = format!("导出失败：{}SaveData01.sav", "超长路径目录/".repeat(20));
        overlay.show_toast(long_msg, 2.0);
        let viewport = ViewportTransform::identity();

        let frame = build_ui_overlay_with_insets(
            &overlay,
            &FrontendConfig::default(),
            &[],
            false,
            viewport,
            None,
            ChromeContext::default(),
            [24.0, 0.0, 24.0, 48.0],
        );

        let pill = frame.floating_layer.sdf_batches[0].primitives[0];
        // Shifted upward by bottom_inset (48 px): 524 - 48 = 476.
        assert!((pill.rect[1] - (TOAST_BASE_Y - 48.0)).abs() < 1e-3);
        // Width stays safely within horizontal safe-area margins.
        assert!(pill.rect[2] <= TOAST_MAX_W + 1e-3);
        assert!(pill.rect[0] >= 0.0 && pill.rect[0] + pill.rect[2] <= LOGICAL_W as f32);

        let text = &frame.floating_layer.text_items[0];
        assert!(
            text.text.ends_with('…'),
            "expected trailing ellipsis for overlong toast, got: {}",
            text.text
        );
        assert!(text.rect[0] >= pill.rect[0]);
        assert!(text.rect[0] + text.rect[2] <= pill.rect[0] + pill.rect[2]);

        // Huge or non-finite bottom inset clamps cleanly inside viewport.
        let clamped = build_ui_overlay_with_insets(
            &overlay,
            &FrontendConfig::default(),
            &[],
            false,
            viewport,
            None,
            ChromeContext::default(),
            [0.0, 0.0, 0.0, 10_000.0],
        );
        assert!(
            (clamped.floating_layer.sdf_batches[0].primitives[0].rect[1] - TOAST_MIN_Y).abs()
                < 1e-3
        );
    }

    #[test]
    fn backlog_clips_text_and_scissor_clear_of_scrollbar_track() {
        let long_line =
            "这是一段非常长的对话内容用于测试消息回顾在超过显示宽度时不会覆盖右侧滚动条轨道。"
                .repeat(3);
        let history = vec![Message {
            text: long_line,
            face: None,
            frames: 1,
        }];
        let mut overlay = OverlayState::new();
        overlay.backlog.open = true;
        overlay.backlog.visible_rows = 12;

        let viewport = ViewportTransform::new([2048, 1152], [0.0, 0.0], 2.0);
        let frame = build_ui_overlay(
            &overlay,
            &FrontendConfig::default(),
            &history,
            false,
            viewport,
            None,
        );

        let track_left_px = viewport.map_pt(BACKLOG_SCROLL_TRACK_RECT.x, 0.0)[0];
        let clip = frame.sdf_batches[1]
            .clip
            .expect("backlog clipped batch must have scissor");
        assert!(
            (clip[0] + clip[2]) as f32 <= track_left_px,
            "backlog scissor clip must stay left of scrollbar track"
        );

        let entry_item = frame
            .text_items
            .iter()
            .find(|t| t.text.starts_with("这是一段"))
            .expect("expected backlog entry text item");
        assert!(
            entry_item.rect[0] + entry_item.rect[2] < track_left_px,
            "backlog text rect must not overlap scrollbar track"
        );
        assert!(
            entry_item.text.ends_with('…'),
            "expected overlong backlog line to truncate cleanly"
        );
    }

    #[test]
    fn modal_truncates_ultra_long_file_paths_with_middle_ellipsis() {
        let viewport = ViewportTransform::identity();
        let long_path = format!(
            concat!("C:/", "Users/", "player/Documents/{}/SaveData01.sav"),
            "very_long_directory_segment/".repeat(8)
        );

        // 1. SelectSavImportTarget keeps "文件：" prefix and filename tail.
        let mut select_overlay = OverlayState::new();
        select_overlay.modal = Some(ModalState::new(ModalKind::SelectSavImportTarget {
            source_path: PathBuf::from(format!("{}_SaveData01.sav", "cloud_backup_".repeat(12))),
            target_index: 1,
        }));
        let select_frame = build_ui_overlay(
            &select_overlay,
            &FrontendConfig::default(),
            &[],
            false,
            viewport,
            None,
        );
        let select_body = select_frame
            .text_items
            .iter()
            .find(|t| t.text.starts_with("文件："))
            .expect("select modal body");
        assert!(select_body.text.contains('…'));
        assert!(select_body.text.contains("SaveData01.sav"));

        // 2. Single-line SaveTransferDone truncates ultra-long path with middle ellipsis.
        let mut single_overlay = OverlayState::new();
        single_overlay.modal = Some(ModalState::new(ModalKind::SaveTransferDone {
            title: "导出完成".to_owned(),
            detail: format!("已导出到 {long_path}"),
            can_restart: false,
        }));
        let single_frame = build_ui_overlay(
            &single_overlay,
            &FrontendConfig::default(),
            &[],
            false,
            viewport,
            None,
        );
        let single_body = single_frame
            .text_items
            .iter()
            .find(|t| t.text.starts_with("已导出到 "))
            .expect("single-line modal body");
        assert!(single_body.text.contains('…'));
        assert!(single_body.text.ends_with("SaveData01.sav"));

        // 3. Multi-line SaveTransferDone truncates ultra-long path line while preserving header line.
        let mut multi_overlay = OverlayState::new();
        multi_overlay.modal = Some(ModalState::new(ModalKind::SaveTransferDone {
            title: "导入完成".to_owned(),
            detail: format!("已导入 2 个存档。\n源路径：{long_path}"),
            can_restart: true,
        }));
        let multi_frame = build_ui_overlay(
            &multi_overlay,
            &FrontendConfig::default(),
            &[],
            false,
            viewport,
            None,
        );
        let multi_body = multi_frame
            .text_items
            .iter()
            .find(|t| t.text.starts_with("已导入 2 个存档。"))
            .expect("multi-line modal body");
        assert!(multi_body.text.contains('…'));
        assert!(multi_body.text.ends_with("SaveData01.sav"));
    }
}
