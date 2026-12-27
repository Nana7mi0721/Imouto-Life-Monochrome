//! Bridge between `wolf_game::Game` / `PagedAtlas` and `wolf_render::Renderer`.
//!
//! Collects each frame's scenery, picture quads, runtime choice overlay, native
//! message layout, pause cursor, whole-screen overlays, and top-bar AP gauge,
//! synchronizes dirty `PagedAtlas` pages to the renderer's GPU texture pool using
//! `v0.1.5` height tiering, rescales UVs to match uploaded tier dimensions, and
//! submits the Z-interleaved scene in one pass.

use std::collections::BTreeMap;
use std::time::Instant;

use wolf_game::atlas::{sprite_from_with, PagedSpriteQuad, TextQuad};
use wolf_game::choice;
use wolf_game::message::{self, Run as MessageRun};
use wolf_game::overlay::{OverlayLayer, ScreenOverlay as GameScreenOverlay};
use wolf_game::{Game, PagedAtlas};
use wolf_render::{
    BlendMode, LayeredText, PagedSprite, RenderError, Renderer, ScreenOverlay, SdfBatch,
    SpriteInstance, TextAlign, TextItem,
};

use crate::ui_render::build_logical_hud;

/// Maximum resident atlas page budget (lazily allocated; 24 gives transition headroom
/// during multi-layer cutscene handoffs without increasing steady-state page count).
pub const ATLAS_MAX_PAGES: usize = 24;

/// Draw order for the top-bar AP gauge SDF, matching `HUD_ACTION_PICTURE = 230`.
const HUD_ACTION_PICTURE_Z: i32 = 230;

/// Maximum retained byte capacity of the reusable atlas upload scratch buffer (4 MiB).
const SCRATCH_PIXELS_RETAIN_CAP: usize = 4 * 1024 * 1024;

/// Logic-frame interval between periodic `Renderer::trim_text_atlas()` sweeps when
/// no scene transition or atlas compaction has trimmed the glyph cache.
pub const PERIODIC_TEXT_TRIM_INTERVAL: u64 = 240;

/// Fixed width of standard (non-oversized) tiered GPU atlas textures.
pub const ATLAS_TEXTURE_WIDTH: u32 = 1024;

/// Lower height tier for standard (non-oversized) GPU atlas textures.
pub const ATLAS_TEXTURE_TIER_ROWS: u32 = 512;

/// Draw order for engine-owned menu chrome (choice panel/text, native message runs,
/// and pause cursor). Sits above every picture slot, including the `12xxx` save grid.
pub const UI_Z: i32 = 1_000_000;

/// Draw order for the save-page notice and in-game return button, matching Godot SAVE_NOTICE_Z.
pub const SAVE_NOTICE_Z: i32 = 99_990;

/// Retail asset path for the in-game save-page return-to-title arrow button.
pub const SAVE_RETURN_TEXTURE_FILE: &str = "Picture/endbutton.png";

/// Internal negative picture slot ID used when packing the save-page return button sprite.
pub const SAVE_RETURN_SPRITE_SLOT: i32 = -100_001;

/// Draw-order Z coordinate for a WOLF picture slot, matching `wolf-gdext`.
///
/// Picture slots `2998` (engine hand cursor) and `2999` (script pointer) ride above
/// engine UI chrome at `UI_Z + 100`; every other slot draws in picture-number order.
#[must_use]
pub const fn sprite_z(picture_number: i32) -> i32 {
    if matches!(picture_number, 2998 | 2999) {
        UI_Z + 100
    } else {
        picture_number
    }
}

/// Returns `true` for picture slots hidden during clean-view mode (`H` / hide UI):
/// pause cursor (`-100_000`), native `101` frame/face (`19500..=19503`), and
/// CE270 balloon window/face/nameplate/body (`36000..=36015`).
#[must_use]
pub const fn is_hidden_ui_slot(number: i32) -> bool {
    matches!(
        number,
        message::CURSOR_SLOT | 19_500..=19_503 | 36_000..=36_015
    )
}

/// Computes the GPU upload dimensions for an atlas page matching `v0.1.5` tiering.
///
/// Oversized dedicated pages upload at their exact content size (clamped to `>= 1`),
/// while shared shelf pages snap to `1024x512` (`content_h <= 512`) or `1024x1024`
/// (`content_h > 512`) so growing shelves update resident GPU textures in place.
#[must_use]
pub const fn upload_tier_size(content_size: [u32; 2], is_oversized: bool) -> [u32; 2] {
    let [w, h] = content_size;
    if is_oversized {
        [if w == 0 { 1 } else { w }, if h == 0 { 1 } else { h }]
    } else {
        let tier_h = if h <= ATLAS_TEXTURE_TIER_ROWS {
            ATLAS_TEXTURE_TIER_ROWS
        } else {
            ATLAS_TEXTURE_WIDTH
        };
        [ATLAS_TEXTURE_WIDTH, tier_h]
    }
}

/// Rescales normalised UVs from `PagedAtlas`'s backing `page_size` into the
/// coordinate space of the uploaded GPU texture `uploaded_size`.
///
/// Standard `1024x1024` shelf pages uploaded at the `1024x512` tier keep UVs
/// normalised to `1024` in `PagedAtlas`; scaling `v` by `1024 / 512 = 2.0` maps
/// sampling back to the exact packed pixel rows in the GPU texture.
#[must_use]
pub fn rescale_uv(uv: [f32; 4], page_size: [u32; 2], uploaded_size: Option<[u32; 2]>) -> [f32; 4] {
    let Some([uw, uh]) = uploaded_size else {
        return uv;
    };
    if uw == 0 || uh == 0 || (uw == page_size[0] && uh == page_size[1]) {
        return uv;
    }
    let sx = page_size[0] as f32 / uw as f32;
    let sy = page_size[1] as f32 / uh as f32;
    [uv[0] * sx, uv[1] * sy, uv[2] * sx, uv[3] * sy]
}

/// Converts a `wolf_game` whole-screen overlay into the `wolf_render` representation.
#[must_use]
pub const fn convert_screen_overlay(overlay: GameScreenOverlay) -> ScreenOverlay {
    match overlay.layer {
        OverlayLayer::Colour(rgb) => ScreenOverlay::colour(rgb, overlay.alpha),
        OverlayLayer::FrozenFrame => ScreenOverlay::frozen(overlay.alpha),
    }
}

/// Converts one `PagedSpriteQuad` into a `wolf_render::PagedSprite` at `z`.
#[must_use]
pub fn paged_sprite_from_quad(
    entry: &PagedSpriteQuad,
    z: i32,
    uploaded_size: Option<[u32; 2]>,
) -> PagedSprite {
    let quad = entry.quad;
    let uv = rescale_uv(quad.uv, entry.page_size, uploaded_size);
    let instance = SpriteInstance {
        rect: quad.rect,
        uv,
        tint: [quad.tint[0], quad.tint[1], quad.tint[2], quad.alpha],
    };
    PagedSprite {
        page: entry.page,
        blend: BlendMode::from_wolf(quad.blend),
        z,
        instance,
    }
}

/// Converts one `wolf_game::atlas::TextQuad` into a `wolf_render::LayeredText` at `z`.
///
/// Keeps the quad's logical `rect` and `z` unchanged so `Renderer` can apply its
/// Pass 2.5 occlusion guard without touching `TextQuadKey` or Balloon contracts.
#[must_use]
pub fn layered_text_from_quad(text: &TextQuad, default_font_px: f32, z: i32) -> LayeredText {
    let size_px = if text.font_px > 0.0 {
        text.font_px
    } else {
        default_font_px
    };
    let mut item = TextItem::new(text.text.clone(), text.rect, size_px)
        .with_alpha(text.alpha)
        .with_align(TextAlign::Left)
        .with_colour(text.colour)
        .with_weight(text.weight);
    if text.outline {
        item = item.with_outline(2, [0, 0, 0]);
    }
    LayeredText { z, item }
}

/// Converts one native `101` message [`MessageRun`] into a `wolf_render::LayeredText` at [`UI_Z`].
#[must_use]
pub fn layered_text_from_message_run(run: &MessageRun) -> LayeredText {
    // One em of horizontal slack keeps cosmic-text from wrapping the final glyph.
    let mut rect = run.rect;
    rect[2] += run.font_px;
    let mut item = TextItem::new(run.text.clone(), rect, run.font_px)
        .with_alpha(1.0)
        .with_align(TextAlign::Left)
        .with_colour(run.colour.unwrap_or(message::DEFAULT_COLOUR))
        .with_weight(700);
    if run.outline {
        item = item.with_outline(2, [0, 0, 0]);
    }
    LayeredText { z: UI_Z, item }
}

/// Builds the logical-pass SDF batch for the top-bar action-point gauge.
///
/// Delegates to [`crate::ui_render::build_logical_hud`] so there is a single
/// canonical AP gauge implementation across the shell.
#[must_use]
pub fn ap_gauge_batch(current: i32, maximum: i32) -> SdfBatch {
    build_logical_hud(Some((current, maximum.max(1))), false)
        .into_iter()
        .next()
        .unwrap_or_else(|| SdfBatch::new(Vec::new()))
}

/// Drains atlas pack warnings into `diagnostics` and logs rate-limited notices.
///
/// Emits a stderr notice on the first occurrence (`seen == 1`) and every 60th
/// occurrence thereafter (`seen.is_multiple_of(60)`), returning the drained messages.
pub fn drain_atlas_warnings_into(
    atlas: &mut PagedAtlas,
    diagnostics: &mut BTreeMap<String, u64>,
) -> Vec<String> {
    let warnings = atlas.take_warnings();
    for warning in &warnings {
        let count = diagnostics.entry(warning.clone()).or_insert(0);
        *count += 1;
        let seen = *count;
        if seen == 1 || seen.is_multiple_of(60) {
            #[cfg(not(test))]
            eprintln!("[wolf-shell] {warning} (x{seen})");
            #[cfg(test)]
            let _ = (warning, seen);
        }
    }
    warnings
}

/// Per-frame timing and upload statistics produced by [`RenderBridge::prepare_frame`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FramePerfSample {
    /// Time spent synchronizing dirty atlas pages to the GPU, in microseconds.
    pub atlas_sync_us: u64,
    /// Number of atlas pages uploaded via `Renderer::set_atlas_page` this frame.
    pub uploaded_pages: u32,
    /// Number of pages whose GPU texture was freshly allocated or resized.
    pub page_rebuilds: u32,
    /// Total `PagedSprite` instances submitted to the renderer.
    pub sprite_count: usize,
    /// Total `LayeredText` items submitted to the renderer.
    pub text_count: usize,
    /// True when `renderer.is_device_lost()` was set and GPU submission was skipped
    /// so the outer app loop can rebuild [`Renderer`] and call [`RenderBridge::on_renderer_rebuilt`].
    pub device_lost: bool,
    /// True when `Picture/endbutton.png` was successfully packed for the in-game
    /// save-grid return-to-title button on this frame.
    pub save_return_textured: bool,
}

/// Read-only memory usage snapshot for [`RenderBridge`] GPU/CPU atlas state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderBridgeMemoryStats {
    /// Number of non-empty GPU atlas textures currently resident.
    pub live_gpu_pages: usize,
    /// Estimated resident GPU atlas texture bytes (RGBA8).
    pub gpu_atlas_bytes: usize,
    /// Total CPU RGBA8 backing bytes currently retained across all atlas pages.
    pub cpu_atlas_pixel_bytes: usize,
    /// Number of active dedicated oversized pages.
    pub oversized_pages: usize,
    /// Allocated capacity in bytes of the reusable upload scratch buffer.
    pub scratch_pixels_cap: usize,
}

/// Persistent per-session bridge owning the multi-page CPU atlas and frame scratch buffers.
pub struct RenderBridge {
    atlas: PagedAtlas,
    last_scene_epoch: u64,
    last_atlas_revision: u64,
    pending_gpu_clear: bool,
    needs_renderer_rebuild: bool,
    save_return_textured: bool,
    frames_since_text_trim: u64,
    trimmed_text_this_frame: bool,
    uploaded_revisions: Vec<u64>,
    uploaded_sizes: Vec<[u32; 2]>,
    scratch_pixels: Vec<u8>,
    scratch_pic_quads: Vec<PagedSpriteQuad>,
    scratch_raw_sprites: Vec<(PagedSpriteQuad, i32)>,
    scratch_sprites: Vec<PagedSprite>,
    scratch_texts: Vec<LayeredText>,
    scratch_overlays: Vec<ScreenOverlay>,
    warning_counts: BTreeMap<String, u64>,
}

impl Default for RenderBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderBridge {
    /// Creates a new bridge with a `PagedAtlas` configured for [`ATLAS_MAX_PAGES`].
    #[must_use]
    pub fn new() -> Self {
        let mut atlas = PagedAtlas::new();
        atlas.set_max_pages(ATLAS_MAX_PAGES);
        Self {
            atlas,
            last_scene_epoch: 0,
            last_atlas_revision: 0,
            pending_gpu_clear: true,
            needs_renderer_rebuild: false,
            save_return_textured: false,
            frames_since_text_trim: 0,
            trimmed_text_this_frame: false,
            uploaded_revisions: Vec::new(),
            uploaded_sizes: Vec::new(),
            scratch_pixels: Vec::new(),
            scratch_pic_quads: Vec::new(),
            scratch_raw_sprites: Vec::new(),
            scratch_sprites: Vec::new(),
            scratch_texts: Vec::new(),
            scratch_overlays: Vec::new(),
            warning_counts: BTreeMap::new(),
        }
    }

    /// Borrows the managed multi-page atlas.
    #[must_use]
    pub fn atlas(&self) -> &PagedAtlas {
        &self.atlas
    }

    /// Mutably borrows the managed multi-page atlas.
    pub fn atlas_mut(&mut self) -> &mut PagedAtlas {
        &mut self.atlas
    }

    /// Updates the maximum resident page count of the underlying [`PagedAtlas`].
    pub fn set_atlas_max_pages(&mut self, max_pages: usize) {
        self.atlas.set_max_pages(max_pages);
    }

    /// Session-cumulative atlas warning counts observed by this bridge.
    #[must_use]
    pub fn warning_counts(&self) -> &BTreeMap<String, u64> {
        &self.warning_counts
    }

    /// Read-only memory usage snapshot for atlas GPU/CPU allocations and scratch buffers.
    #[must_use]
    pub fn memory_stats(&self) -> RenderBridgeMemoryStats {
        let atlas_stats = self.atlas.memory_stats();
        let mut live_gpu_pages = 0usize;
        let mut gpu_atlas_bytes = 0usize;
        for &size in &self.uploaded_sizes {
            if size[0] > 0 && size[1] > 0 {
                live_gpu_pages += 1;
                gpu_atlas_bytes = gpu_atlas_bytes.saturating_add(
                    (size[0] as usize)
                        .saturating_mul(size[1] as usize)
                        .saturating_mul(4),
                );
            }
        }
        RenderBridgeMemoryStats {
            live_gpu_pages,
            gpu_atlas_bytes,
            cpu_atlas_pixel_bytes: atlas_stats.cpu_atlas_pixel_bytes,
            oversized_pages: atlas_stats.oversized_pages,
            scratch_pixels_cap: self.scratch_pixels.capacity(),
        }
    }

    /// Returns `true` when the last [`Self::prepare_frame`] observed a lost GPU
    /// device and skipped submission until the caller rebuilds [`Renderer`].
    #[must_use]
    pub const fn needs_renderer_rebuild(&self) -> bool {
        self.needs_renderer_rebuild
    }

    /// Returns `true` when the last [`Self::prepare_frame`] packed `Picture/endbutton.png`
    /// for the in-game save-grid return-to-title button.
    #[must_use]
    pub const fn save_return_textured(&self) -> bool {
        self.save_return_textured
    }

    /// Number of rendered frames elapsed since the last `Renderer::trim_text_atlas()` call.
    #[must_use]
    pub const fn frames_since_text_trim(&self) -> u64 {
        self.frames_since_text_trim
    }

    /// Shrinks the reusable atlas upload scratch buffer back to at most 4 MiB after
    /// transient oversized uploads or suspension.
    pub fn shrink_scratch_pixels(&mut self) {
        if self.scratch_pixels.capacity() > SCRATCH_PIXELS_RETAIN_CAP {
            self.scratch_pixels.clear();
            self.scratch_pixels.shrink_to(SCRATCH_PIXELS_RETAIN_CAP);
            if self.scratch_pixels.capacity() > SCRATCH_PIXELS_RETAIN_CAP {
                self.scratch_pixels = Vec::new();
            }
        }
    }

    fn trim_text_atlas(&mut self, renderer: &mut Renderer) {
        renderer.trim_text_atlas();
        self.frames_since_text_trim = 0;
        self.trimmed_text_this_frame = true;
    }

    fn trim_text_atlas_if_dirty(&mut self, renderer: &mut Renderer) {
        let _ = renderer.trim_text_atlas_if_dirty();
        self.frames_since_text_trim = 0;
        self.trimmed_text_this_frame = true;
    }

    /// Resets CPU atlas state and GPU upload tracking after the caller rebuilds
    /// [`Renderer`] following a `DeviceLost` event.
    pub fn on_renderer_rebuilt(&mut self) {
        self.atlas.clear_preserving_revision();
        self.uploaded_revisions.clear();
        self.uploaded_sizes.clear();
        self.last_atlas_revision = 0;
        self.pending_gpu_clear = true;
        self.needs_renderer_rebuild = false;
        self.save_return_textured = false;
        self.frames_since_text_trim = 0;
        self.trimmed_text_this_frame = false;
        self.shrink_scratch_pixels();
    }

    /// Recovers from a GPU `DeviceLost` event by dropping all CPU and GPU atlas
    /// pages while advancing revisions so the next frame repacks and re-uploads cleanly.
    pub fn on_device_lost(&mut self, renderer: &mut Renderer) {
        self.on_renderer_rebuilt();
        renderer.clear_atlas_pages();
        self.pending_gpu_clear = false;
        self.shrink_scratch_pixels();
    }

    /// Returns `true` when either Pass 1 logical text or Pass 4 shell UI text
    /// reported missing glyphs on the last presented frame.
    #[must_use]
    pub fn has_missing_glyphs(&self, renderer: &Renderer) -> bool {
        renderer.has_missing_glyphs()
    }

    /// Returns the deduplicated union of missing characters across Pass 1 logical
    /// text and Pass 4 shell UI text from the last presented frame.
    #[must_use]
    pub fn combined_missing_glyphs(&self, renderer: &Renderer) -> Vec<char> {
        renderer.combined_missing_glyphs()
    }

    /// Builds and submits one logical `1024x576` frame to `renderer`.
    ///
    /// When `clean_view` is `true`, hides text quads, choice overlays, native/balloon
    /// message frames, pause cursor, and the AP gauge while keeping scene artwork visible.
    ///
    /// If `renderer.is_device_lost()` is set, skips GPU submission without clearing the
    /// flag so the outer app loop can recreate `Renderer` and call [`Self::on_renderer_rebuilt`].
    pub fn prepare_frame(
        &mut self,
        game: &mut Game,
        renderer: &mut Renderer,
        clean_view: bool,
    ) -> FramePerfSample {
        // 1. Refuse to submit commands to a dead wgpu::Device; leave the device-lost
        //    flag intact for the app loop to detect and rebuild `Renderer`.
        if renderer.is_device_lost() {
            self.needs_renderer_rebuild = true;
            self.save_return_textured = false;
            return FramePerfSample {
                device_lost: true,
                ..FramePerfSample::default()
            };
        }
        self.needs_renderer_rebuild = false;

        // 2. Atlas frame clock + scene-change non-pinned page reclamation and text atlas trim.
        self.trimmed_text_this_frame = false;
        self.atlas.begin_frame();
        let scene_epoch = game.scene_epoch();
        if scene_epoch != self.last_scene_epoch {
            self.last_scene_epoch = scene_epoch;
            self.atlas.reclaim_non_pinned_pages();
            self.trim_text_atlas(renderer);
            self.shrink_scratch_pixels();
        }

        // 3. Snapshot the previously presented logical frame before overwriting it.
        if game.take_freeze_request() {
            renderer.freeze();
        }

        // 4. Collect scenery and picture quads into raw scratch list.
        self.scratch_raw_sprites.clear();
        if let Some(scenery) = game.scenery_quad_paged(&mut self.atlas) {
            let z = sprite_z(scenery.quad.number);
            self.scratch_raw_sprites.push((scenery, z));
        }

        self.scratch_pic_quads.clear();
        game.picture_quads_paged_into(&mut self.atlas, &mut self.scratch_pic_quads);
        for entry in self.scratch_pic_quads.drain(..) {
            if clean_view && is_hidden_ui_slot(entry.quad.number) {
                continue;
            }
            let z = sprite_z(entry.quad.number);
            self.scratch_raw_sprites.push((entry, z));
        }

        // 5. Collect engine UI chrome (choice panel/text, native message layout, pause cursor).
        let mut choice_texts: Vec<TextQuad> = Vec::new();
        let mut message_layout = None;
        if !clean_view {
            let choice_data = game.choices.as_ref().map(|_| {
                (
                    game.choice_cursor(),
                    game.choice_anchor(),
                    game.font_px(),
                    game.choice_touch_layout(),
                    game.choice_bottom_limit_y(),
                )
            });
            if let Some((cursor, (x, y), font_px, touch, bottom_limit_y)) = choice_data {
                let choices = game.choices.as_ref().expect("choice_data implies choices");
                if let Some((panel, rows)) = choice::overlay_at_sized_touch_paged(
                    &mut self.atlas,
                    &mut game.assets,
                    &choices.options,
                    cursor,
                    x,
                    y,
                    font_px,
                    touch,
                    bottom_limit_y,
                ) {
                    for entry in panel {
                        self.scratch_raw_sprites.push((entry, UI_Z));
                    }
                    choice_texts = rows;
                }
            }

            message_layout = game.rendered_message_layout();
            let cursor_data = message_layout.as_ref().and_then(|layout| {
                layout
                    .cursor
                    .map(|at| (at, game.messages.last().map_or(0, |msg| msg.frames)))
            });
            if let Some((at, frames)) = cursor_data {
                let frame = message::cursor_frame(frames);
                let src = [
                    0,
                    frame * message::CURSOR_FRAME_H,
                    message::CURSOR_FRAME_W,
                    message::CURSOR_FRAME_H,
                ];
                let dst = [
                    at[0],
                    at[1],
                    message::CURSOR_FRAME_W as f32,
                    message::CURSOR_FRAME_H as f32,
                ];
                if let Some(entry) = sprite_from_with(
                    &mut self.atlas,
                    &mut game.assets,
                    message::CURSOR_FILE,
                    message::CURSOR_SLOT,
                    src,
                    dst,
                    1.0,
                ) {
                    self.scratch_raw_sprites.push((entry, UI_Z));
                }
            }
        }

        // Pack the retail in-game save-page return-to-title arrow sprite above the
        // `12xxx` save grid (`SAVE_NOTICE_Z`) and below pointer slots `2998`/`2999`.
        let mut save_return_textured = false;
        if !clean_view && game.save_grid_open() && !game.on_title_screen() {
            if let Some((w, h)) = game.assets.texture_size(SAVE_RETURN_TEXTURE_FILE) {
                if w > 0 && h > 0 {
                    let rect = crate::ui_state::SAVE_RETURN_RECT;
                    if let Some(entry) = sprite_from_with(
                        &mut self.atlas,
                        &mut game.assets,
                        SAVE_RETURN_TEXTURE_FILE,
                        SAVE_RETURN_SPRITE_SLOT,
                        [0, 0, w, h],
                        [rect.x, rect.y, rect.w, rect.h],
                        1.0,
                    ) {
                        self.scratch_raw_sprites.push((entry, SAVE_NOTICE_Z));
                        save_return_textured = true;
                    }
                }
            }
        }
        self.save_return_textured = save_return_textured;

        // 6. Sync dirty atlas pages BEFORE converting sprite UVs so every page's
        //    uploaded tier dimensions are finalized in `self.uploaded_sizes`.
        let sync_started = Instant::now();
        let (uploaded_pages, page_rebuilds) = self.sync_atlas_pages(renderer);
        let atlas_sync_us = sync_started.elapsed().as_micros() as u64;

        if !self.trimmed_text_this_frame {
            self.frames_since_text_trim = self.frames_since_text_trim.saturating_add(1);
            if self.frames_since_text_trim >= PERIODIC_TEXT_TRIM_INTERVAL {
                self.trim_text_atlas_if_dirty(renderer);
            }
        }

        // 7. Convert raw quads into `PagedSprite` with tier-adjusted UVs.
        self.scratch_sprites.clear();
        for &(entry, z) in &self.scratch_raw_sprites {
            let uploaded_size = self.uploaded_sizes.get(entry.page as usize).copied();
            self.scratch_sprites
                .push(paged_sprite_from_quad(&entry, z, uploaded_size));
        }

        // 8. Collect text quads, choice rows, and native message runs into `LayeredText`.
        self.scratch_texts.clear();
        if !clean_view {
            let default_font_px = game.font_px();
            for text in game.text_quads() {
                self.scratch_texts.push(layered_text_from_quad(
                    &text,
                    default_font_px,
                    text.number,
                ));
            }
            for text in &choice_texts {
                self.scratch_texts
                    .push(layered_text_from_quad(text, default_font_px, UI_Z));
            }
            if let Some(layout) = &message_layout {
                for run in &layout.runs {
                    self.scratch_texts.push(layered_text_from_message_run(run));
                }
            }
        }

        // 9. Drain atlas warnings into game diagnostics and bridge history.
        let drained = drain_atlas_warnings_into(&mut self.atlas, &mut game.diagnostics);
        for warning in drained {
            *self.warning_counts.entry(warning).or_insert(0) += 1;
        }

        // 10. Submit top-bar AP gauge interleaved at z = 230 (matching HUD_ACTION_PICTURE
        //     and Godot `sprite < ap < text`), then submit paged scene and overlays.
        let hud_batches = build_logical_hud(game.hud_action_points(), clean_view);
        if hud_batches.is_empty() {
            renderer.clear_logical_sdf();
        } else {
            renderer.set_logical_sdf_at_z(HUD_ACTION_PICTURE_Z, &hud_batches);
        }

        renderer.draw_paged_scene(&self.scratch_sprites, &self.scratch_texts);

        self.scratch_overlays.clear();
        for overlay in game.screen_overlays() {
            self.scratch_overlays.push(convert_screen_overlay(overlay));
        }
        renderer.set_overlays(&self.scratch_overlays);

        FramePerfSample {
            atlas_sync_us,
            uploaded_pages,
            page_rebuilds,
            sprite_count: self.scratch_sprites.len(),
            text_count: self.scratch_texts.len(),
            device_lost: false,
            save_return_textured,
        }
    }

    fn handle_atlas_upload_error(
        &mut self,
        renderer: &mut Renderer,
        page: usize,
        rev: u64,
        err: RenderError,
    ) -> bool {
        let key = format!("atlas page {page} upload failed: {err}");
        let count = self.warning_counts.entry(key.clone()).or_insert(0);
        *count += 1;
        let seen = *count;
        if seen == 1 || seen.is_multiple_of(60) {
            eprintln!("[wolf-shell] {key} (x{seen})");
        }
        let non_retryable = matches!(
            err,
            RenderError::AtlasTooLarge { .. }
                | RenderError::AtlasSizeOverflow { .. }
                | RenderError::AtlasPageOutOfRange { .. }
                | RenderError::AtlasSizeMismatch { .. }
                | RenderError::ZeroSizedSurface
        );
        if non_retryable {
            renderer.release_atlas_page(page);
            self.uploaded_revisions[page] = rev;
            self.uploaded_sizes[page] = [0, 0];
            false
        } else {
            true
        }
    }

    fn sync_atlas_pages(&mut self, renderer: &mut Renderer) -> (u32, u32) {
        if self.pending_gpu_clear {
            renderer.clear_atlas_pages();
            self.uploaded_revisions.clear();
            self.uploaded_sizes.clear();
            self.pending_gpu_clear = false;
        }

        let total_rev = self.atlas.total_revision();
        if total_rev == self.last_atlas_revision {
            self.shrink_scratch_pixels();
            return (0, 0);
        }

        let page_count = self.atlas.page_count();
        if page_count == 0 {
            if !self.uploaded_revisions.is_empty() || renderer.atlas_page_count() > 0 {
                renderer.clear_atlas_pages();
                self.uploaded_revisions.clear();
                self.uploaded_sizes.clear();
                self.trim_text_atlas(renderer);
            }
            self.last_atlas_revision = total_rev;
            self.shrink_scratch_pixels();
            return (0, 0);
        }

        if self.uploaded_revisions.len() > page_count {
            // Page overflow reset shrunk active page count; release trailing GPU slots.
            renderer.truncate_atlas_pages(page_count);
            self.uploaded_revisions.truncate(page_count);
            self.uploaded_sizes.truncate(page_count);
            self.trim_text_atlas(renderer);
        } else if self.uploaded_revisions.len() < page_count {
            self.uploaded_revisions.resize(page_count, 0);
            self.uploaded_sizes.resize(page_count, [0, 0]);
        }

        let mut uploaded_pages = 0u32;
        let mut page_rebuilds = 0u32;
        let mut had_error = false;

        for page in 0..page_count {
            let rev = self.atlas.page_revision(page);
            let content_size = self.atlas.page_content_size(page);
            if content_size[0] == 0 || content_size[1] == 0 {
                if self.uploaded_sizes[page] != [0, 0] || renderer.atlas_page_size(page).is_some() {
                    renderer.release_atlas_page(page);
                }
                self.uploaded_revisions[page] = rev;
                self.uploaded_sizes[page] = [0, 0];
                continue;
            }
            if rev == 0 || rev == self.uploaded_revisions[page] {
                continue;
            }
            if !self.atlas.page_has_pixels(page) {
                continue;
            }

            let is_oversized = self.atlas.page_is_oversized(page);
            let prev_size = self.uploaded_sizes[page];
            let target = upload_tier_size(content_size, is_oversized);

            // Non-oversized shared pages with an unchanged GPU tier upload only dirty rows
            // via `set_atlas_page_rows`; atlas sampling uses Nearest filtering so unreachable
            // tail rows on LRU-reused pages never bleed into active sprite UVs.
            let mut uploaded_partial = false;
            if !self.pending_gpu_clear
                && !is_oversized
                && prev_size == target
                && renderer.atlas_page_size(page) == Some(target)
            {
                if let Some((y0, y1)) = self.atlas.page_dirty_rows(page) {
                    if y0 < y1 && y1 <= target[1] {
                        let row_count = y1 - y0;
                        if let Some(row_bytes) = (target[0] as usize)
                            .checked_mul(row_count as usize)
                            .and_then(|px| px.checked_mul(4))
                        {
                            self.scratch_pixels.resize(row_bytes, 0);
                            if self.atlas.copy_page_rows_pixels(
                                page,
                                target[0],
                                y0,
                                row_count,
                                &mut self.scratch_pixels[..row_bytes],
                            ) {
                                uploaded_partial = true;
                                match renderer.set_atlas_page_rows(
                                    page,
                                    &self.scratch_pixels[..row_bytes],
                                    target[0],
                                    y0,
                                    row_count,
                                ) {
                                    Ok(()) => {
                                        self.uploaded_revisions[page] = rev;
                                        uploaded_pages += 1;
                                        let _ = self.atlas.ack_page_uploaded(page, rev);
                                    }
                                    Err(err) => {
                                        if self.handle_atlas_upload_error(renderer, page, rev, err)
                                        {
                                            had_error = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if uploaded_partial {
                continue;
            }

            let Some(bytes) = (target[0] as usize)
                .checked_mul(target[1] as usize)
                .and_then(|px| px.checked_mul(4))
            else {
                renderer.release_atlas_page(page);
                self.uploaded_revisions[page] = rev;
                self.uploaded_sizes[page] = [0, 0];
                continue;
            };
            if self.scratch_pixels.len() < bytes {
                self.scratch_pixels.resize(bytes, 0);
            }
            if !self
                .atlas
                .copy_page_content_pixels(page, target, &mut self.scratch_pixels[..bytes])
            {
                had_error = true;
                continue;
            }

            match renderer.set_atlas_page(page, &self.scratch_pixels[..bytes], target[0], target[1])
            {
                Ok(()) => {
                    if prev_size != target {
                        page_rebuilds += 1;
                    }
                    self.uploaded_revisions[page] = rev;
                    self.uploaded_sizes[page] = target;
                    uploaded_pages += 1;
                    let _ = self.atlas.ack_page_uploaded(page, rev);
                }
                Err(err) => {
                    if self.handle_atlas_upload_error(renderer, page, rev, err) {
                        had_error = true;
                    }
                }
            }
        }

        if !had_error {
            self.last_atlas_revision = total_rev;
        }
        self.shrink_scratch_pixels();
        (uploaded_pages, page_rebuilds)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use wolf_game::assets::ImageData;
    use wolf_game::atlas::{PagedSpriteQuad, SpriteQuad, TextQuad};
    use wolf_game::message::{self, Run as MessageRun};
    use wolf_game::overlay::{OverlayLayer, ScreenOverlay as GameScreenOverlay};
    use wolf_game::PagedAtlas;
    use wolf_render::{BlendMode, Outline, OverlayKind, TextAlign};

    use super::{
        ap_gauge_batch, convert_screen_overlay, drain_atlas_warnings_into, is_hidden_ui_slot,
        layered_text_from_message_run, layered_text_from_quad, paged_sprite_from_quad, rescale_uv,
        sprite_z, upload_tier_size, ATLAS_MAX_PAGES, SAVE_NOTICE_Z, UI_Z,
    };

    #[test]
    fn sprite_z_elevates_pointer_slots_above_ui_chrome() {
        assert_eq!(sprite_z(-20_000), -20_000);
        assert_eq!(sprite_z(0), 0);
        assert_eq!(sprite_z(12_000), 12_000);
        assert_eq!(sprite_z(2997), 2997);
        assert_eq!(sprite_z(2998), UI_Z + 100);
        assert_eq!(sprite_z(2999), UI_Z + 100);
        assert_eq!(sprite_z(3000), 3000);
    }

    #[test]
    fn save_notice_z_sits_between_save_grid_and_pointer_slots() {
        const {
            assert!(SAVE_NOTICE_Z > 12_999);
            assert!(SAVE_NOTICE_Z < sprite_z(2998));
            assert!(SAVE_NOTICE_Z < sprite_z(2999));
        }
    }

    #[test]
    fn hidden_ui_slots_match_clean_view_contract() {
        assert!(is_hidden_ui_slot(message::CURSOR_SLOT));
        assert!(is_hidden_ui_slot(19_500));
        assert!(is_hidden_ui_slot(19_503));
        assert!(!is_hidden_ui_slot(19_499));
        assert!(!is_hidden_ui_slot(19_504));
        assert!(is_hidden_ui_slot(36_000));
        assert!(is_hidden_ui_slot(36_015));
        assert!(!is_hidden_ui_slot(35_999));
        assert!(!is_hidden_ui_slot(36_016));
        assert!(!is_hidden_ui_slot(900));
    }

    #[test]
    fn convert_screen_overlay_maps_colour_and_frozen_variants() {
        let flash = convert_screen_overlay(GameScreenOverlay {
            layer: OverlayLayer::Colour([12, 34, 56]),
            alpha: 0.75,
        });
        assert_eq!(flash.kind, OverlayKind::Colour);
        assert_eq!(flash.colour, [12, 34, 56]);
        assert_eq!(flash.alpha, 0.75);

        let frozen = convert_screen_overlay(GameScreenOverlay {
            layer: OverlayLayer::FrozenFrame,
            alpha: 0.4,
        });
        assert_eq!(frozen.kind, OverlayKind::Frozen);
        assert_eq!(frozen.colour, [255, 255, 255]);
        assert_eq!(frozen.alpha, 0.4);
    }

    #[test]
    fn upload_tier_size_matches_v015_tiering() {
        // Oversized dedicated pages upload at exact content size (clamped >= 1).
        assert_eq!(upload_tier_size([1024, 576], true), [1024, 576]);
        assert_eq!(upload_tier_size([2048, 1152], true), [2048, 1152]);
        assert_eq!(upload_tier_size([0, 0], true), [1, 1]);

        // Regular shelf pages snap to 1024x512 (<= 512 rows) or 1024x1024 (> 512 rows).
        assert_eq!(upload_tier_size([256, 256], false), [1024, 512]);
        assert_eq!(upload_tier_size([1024, 512], false), [1024, 512]);
        assert_eq!(upload_tier_size([1024, 513], false), [1024, 1024]);
        assert_eq!(upload_tier_size([1024, 768], false), [1024, 1024]);
        assert_eq!(upload_tier_size([1024, 1024], false), [1024, 1024]);
    }

    #[test]
    fn rescale_uv_compensates_for_half_height_tier_upload() {
        // A sprite at y=64..192 on a 1024x1024 page has v=0.0625..0.1875.
        // Uploaded as 1024x512, those same pixel rows lie at v=0.125..0.375.
        let uv = [0.0, 64.0 / 1024.0, 0.5, 192.0 / 1024.0];
        let scaled = rescale_uv(uv, [1024, 1024], Some([1024, 512]));
        assert_eq!(scaled, [0.0, 64.0 / 512.0, 0.5, 192.0 / 512.0]);

        // Matching dimensions (full tier or oversized) leave UVs untouched.
        assert_eq!(rescale_uv(uv, [1024, 576], Some([1024, 576])), uv);
        assert_eq!(rescale_uv(uv, [1024, 1024], None), uv);
    }

    #[test]
    fn paged_sprite_and_text_conversions_preserve_style_and_blend() {
        let entry = PagedSpriteQuad {
            page: 2,
            page_size: [1024, 1024],
            quad: SpriteQuad {
                number: 100,
                rect: [10.0, 20.0, 300.0, 400.0],
                uv: [0.0, 0.0, 0.25, 0.25],
                alpha: 0.5,
                tint: [0.8, 0.6, 0.4],
                blend: 1,
            },
        };
        let sprite = paged_sprite_from_quad(&entry, sprite_z(100), Some([1024, 512]));
        assert_eq!(sprite.page, 2);
        assert_eq!(sprite.blend, BlendMode::Add);
        assert_eq!(sprite.z, 100);
        assert_eq!(sprite.instance.rect, [10.0, 20.0, 300.0, 400.0]);
        assert_eq!(sprite.instance.uv, [0.0, 0.0, 0.25, 0.5]);
        assert_eq!(sprite.instance.tint, [0.8, 0.6, 0.4, 0.5]);

        let tq = TextQuad {
            number: 230,
            text: "Test".to_owned(),
            rect: [482.0, 12.0, 120.0, 20.0],
            alpha: 0.9,
            font_px: 0.0,
            colour: [200, 210, 220],
            outline: true,
            weight: 400,
        };
        let layered = layered_text_from_quad(&tq, 20.0, 230);
        assert_eq!(layered.z, 230);
        assert_eq!(layered.item.size_px, 20.0);
        assert_eq!(layered.item.alpha, 0.9);
        assert_eq!(layered.item.align, TextAlign::Left);
        assert_eq!(layered.item.colour, [200, 210, 220]);
        assert_eq!(layered.item.weight, 400);
        assert_eq!(
            layered.item.outline,
            Some(Outline {
                width_px: 2,
                colour: [0, 0, 0],
            })
        );

        let run = MessageRun {
            text: "Hello".to_owned(),
            rect: [64.0, 410.0, 200.0, 23.0],
            font_px: 20.0,
            colour: None,
            outline: true,
        };
        let msg = layered_text_from_message_run(&run);
        assert_eq!(msg.z, UI_Z);
        assert_eq!(msg.item.rect, [64.0, 410.0, 220.0, 23.0]);
        assert_eq!(msg.item.colour, message::DEFAULT_COLOUR);
        assert_eq!(msg.item.weight, 700);
        assert!(msg.item.outline.is_some());
    }

    #[test]
    fn drain_atlas_warnings_into_accumulates_counts_and_clears_atlas_misses() {
        let mut atlas = PagedAtlas::new();
        atlas.set_max_pages(ATLAS_MAX_PAGES);
        let empty = ImageData {
            width: 0,
            height: 0,
            rgba: Vec::new(),
        };
        assert!(atlas.add("bad_empty", &empty).is_none());

        let mut diagnostics = BTreeMap::new();
        let first = drain_atlas_warnings_into(&mut atlas, &mut diagnostics);
        assert_eq!(first, vec!["atlas empty: bad_empty".to_owned()]);
        assert_eq!(diagnostics.get("atlas empty: bad_empty"), Some(&1));
        assert!(atlas.misses().is_empty());

        // Trigger the same miss again after draining; count increments to 2.
        assert!(atlas.add("bad_empty", &empty).is_none());
        let second = drain_atlas_warnings_into(&mut atlas, &mut diagnostics);
        assert_eq!(second.len(), 1);
        assert_eq!(diagnostics.get("atlas empty: bad_empty"), Some(&2));
    }

    #[test]
    fn ap_gauge_batch_omits_fill_when_empty_and_draws_fill_when_positive() {
        let empty = ap_gauge_batch(0, 60);
        assert_eq!(empty.primitives.len(), 1);
        let half = ap_gauge_batch(30, 60);
        assert_eq!(half.primitives.len(), 2);
        assert!(half.primitives[1].rect[2] > 80.0 && half.primitives[1].rect[2] < 83.0);
    }

    #[test]
    fn on_renderer_rebuilt_clears_atlas_and_tracking_preserving_revision() {
        let mut bridge = super::RenderBridge::new();
        assert!(!bridge.save_return_textured());
        let img = ImageData {
            width: 32,
            height: 32,
            rgba: vec![255u8; 32 * 32 * 4],
        };
        assert!(bridge.atlas_mut().add("k1", &img).is_some());
        let rev_before = bridge.atlas().total_revision();
        bridge.uploaded_revisions.push(1);
        bridge.uploaded_sizes.push([1024, 512]);
        bridge.needs_renderer_rebuild = true;
        bridge.save_return_textured = true;

        bridge.on_renderer_rebuilt();

        assert!(!bridge.needs_renderer_rebuild());
        assert!(!bridge.save_return_textured());
        assert!(bridge.atlas().is_empty());
        assert!(bridge.atlas().total_revision() > rev_before);
        assert!(bridge.uploaded_revisions.is_empty());
        assert!(bridge.uploaded_sizes.is_empty());
        assert!(bridge.pending_gpu_clear);
    }

    #[test]
    fn sync_atlas_pages_releases_reclaimed_and_truncated_gpu_slots() {
        let Ok(mut renderer) = wolf_render::Renderer::new_offscreen() else {
            return;
        };
        let mut bridge = super::RenderBridge::new();
        let cg = ImageData {
            width: 1024,
            height: 576,
            rgba: vec![128u8; 1024 * 576 * 4],
        };
        // Dedicated 1024x576 pages are non-pinned so reclaim_non_pinned_pages clears them.
        assert!(bridge.atlas_mut().add("cg_a", &cg).is_some());
        assert!(bridge.atlas_mut().add("cg_b", &cg).is_some());
        let (uploaded, _) = bridge.sync_atlas_pages(&mut renderer);
        assert_eq!(uploaded, 2);
        assert_eq!(renderer.atlas_page_count(), 2);

        // Reclaiming non-pinned pages zeroes their content_size; next sync must drop GPU slots.
        bridge.atlas_mut().reclaim_non_pinned_pages();
        let _ = bridge.sync_atlas_pages(&mut renderer);
        assert_eq!(
            renderer.atlas_page_count(),
            0,
            "reclaimed pages must release their GPU atlas slots"
        );
        assert!(bridge.uploaded_sizes.iter().all(|&sz| sz == [0, 0]));
    }

    #[test]
    fn scratch_pixels_shrinks_back_after_oversized_upload() {
        let Ok(mut renderer) = wolf_render::Renderer::new_offscreen() else {
            return;
        };
        let mut bridge = super::RenderBridge::new();
        let oversized = ImageData {
            width: 1024,
            height: 1280,
            rgba: vec![0x7Au8; 1024 * 1280 * 4],
        };
        assert!(bridge
            .atlas_mut()
            .add("oversized_5mb", &oversized)
            .is_some());

        let (uploaded, rebuilds) = bridge.sync_atlas_pages(&mut renderer);
        assert_eq!(uploaded, 1);
        assert_eq!(rebuilds, 1);
        assert!(
            bridge.memory_stats().scratch_pixels_cap <= super::SCRATCH_PIXELS_RETAIN_CAP,
            "scratch_pixels capacity must shrink back to <= 4 MiB, got {}",
            bridge.memory_stats().scratch_pixels_cap
        );
        assert_eq!(renderer.validation_error_count(), 0);
    }

    #[test]
    fn dirty_row_upload_reuses_gpu_texture_and_matches_full_render() {
        let Ok(mut renderer_partial) = wolf_render::Renderer::new_offscreen() else {
            return;
        };
        let Ok(mut renderer_full) = wolf_render::Renderer::new_offscreen() else {
            return;
        };

        let make_pattern = |w: u32, h: u32, r_bias: u8, g_bias: u8, b_bias: u8| -> ImageData {
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    rgba.push(r_bias.wrapping_add((x & 0x7F) as u8));
                    rgba.push(g_bias.wrapping_add((y & 0x7F) as u8));
                    rgba.push(b_bias);
                    rgba.push(255);
                }
            }
            ImageData {
                width: w,
                height: h,
                rgba,
            }
        };

        // Two 600x128 images share one non-pinned 1024x1024 page across two shelves
        // (y=0..128 and y=128..256), keeping the uploaded GPU tier fixed at 1024x512.
        let img1 = make_pattern(600, 128, 30, 80, 180);
        let img2 = make_pattern(600, 128, 190, 40, 70);

        let mut bridge_partial = super::RenderBridge::new();
        let slot1 = bridge_partial
            .atlas_mut()
            .add("shared_row_a", &img1)
            .expect("pack first shared image");
        let (uploaded_1, rebuilds_1) = bridge_partial.sync_atlas_pages(&mut renderer_partial);
        assert_eq!(uploaded_1, 1);
        assert_eq!(rebuilds_1, 1);

        let slot2 = bridge_partial
            .atlas_mut()
            .add("shared_row_b", &img2)
            .expect("pack second shared image");
        assert_eq!(slot1.page, slot2.page);
        assert_eq!(
            bridge_partial.atlas().page_dirty_rows(slot2.page as usize),
            Some((128, 256))
        );
        let (uploaded_2, rebuilds_2) = bridge_partial.sync_atlas_pages(&mut renderer_partial);
        assert_eq!(uploaded_2, 1);
        assert_eq!(
            rebuilds_2, 0,
            "dirty-row upload must reuse existing GPU texture"
        );
        assert_eq!(
            bridge_partial.atlas().page_dirty_rows(slot2.page as usize),
            None
        );

        let mut bridge_full = super::RenderBridge::new();
        let full_slot1 = bridge_full
            .atlas_mut()
            .add("shared_row_a", &img1)
            .expect("pack first full image");
        let full_slot2 = bridge_full
            .atlas_mut()
            .add("shared_row_b", &img2)
            .expect("pack second full image");
        let (uploaded_full, rebuilds_full) = bridge_full.sync_atlas_pages(&mut renderer_full);
        assert_eq!(uploaded_full, 1);
        assert_eq!(rebuilds_full, 1);

        let make_sprites = |bridge: &super::RenderBridge,
                            s1: wolf_game::atlas::AtlasSlot,
                            s2: wolf_game::atlas::AtlasSlot| {
            let q1 = PagedSpriteQuad {
                page: s1.page,
                page_size: s1.page_size,
                quad: SpriteQuad {
                    number: 1,
                    rect: [40.0, 40.0, 600.0, 128.0],
                    uv: s1.rect.uv(s1.page_size[0], s1.page_size[1]),
                    alpha: 1.0,
                    tint: [1.0, 1.0, 1.0],
                    blend: 0,
                },
            };
            let q2 = PagedSpriteQuad {
                page: s2.page,
                page_size: s2.page_size,
                quad: SpriteQuad {
                    number: 2,
                    rect: [40.0, 220.0, 600.0, 128.0],
                    uv: s2.rect.uv(s2.page_size[0], s2.page_size[1]),
                    alpha: 1.0,
                    tint: [1.0, 1.0, 1.0],
                    blend: 0,
                },
            };
            vec![
                paged_sprite_from_quad(
                    &q1,
                    1,
                    bridge.uploaded_sizes.get(s1.page as usize).copied(),
                ),
                paged_sprite_from_quad(
                    &q2,
                    2,
                    bridge.uploaded_sizes.get(s2.page as usize).copied(),
                ),
            ]
        };

        let sprites_partial = make_sprites(&bridge_partial, slot1, slot2);
        let sprites_full = make_sprites(&bridge_full, full_slot1, full_slot2);

        renderer_partial.draw_paged_scene(&sprites_partial, &[]);
        renderer_partial.present();
        let rgba_partial = renderer_partial
            .capture_rgba()
            .expect("capture partial render");

        renderer_full.draw_paged_scene(&sprites_full, &[]);
        renderer_full.present();
        let rgba_full = renderer_full.capture_rgba().expect("capture full render");

        assert_eq!(rgba_partial, rgba_full);
        assert!(rgba_partial.iter().any(|&b| b != 0));
        assert_eq!(renderer_partial.validation_error_count(), 0);
        assert_eq!(renderer_full.validation_error_count(), 0);
    }

    #[test]
    fn periodic_text_trim_triggers_every_240_frames_without_scene_change() {
        let Ok(mut renderer) = wolf_render::Renderer::new_offscreen() else {
            return;
        };
        let root = crate::session::create_synthetic_bootable_data_root_for_tests("periodic_trim");
        let mut game =
            wolf_game::Game::with_overlays_and_save_dir(&root, Vec::new(), root.join("Save"))
                .expect("open synthetic game");
        game.messages.push(wolf_game::Message {
            text: "Periodic trim check 0123".to_owned(),
            face: None,
            frames: 120,
        });

        let mut bridge = super::RenderBridge::new();
        let initial_epoch = game.scene_epoch();
        bridge.last_scene_epoch = initial_epoch;

        let first = bridge.prepare_frame(&mut game, &mut renderer, false);
        assert!(!first.device_lost);
        assert!(first.text_count > 0);
        assert_eq!(bridge.frames_since_text_trim(), 1);
        renderer.present();
        let baseline_rgba = renderer.capture_rgba().expect("capture baseline frame");

        for expected in 2..super::PERIODIC_TEXT_TRIM_INTERVAL {
            let sample = bridge.prepare_frame(&mut game, &mut renderer, false);
            assert!(!sample.device_lost);
            assert_eq!(game.scene_epoch(), initial_epoch);
            assert_eq!(bridge.frames_since_text_trim(), expected);
        }

        // Frame 240 triggers periodic `trim_text_atlas()` and resets counter to 0.
        let trigger = bridge.prepare_frame(&mut game, &mut renderer, false);
        assert!(!trigger.device_lost);
        assert!(trigger.text_count > 0);
        assert_eq!(bridge.frames_since_text_trim(), 0);
        renderer.present();
        let after_trim_rgba = renderer.capture_rgba().expect("capture post-trim frame");

        // Frame 241 starts counting up again from 1.
        let next = bridge.prepare_frame(&mut game, &mut renderer, false);
        assert!(!next.device_lost);
        assert_eq!(bridge.frames_since_text_trim(), 1);
        renderer.present();

        assert_eq!(after_trim_rgba, baseline_rgba);
        assert!(!bridge.has_missing_glyphs(&renderer));
        assert_eq!(renderer.validation_error_count(), 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scene_text_items_preserve_z_and_logical_bounds_for_pass2_5_split() {
        // Balloon body/name text quads (e.g. 36014) arrive through text_quads at their
        // picture-number z with unchanged logical rect, including lift-adjusted y.
        let balloon_tq = TextQuad {
            number: 36_014,
            text: "妹妹".to_owned(),
            rect: [412.0, 233.0, 140.0, 26.0],
            alpha: 1.0,
            font_px: 18.0,
            colour: [255, 255, 255],
            outline: true,
            weight: 700,
        };
        let lt = layered_text_from_quad(&balloon_tq, 20.0, balloon_tq.number);
        assert_eq!(lt.z, 36_014);
        assert_eq!(lt.item.rect, balloon_tq.rect);

        // Native frame slot contract 19500..=19503 stays untouched by text routing.
        assert!(is_hidden_ui_slot(19_500));
        assert!(is_hidden_ui_slot(19_503));
        assert!(is_hidden_ui_slot(36_014));

        // Choice text rows and native message runs share UI_Z and keep logical bbox.
        let choice_tq = TextQuad {
            number: -1,
            text: "はい".to_owned(),
            rect: [100.0, 200.0, 180.0, 24.0],
            alpha: 1.0,
            font_px: 22.0,
            colour: [255, 255, 255],
            outline: false,
            weight: 700,
        };
        let choice_lt = layered_text_from_quad(&choice_tq, 20.0, UI_Z);
        assert_eq!(choice_lt.z, UI_Z);
        assert_eq!(choice_lt.item.rect, choice_tq.rect);

        let run = MessageRun {
            text: "字幕".to_owned(),
            rect: [64.0, 410.0, 200.0, 23.0],
            font_px: 22.0,
            colour: None,
            outline: false,
        };
        let msg_lt = layered_text_from_message_run(&run);
        assert_eq!(msg_lt.z, UI_Z);
        assert_eq!(msg_lt.item.rect[0], 64.0);
        assert_eq!(msg_lt.item.rect[1], 410.0);
        assert_eq!(msg_lt.item.rect[3], 23.0);
    }
}
