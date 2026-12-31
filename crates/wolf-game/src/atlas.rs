//! A single RGBA8 atlas plus the shelf packer that fills it.
//!
//! WOLF draws pictures, chips, cursors and window frames from hundreds of separate files.
//! The renderer has exactly one texture and one draw call (see crates/wolf-render), so the
//! job here is to pack whatever the current frame needs into one 4096x4096 RGBA image and
//! hand back normalised UV rectangles.
//!
//! A shelf packer is deliberate rather than a general rectangle packer: WOLF's asset mix is
//! a few huge backgrounds (1024x576) plus many tiny UI pieces, which is exactly the shape a
//! shelf packer handles well with a fraction of the code. Images are inserted at native
//! size and never scaled, so a 1024x576 title graphic costs 2.25 MiB of the 64 MiB atlas -
//! the whole title screen fits with the atlas almost empty.
//!
//! 4096 is the largest page that is safe everywhere (the spec floor for
//! `max_texture_dimension_2d` is 8192) and it is not a luxury: a retail save that restores
//! three stacked character layers needs 129% of a 2048 page (docs/HSCENE.md 4.1), and one
//! cell of a 2400x1300 sprite sheet is only reachable once the page is big enough. What
//! still cannot be packed is recorded in [`Atlas::misses`] instead of vanishing, because a
//! silently dropped picture is indistinguishable from a script that never drew it.
//!
//! Text pictures are NOT atlas content: they carry no texture at all (see
//! [`crate::picture::ScreenQuad`]), so they are returned separately for the glyph pass.

use std::collections::{HashMap, HashSet};

use crate::assets::{Assets, ImageData};
use crate::picture::{Picture, Screen, SCREEN_H, SCREEN_W};
use crate::sysgraphic;
use crate::window;

/// One queued window panel: picture number, destination rect, alpha, tint, blend mode, skin name.
type Panel<'a> = (i32, [f32; 4], f32, [f32; 3], i32, &'a str);

/// Edge length of the default single-page atlas texture, in pixels.
///
/// 4096 costs 64 MiB of VRAM and of host memory (the page is built in RAM and uploaded as
/// one buffer), which is affordable on any GPU that can run this game, and it is the size
/// the retail content actually needs: a restored save stacks three character layers and the
/// resulting picture set wants 129% of a 2048 page.
pub const ATLAS_SIZE: u32 = 4096;

/// Step size used when rounding cropped atlas upload extents upward.
///
/// Aligning uploaded page dimensions to 256 px keeps small incremental packs from
/// reallocating the front-end GPU texture on every new sprite.
pub const ATLAS_HEIGHT_ALIGN: u32 = 256;

/// Maximum distinct refused keys retained between [`Atlas::take_misses`] drains.
///
/// Matches `MAX_METADATA_CACHE_ENTRIES` (2,048) in `assets`: bounds both `missed` and
/// `misses` so scripts probing ever-changing missing paths cannot grow them without end.
const MAX_MISS_ENTRIES: usize = 2_048;

/// A packed slot inside a single- or multi-page atlas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasSlot {
    /// Zero-based page index (`0` for single-page [`Atlas`]).
    pub page: u32,
    /// Backing size `[width, height]` of `page` used to normalise UVs.
    pub page_size: [u32; 2],
    /// Pixel rectangle inside `page`.
    pub rect: AtlasRect,
}

/// One textured quad together with the atlas page its UVs belong to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PagedSpriteQuad {
    /// Zero-based page index (`0` for single-page [`Atlas`]).
    pub page: u32,
    /// Backing size `[width, height]` of `page` used to normalise UVs.
    pub page_size: [u32; 2],
    /// Textured quad in logical screen coordinates with UVs normalised against `page_size`.
    pub quad: SpriteQuad,
}

/// Abstraction implemented by [`Atlas`] and [`crate::paged_atlas::PagedAtlas`] so layout
/// builders share one code path without duplicating sprite or panel logic.
pub trait AtlasPacker {
    /// Loads and packs a named asset, returning its page and rectangle.
    fn add_asset_slot(&mut self, assets: &mut Assets, name: &str) -> Option<AtlasSlot>;
    /// Loads and packs a `[x, y, w, h]` sub-rectangle of a named asset.
    fn add_asset_region_slot(
        &mut self,
        assets: &mut Assets,
        name: &str,
        src: [u32; 4],
    ) -> Option<AtlasSlot>;
    /// Renders and packs a built-in `<...>` system graphic.
    fn add_sysgraphic_slot(
        &mut self,
        shape: sysgraphic::Shape,
        w: u32,
        h: u32,
    ) -> Option<AtlasSlot>;
    /// Native `[width, height]` of an already-packed entry.
    fn source_size_slot(&self, name: &str) -> Option<[u32; 2]>;
}

fn align_up(value: u32, step: u32) -> u32 {
    value.div_ceil(step).saturating_mul(step)
}

/// A rectangle inside the atlas, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
}

impl AtlasRect {
    /// Normalised UVs of the whole rectangle, using the half-texel inset that keeps
    /// nearest sampling from ever touching a neighbour.
    #[must_use]
    pub fn uv(&self, atlas_w: u32, atlas_h: u32) -> [f32; 4] {
        let aw = atlas_w as f32;
        let ah = atlas_h as f32;
        [
            self.x as f32 / aw,
            self.y as f32 / ah,
            (self.x + self.w) as f32 / aw,
            (self.y + self.h) as f32 / ah,
        ]
    }

    /// Normalised UVs of a sub-rectangle, used when a picture animates through a sheet.
    #[must_use]
    pub fn sub_uv(&self, atlas_w: u32, atlas_h: u32, sub: [u32; 4]) -> [f32; 4] {
        let aw = atlas_w as f32;
        let ah = atlas_h as f32;
        let x0 = self.x + sub[0].min(self.w);
        let y0 = self.y + sub[1].min(self.h);
        let x1 = self.x + (sub[0] + sub[2]).min(self.w);
        let y1 = self.y + (sub[1] + sub[3]).min(self.h);
        [
            x0 as f32 / aw,
            y0 as f32 / ah,
            x1 as f32 / aw,
            y1 as f32 / ah,
        ]
    }
}

/// Converts a picture tone in 0..=255 into the 0.0..=1.0 multiplier the shader wants.
///
/// Divided at the last moment and in one place, so the byte value stays the single
/// source of truth for what the framebuffer will contain.
fn tone_tint(picture: &Picture) -> [f32; 3] {
    let [r, g, b] = picture.tone_byte();
    [
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    ]
}

/// One textured quad, in the shape the renderer wants.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpriteQuad {
    /// Picture slot this came from (for tracing).
    pub number: i32,
    /// Destination: `[x, y, w, h]` in logical (1024x576) pixels.
    pub rect: [f32; 4],
    /// Source: normalised atlas coordinates.
    pub uv: [f32; 4],
    /// Opacity 0.0..=1.0.
    pub alpha: f32,
    /// Per-channel brightness multiplier, normally 1.0 on every channel.
    ///
    /// This is where a picture tone becomes pixels: the retail title banner is drawn
    /// at 222/255 of its own artwork on every channel, which is exactly a tint of
    /// 222/255 multiplied into the texel. Alpha is a separate slot and the tone never
    /// touches it, matching DxLib SetDrawBright.
    pub tint: [f32; 3],
    /// Blend mode, verbatim.
    pub blend: i32,
}

/// One text picture that still needs glyphs.
#[derive(Clone, Debug, PartialEq)]
pub struct TextQuad {
    /// Picture slot this came from.
    pub number: i32,
    /// Text to draw (may still contain display markup the glyph pass must strip).
    pub text: String,
    /// Window rectangle in logical pixels: `[x, y, w, h]`.
    pub rect: [f32; 4],
    /// Opacity.
    pub alpha: f32,
    /// Font size in pixels for this run; 0.0 means "use the caller's default (Sys8)".
    ///
    /// A text picture may mix sizes through \f[n], so the size lives on the quad and
    /// not on the picture: one picture becomes one quad per style run.
    pub font_px: f32,
    /// RGB from the SystemDB palette, already resolved; white when the run names none.
    pub colour: [u8; 3],
    /// True when the run asked for the \E outline.
    pub outline: bool,
    /// Font weight the retail face is drawn with (`400` for the regular 12xxx save-grid labels,
    /// `700` for the bold HUD/message text). Stored per quad because one screen can
    /// mix the save-slot raster labels with bold top-bar text.
    pub weight: u16,
}

/// Why a picture never made it into the atlas.
///
/// Dropping a picture silently is indistinguishable from a script that never drew it, and
/// a missing character layer looks like a bug in the save loader rather than a capacity
/// problem. Every refusal therefore carries one of these, and `Game` turns them into
/// diagnostics (see `crates/wolf-game/src/game.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtlasMissReason {
    /// The image (or the requested cell) has a zero width or height.
    Empty,
    /// The image is wider or taller than the atlas page itself, so no packing order helps.
    TooLarge,
    /// The page is full: no shelf has room for it and no new shelf fits below.
    Full,
    /// The named asset could not be loaded from the data root.
    LoadFailed,
    /// The requested sub-rectangle does not lie inside the loaded image.
    CropFailed,
}

impl AtlasMissReason {
    /// Stable lowercase tag, used as the prefix of a diagnostic line.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::TooLarge => "too-large",
            Self::Full => "full",
            Self::LoadFailed => "load-failed",
            Self::CropFailed => "crop-failed",
        }
    }
}

/// One picture that could not be packed, kept so the caller can report it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AtlasMiss {
    /// Cache key of the picture: a WOLF asset name, `name#x,y,w,h` for a cell, or a
    /// `<sysgraphic:...>` key for a built-in drawing.
    pub key: String,
    /// Size that was asked for, in pixels; `[0, 0]` when the asset never loaded.
    pub size: [u32; 2],
    /// Why it was refused.
    pub reason: AtlasMissReason,
}

/// A half-open horizontal strip of the atlas.
#[derive(Clone, Copy, Debug)]
struct Shelf {
    y: u32,
    height: u32,
    used: u32,
}

/// The atlas: pixels, packed entries, and the shelf cursor.
pub struct Atlas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    /// Set by [`Atlas::drop_pixels`] / [`Atlas::clear_to_empty`] so an unloaded page
    /// rejects further writes or pixel copies until cleared for reuse.
    pixels_dropped: bool,
    /// Half-open row interval `[y0, y1)` written since the last clear.
    dirty_rows: Option<(u32, u32)>,
    shelves: Vec<Shelf>,
    entries: HashMap<String, AtlasRect>,
    sources: HashMap<String, [u32; 2]>,
    used_area: u64,
    content_extent: [u32; 2],
    /// Pictures that were refused, in the order they were first seen.
    misses: Vec<AtlasMiss>,
    /// Keys already in `misses`, so a picture re-drawn every frame is reported once
    /// instead of flooding the diagnostics map.
    missed: HashSet<String>,
    /// Set when a pack attempt failed because the page was full; the next
    /// [`Atlas::begin_frame`] clears the page and repacks only what is visible.
    reset_pending: bool,
    /// Bumped whenever the pixels change (a new entry or a reset), so a front-end can
    /// tell "the texture must be re-uploaded" from "the atlas is unchanged".
    revision: u64,
}

impl Default for Atlas {
    fn default() -> Self {
        Self::new()
    }
}

impl Atlas {
    /// An empty `ATLAS_SIZE` x `ATLAS_SIZE` atlas.
    #[must_use]
    pub fn new() -> Self {
        Self::with_size(ATLAS_SIZE, ATLAS_SIZE)
    }

    /// An empty atlas of an explicit size (tests use tiny ones).
    ///
    /// CPU pixel storage starts empty (`0` bytes) and grows on demand in multiples of
    /// [`ATLAS_HEIGHT_ALIGN`] rows as images are blitted.
    #[must_use]
    pub fn with_size(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: Vec::new(),
            pixels_dropped: false,
            dirty_rows: None,
            shelves: Vec::new(),
            entries: HashMap::new(),
            sources: HashMap::new(),
            used_area: 0,
            content_extent: [0, 0],
            misses: Vec::new(),
            missed: HashSet::new(),
            reset_pending: false,
            revision: 1,
        }
    }

    /// Clears the page when the previous frame could not fit an image.
    ///
    /// A persistent front-end kept one atlas for the whole session, so after roughly
    /// thirty full-screen CGs every new picture missed forever. The packer cannot know
    /// which entries the current frame still needs, so the front-end calls this before
    /// rebuilding the frame: a full page is dropped and the visible set is packed again
    /// from scratch. Images that never fit even in an empty page do not arm the reset,
    /// otherwise one oversized asset would clear the atlas every frame.
    pub fn begin_frame(&mut self) {
        if !self.reset_pending {
            return;
        }
        self.clear_page();
    }

    /// Clears all packed entries and releases CPU pixel storage while strictly advancing `revision`.
    ///
    /// Background memory trimming calls this instead of constructing a fresh `Atlas`
    /// so `revision` never resets back to `1` and collides with a cached GPU texture.
    pub fn clear_preserving_revision(&mut self) {
        self.reset_pending = false;
        self.entries.clear();
        self.sources.clear();
        self.shelves.clear();
        self.used_area = 0;
        self.content_extent = [0, 0];
        self.misses.clear();
        self.missed.clear();
        self.pixels_dropped = false;
        self.dirty_rows = None;
        self.pixels = Vec::new();
        self.revision = self.revision.wrapping_add(1).max(1);
    }

    fn clear_page(&mut self) {
        self.clear_page_reusing_buffer();
    }

    /// Releases the CPU RGBA8 backing buffer while keeping packed metadata intact.
    pub(crate) fn drop_pixels(&mut self) {
        self.pixels = Vec::new();
        self.pixels_dropped = true;
        self.dirty_rows = None;
    }

    /// Clears all packed state and releases the pixel buffer without reallocating it.
    ///
    /// The page dimensions remain unchanged so a paged atlas can reuse this slot
    /// in place without moving later page indices.
    pub(crate) fn clear_to_empty(&mut self) {
        self.drop_pixels();
        self.entries.clear();
        self.sources.clear();
        self.shelves.clear();
        self.used_area = 0;
        self.content_extent = [0, 0];
        self.misses.clear();
        self.missed.clear();
        self.reset_pending = false;
        self.revision = self.revision.wrapping_add(1).max(1);
    }

    /// True while the page accepts CPU pixel writes and reads (false after [`Self::drop_pixels`]).
    #[must_use]
    pub(crate) fn has_pixels(&self) -> bool {
        !self.pixels_dropped
    }

    /// Resets packed state and zeroes only the currently allocated pixel rows.
    ///
    /// Does not expand a partially grown or dropped backing buffer back to full page
    /// height; subsequent blits grow the buffer on demand.
    pub(crate) fn clear_page_reusing_buffer(&mut self) {
        self.reset_pending = false;
        self.entries.clear();
        self.sources.clear();
        self.shelves.clear();
        self.used_area = 0;
        self.content_extent = [0, 0];
        self.pixels_dropped = false;
        self.dirty_rows = None;
        self.pixels.fill(0);
        self.revision = self.revision.wrapping_add(1).max(1);
    }

    /// True when area occupancy reaches 85% or no shelf/tail has at least 32 px of room.
    #[must_use]
    pub(crate) fn is_nearly_full(&self) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        if self.fill_ratio() >= 0.85 {
            return true;
        }
        let used_height = self
            .shelves
            .last()
            .map_or(0, |shelf| shelf.y.saturating_add(shelf.height));
        let remaining_height = self.height.saturating_sub(used_height);
        if remaining_height >= 32 {
            return false;
        }
        !self
            .shelves
            .iter()
            .any(|shelf| self.width.saturating_sub(shelf.used) >= 32)
    }

    /// Changes whenever the pixel content changes. Front-ends compare it to decide
    /// whether the atlas texture needs re-uploading.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// `[width, height]` in pixels.
    #[must_use]
    pub fn size(&self) -> [u32; 2] {
        [self.width, self.height]
    }

    /// Number of RGBA8 pixel rows currently allocated in CPU RAM (`0..=self.size()[1]`).
    #[must_use]
    pub fn allocated_height(&self) -> u32 {
        if self.width == 0 {
            return 0;
        }
        let row_bytes = (self.width as usize).saturating_mul(4);
        if row_bytes == 0 {
            return 0;
        }
        (self.pixels.len() / row_bytes) as u32
    }

    fn ensure_pixel_height(&mut self, required_height: u32) {
        if required_height == 0 || self.width == 0 || self.height == 0 {
            return;
        }
        let aligned = align_up(required_height, ATLAS_HEIGHT_ALIGN).min(self.height);
        let Some(needed_bytes) = (self.width as usize)
            .checked_mul(aligned as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            return;
        };
        if self.pixels.len() < needed_bytes {
            self.pixels.resize(needed_bytes, 0);
        }
    }

    /// The RGBA8 pixels currently allocated (`width * allocated_height() * 4` bytes).
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Half-open dirty row range `[y0, y1)` written since the last clear.
    #[must_use]
    pub fn dirty_rows(&self) -> Option<(u32, u32)> {
        self.dirty_rows
    }

    /// Clears the accumulated dirty row range after a front-end upload.
    pub fn clear_dirty_rows(&mut self) {
        self.dirty_rows = None;
    }

    fn mark_dirty_rows(&mut self, y0: u32, y1: u32) {
        let end = y1.min(self.height);
        if end <= y0 {
            return;
        }
        self.dirty_rows = Some(match self.dirty_rows {
            Some((a, b)) => (a.min(y0), b.max(end)),
            None => (y0, end),
        });
    }

    /// Copies `row_count` RGBA8 rows starting at `y_offset` (each `width` pixels wide) into `out`.
    ///
    /// Rows beyond [`Atlas::allocated_height`] are zero-filled without out-of-bounds slicing.
    pub fn copy_rows_pixels(
        &self,
        width: u32,
        y_offset: u32,
        row_count: u32,
        out: &mut [u8],
    ) -> bool {
        if width == 0
            || row_count == 0
            || width > self.width
            || y_offset
                .checked_add(row_count)
                .is_none_or(|end| end > self.height)
            || self.pixels_dropped
        {
            return false;
        }
        let Some(source_stride) = (self.width as usize).checked_mul(4) else {
            return false;
        };
        let Some(row_bytes) = (width as usize).checked_mul(4) else {
            return false;
        };
        let Some(needed) = row_bytes.checked_mul(row_count as usize) else {
            return false;
        };
        if out.len() != needed {
            return false;
        }
        let allocated_rows = self.allocated_height() as usize;
        for (row, dest) in out
            .chunks_exact_mut(row_bytes)
            .take(row_count as usize)
            .enumerate()
        {
            let src_y = y_offset as usize + row;
            if src_y < allocated_rows {
                let src_start = src_y * source_stride;
                dest.copy_from_slice(&self.pixels[src_start..src_start + row_bytes]);
            } else {
                dest.fill(0);
            }
        }
        true
    }

    /// Smallest top-left rectangle that contains every packed entry, in pixels.
    ///
    /// The backing page stays fixed so UVs remain stable, but a front-end does
    /// not need to copy and upload the empty tail. The retail game's title and HUD
    /// content commonly occupies only the top few shelves.
    #[must_use]
    pub fn content_size(&self) -> [u32; 2] {
        self.content_extent
    }

    /// [`Atlas::content_size`] rounded up to multiples of `height_step` and clamped to the
    /// backing page size.
    ///
    /// Returns `[0, 0]` when empty. When `height_step <= 1`, matches [`Atlas::content_size`].
    #[must_use]
    pub fn content_size_aligned(&self, height_step: u32) -> [u32; 2] {
        let [mut width, mut height] = self.content_size();
        if width == 0 || height == 0 {
            return [0, 0];
        }
        if height_step > 1 {
            width = align_up(width, height_step).min(self.width);
            height = align_up(height, height_step).min(self.height);
        }
        [width, height]
    }

    /// RGBA8 rows inside [`Atlas::content_size`], still using the original pixel
    /// coordinates.
    ///
    /// Godot's `ImageTexture.update` has no sub-rectangle overload, so cropping the
    /// CPU copy is the portable way to stop uploading the empty part of a full page.
    #[must_use]
    pub fn content_pixels(&self) -> Vec<u8> {
        let [width, height] = self.content_size();
        if width == 0 || height == 0 || !self.has_pixels() {
            return Vec::new();
        }
        let mut out = vec![0; width as usize * height as usize * 4];
        if !self.copy_content_pixels(&mut out) {
            return Vec::new();
        }
        out
    }

    /// Copies the cropped content into an existing RGBA8 buffer.
    ///
    /// The front-end already owns a `PackedByteArray`; filling it directly avoids
    /// the `content_pixels()` `Vec` allocation and the second full-block copy.
    /// Returns `false` when `out` is too small; the caller can then resize and retry.
    pub fn copy_content_pixels(&self, out: &mut [u8]) -> bool {
        self.copy_content_pixels_size(self.content_size(), out)
    }

    /// Copies the top-left `target[0] x target[1]` RGBA8 rows into `out`.
    ///
    /// Returns `true` when either dimension is zero. Returns `false` if `target` exceeds
    /// the backing page, CPU pixels have been dropped, or `out` is smaller than
    /// `target[0] * target[1] * 4`.
    pub fn copy_content_pixels_size(&self, target: [u32; 2], out: &mut [u8]) -> bool {
        let [width, height] = target;
        if width == 0 || height == 0 {
            return true;
        }
        if width > self.width || height > self.height || self.pixels_dropped {
            return false;
        }
        let Some(source_stride) = (self.width as usize).checked_mul(4) else {
            return false;
        };
        let Some(row_bytes) = (width as usize).checked_mul(4) else {
            return false;
        };
        let Some(needed) = row_bytes.checked_mul(height as usize) else {
            return false;
        };
        if out.len() < needed {
            return false;
        }
        let allocated_rows = self.allocated_height() as usize;
        for (y, dest) in out
            .chunks_exact_mut(row_bytes)
            .take(height as usize)
            .enumerate()
        {
            if y < allocated_rows {
                let src_start = y * source_stride;
                dest.copy_from_slice(&self.pixels[src_start..src_start + row_bytes]);
            } else {
                dest.fill(0);
            }
        }
        true
    }

    /// How many distinct images are packed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when nothing has been packed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Fraction of the atlas area in use, 0.0..=1.0.
    #[must_use]
    pub fn fill_ratio(&self) -> f64 {
        let total = f64::from(self.width) * f64::from(self.height);
        self.used_area as f64 / total
    }

    /// Where an already-packed image lives.
    #[must_use]
    pub fn entry(&self, name: &str) -> Option<AtlasRect> {
        self.entries.get(name).copied()
    }

    /// Native size of a packed image.
    #[must_use]
    pub fn source_size(&self, name: &str) -> Option<[u32; 2]> {
        self.sources.get(name).copied()
    }

    /// Picks the existing shelf with the smallest vertical slack that fits `(w, h)`.
    fn find_shelf(&self, w: u32, h: u32) -> Option<usize> {
        let mut best: Option<(usize, u32)> = None;
        for (index, shelf) in self.shelves.iter().enumerate() {
            if shelf.height >= h && self.width - shelf.used >= w {
                let slack = shelf.height - h;
                if slack == 0 {
                    return Some(index);
                }
                if best.is_none_or(|(_, best_slack)| slack < best_slack) {
                    best = Some((index, slack));
                }
            }
        }
        best.map(|(index, _)| index)
    }

    fn allocate_slot(&mut self, w: u32, h: u32) -> Result<(u32, u32), AtlasMissReason> {
        if let Some(index) = self.find_shelf(w, h) {
            let shelf = &mut self.shelves[index];
            let x = shelf.used;
            let y = shelf.y;
            shelf.used += w;
            return Ok((x, y));
        }
        let y = self
            .shelves
            .last()
            .map_or(0, |shelf| shelf.y.saturating_add(shelf.height));
        if y.checked_add(h).is_none_or(|bottom| bottom > self.height) {
            return Err(AtlasMissReason::Full);
        }
        self.shelves.push(Shelf {
            y,
            height: h,
            used: w,
        });
        Ok((0, y))
    }

    fn record_packed(&mut self, name: &str, x: u32, y: u32, w: u32, h: u32) -> AtlasRect {
        let rect = AtlasRect { x, y, w, h };
        self.entries.insert(name.to_owned(), rect);
        self.sources.insert(name.to_owned(), [w, h]);
        self.used_area += u64::from(w) * u64::from(h);
        self.content_extent[0] = self.content_extent[0]
            .max(x.saturating_add(w))
            .min(self.width);
        self.content_extent[1] = self.content_extent[1]
            .max(y.saturating_add(h))
            .min(self.height);
        self.revision = self.revision.wrapping_add(1).max(1);
        rect
    }

    fn try_pack(&mut self, name: &str, image: &ImageData) -> Result<AtlasRect, AtlasMissReason> {
        if let Some(rect) = self.entries.get(name) {
            return Ok(*rect);
        }
        let (w, h) = (image.width, image.height);
        if w == 0 || h == 0 {
            return Err(AtlasMissReason::Empty);
        }
        if w > self.width || h > self.height {
            return Err(AtlasMissReason::TooLarge);
        }
        if !self.has_pixels() {
            return Err(AtlasMissReason::Full);
        }
        let (x, y) = self.allocate_slot(w, h)?;
        self.blit(image, x, y);
        Ok(self.record_packed(name, x, y, w, h))
    }

    fn try_pack_region(
        &mut self,
        name: &str,
        image: &ImageData,
        src: [u32; 4],
    ) -> Result<AtlasRect, AtlasMissReason> {
        if let Some(rect) = self.entries.get(name) {
            return Ok(*rect);
        }
        let [src_x, src_y, w, h] = src;
        let src_valid = w > 0
            && h > 0
            && src_x
                .checked_add(w)
                .is_some_and(|right| right <= image.width)
            && src_y
                .checked_add(h)
                .is_some_and(|bottom| bottom <= image.height)
            && (image.width as usize)
                .checked_mul(image.height as usize)
                .and_then(|pixels| pixels.checked_mul(4))
                .is_some_and(|needed| image.rgba.len() >= needed);
        if !src_valid {
            return Err(AtlasMissReason::CropFailed);
        }
        if w > self.width || h > self.height {
            return Err(AtlasMissReason::TooLarge);
        }
        if !self.has_pixels() {
            return Err(AtlasMissReason::Full);
        }
        let (x, y) = self.allocate_slot(w, h)?;
        self.blit_region(image, src, x, y);
        Ok(self.record_packed(name, x, y, w, h))
    }

    /// Packs `image` only if it fits on this page, without recording misses or arming a reset.
    pub(crate) fn add_if_fits(&mut self, name: &str, image: &ImageData) -> Option<AtlasRect> {
        self.try_pack(name, image).ok()
    }

    /// Packs `src` from `image` directly if it fits on this page, without recording misses
    /// or arming a reset.
    pub(crate) fn add_region_if_fits(
        &mut self,
        name: &str,
        image: &ImageData,
        src: [u32; 4],
    ) -> Option<AtlasRect> {
        self.try_pack_region(name, image, src).ok()
    }

    /// Packs one image, returning its rectangle. Returns `None` when it cannot fit.
    ///
    /// Names are the caller's key: packing the same name twice returns the first slot, so
    /// a picture re-drawn every frame costs nothing.
    ///
    /// A `None` is never silent: the reason lands in [`Atlas::misses`]. The signature stays
    /// `Option` on purpose - the packer is called from the tile, choice and CLI paths as
    /// well, and every one of them wants the same "pack it if you can" behaviour.
    pub fn add(&mut self, name: &str, image: &ImageData) -> Option<AtlasRect> {
        match self.try_pack(name, image) {
            Ok(rect) => Some(rect),
            Err(reason) => {
                if reason == AtlasMissReason::Full && !self.entries.is_empty() {
                    // Ask for a clean page next frame when there is something to
                    // reclaim. An empty page means the image itself is simply too
                    // large for this packer, and resetting would not help.
                    self.reset_pending = true;
                }
                self.miss(name, [image.width, image.height], reason);
                None
            }
        }
    }

    /// Loads an asset by WOLF name and packs it, caching by that name.
    pub fn add_asset(&mut self, assets: &mut Assets, name: &str) -> Option<AtlasRect> {
        if let Some(rect) = self.entries.get(name) {
            return Some(*rect);
        }
        let image = match assets.load(name) {
            Ok(image) => image,
            Err(_) => {
                self.miss(name, [0, 0], AtlasMissReason::LoadFailed);
                return None;
            }
        };
        self.add(name, &image)
    }

    /// Packs one `[x, y, w, h]` cell of a named image, caching by `name#rect`.
    ///
    /// The sprite-sheet path needs this: `Picture/stand_imouto_paja2.png` is 2400x1300,
    /// which no 2048-pixel atlas page can hold, but its 6 x 2 grid is six 400x650
    /// characters and only one cell is ever on screen at a time. Cropping first also keeps
    /// the cache honest: two pictures asking for different cells of one strip get two
    /// entries, while two asking for the same cell share one.
    pub fn add_asset_region(
        &mut self,
        assets: &mut Assets,
        name: &str,
        src: [u32; 4],
    ) -> Option<AtlasRect> {
        let key = format!("{name}#{},{},{},{}", src[0], src[1], src[2], src[3]);
        if let Some(rect) = self.entries.get(&key) {
            return Some(*rect);
        }
        let image = match assets.load(name) {
            Ok(image) => image,
            Err(_) => {
                self.miss(&key, [0, 0], AtlasMissReason::LoadFailed);
                return None;
            }
        };
        match self.try_pack_region(&key, &image, src) {
            Ok(rect) => Some(rect),
            Err(reason) => {
                if reason == AtlasMissReason::Full && !self.entries.is_empty() {
                    self.reset_pending = true;
                }
                self.miss(&key, [src[2], src[3]], reason);
                None
            }
        }
    }

    /// Renders a built-in `<...>` shape at w x h and packs it, caching by atlas key.
    ///
    /// The key is `sysgraphic::atlas_key`: it carries the shape (gradient endpoints
    /// included) and the size, so a bar that keeps its box is rendered once and only
    /// re-rendered when the script resizes it, and a `<SQUARE>` at 120x5 can never share a
    /// slot with the same command at 800x500.
    ///
    /// The pixels are pure white with a per-pixel alpha mask; the caller multiplies the
    /// picture's own tone and opacity into the quad, so colouring a shape costs nothing and
    /// never has to be re-rasterised.
    pub fn add_sysgraphic(
        &mut self,
        shape: sysgraphic::Shape,
        w: u32,
        h: u32,
    ) -> Option<AtlasRect> {
        let key = sysgraphic::atlas_key(shape, w, h);
        if let Some(rect) = self.entries.get(&key) {
            return Some(*rect);
        }
        let image = match sysgraphic::render(shape, w, h) {
            Some(image) => image,
            None => {
                self.miss(&key, [w, h], AtlasMissReason::Empty);
                return None;
            }
        };
        self.add(&key, &image)
    }

    /// Records that `key` could not be packed, once per key, up to `MAX_MISS_ENTRIES` keys.
    ///
    /// Beyond the cap new keys are refused before touching either `missed` or `misses`,
    /// keeping the dedup set and the ordered list identical and both bounded until drained.
    fn miss(&mut self, key: &str, size: [u32; 2], reason: AtlasMissReason) {
        if self.missed.contains(key) {
            return;
        }
        if self.missed.len() >= MAX_MISS_ENTRIES || self.misses.len() >= MAX_MISS_ENTRIES {
            return;
        }
        self.missed.insert(key.to_owned());
        self.misses.push(AtlasMiss {
            key: key.to_owned(),
            size,
            reason,
        });
    }

    /// Every picture that was refused, in first-seen order (up to `MAX_MISS_ENTRIES`).
    #[must_use]
    pub fn misses(&self) -> &[AtlasMiss] {
        &self.misses
    }

    /// Takes the refused list, leaving the atlas ready to report the next frame's misses.
    ///
    /// The caller drains this once per frame and turns each entry into a diagnostic, so
    /// the "atlas full" condition is visible in `--trace` output instead of looking like
    /// art that the script forgot to draw.
    pub fn take_misses(&mut self) -> Vec<AtlasMiss> {
        self.missed.clear();
        std::mem::take(&mut self.misses)
    }

    /// Same as [`Atlas::take_misses`], pre-formatted as `atlas <reason>: <key>`.
    ///
    /// This is the string `Game` folds into its diagnostics map: `atlas full:
    /// Picture/stand_imouto.png` reads as one fact, and the map already collapses
    /// repeats, so a picture refused every frame costs one line, not sixty.
    pub fn take_warnings(&mut self) -> Vec<String> {
        self.take_misses()
            .into_iter()
            .map(|miss| format!("atlas {}: {}", miss.reason.as_str(), miss.key))
            .collect()
    }

    fn blit(&mut self, image: &ImageData, x: u32, y: u32) {
        self.ensure_pixel_height(y.saturating_add(image.height));
        self.mark_dirty_rows(y, y.saturating_add(image.height));
        self.blit_region(image, [0, 0, image.width, image.height], x, y);
    }

    fn blit_region(&mut self, image: &ImageData, src: [u32; 4], dst_x: u32, dst_y: u32) {
        let [src_x, src_y, w, h] = src;
        self.ensure_pixel_height(dst_y.saturating_add(h));
        self.mark_dirty_rows(dst_y, dst_y.saturating_add(h));
        let dst_stride = self.width as usize * 4;
        let src_stride = image.width as usize * 4;
        let row_bytes = w as usize * 4;
        let src_col = src_x as usize * 4;
        let dst_col = dst_x as usize * 4;
        for row in 0..h as usize {
            let src_start = (src_y as usize + row) * src_stride + src_col;
            let dst_start = (dst_y as usize + row) * dst_stride + dst_col;
            self.pixels[dst_start..dst_start + row_bytes]
                .copy_from_slice(&image.rgba[src_start..src_start + row_bytes]);
        }
    }

    /// Builds the draw list for the current screen.
    ///
    /// Text pictures are skipped here: they have no texture, and returning them is
    /// [`texts`]'s job.
    /// Packs one named asset and returns a single quad covering a sub-rectangle of it.
    ///
    /// The engine pause cursor is the first caller: `SystemFile/Text_Pause.png` is a
    /// vertical strip of animation frames and the engine picks one per blink phase, which
    /// no picture command can express. The destination is snapped like every other quad.
    pub fn sprite_from(
        &mut self,
        assets: &mut Assets,
        name: &str,
        number: i32,
        src: [u32; 4],
        dst: [f32; 4],
        alpha: f32,
    ) -> Option<SpriteQuad> {
        sprite_from_with(self, assets, name, number, src, dst, alpha).map(|entry| entry.quad)
    }

    pub fn sprites(&mut self, screen: &Screen, assets: &mut Assets) -> Vec<SpriteQuad> {
        self.sprites_with_panel_rect_excluding(screen, assets, None, &[])
    }

    /// [`Self::sprites`] with an optional final destination rectangle for one panel.
    ///
    /// The balloon frame grows upward for multi-line bodies without changing the
    /// script-owned Picture. The renderer supplies the adjusted panel rectangle
    /// here, so drawing never mutates the logical screen or a save snapshot.
    pub fn sprites_with_panel_rect(
        &mut self,
        screen: &Screen,
        assets: &mut Assets,
        panel_rect: Option<(i32, [f32; 4])>,
    ) -> Vec<SpriteQuad> {
        self.sprites_with_panel_rect_excluding(screen, assets, panel_rect, &[])
    }

    /// [`Self::sprites_with_panel_rect`] with pictures excluded before packing.
    ///
    /// The balloon renderer owns the whole message presentation, but the native
    /// `19500..19503` slots can still be live for input. Filtering them after
    /// packing used to enlarge the atlas content rectangle and upload their
    /// pixels even though they were never drawn. Excluding the slots here keeps
    /// both the panel pass and the sprite pass from decoding or packing them.
    pub fn sprites_with_panel_rect_excluding(
        &mut self,
        screen: &Screen,
        assets: &mut Assets,
        panel_rect: Option<(i32, [f32; 4])>,
        excluded: &[i32],
    ) -> Vec<SpriteQuad> {
        sprites_with_panel_rect_excluding_paged(self, screen, assets, panel_rect, excluded)
            .into_iter()
            .map(|entry| entry.quad)
            .collect()
    }
}

impl AtlasPacker for Atlas {
    fn add_asset_slot(&mut self, assets: &mut Assets, name: &str) -> Option<AtlasSlot> {
        let rect = self.add_asset(assets, name)?;
        Some(AtlasSlot {
            page: 0,
            page_size: [self.width, self.height],
            rect,
        })
    }

    fn add_asset_region_slot(
        &mut self,
        assets: &mut Assets,
        name: &str,
        src: [u32; 4],
    ) -> Option<AtlasSlot> {
        let rect = self.add_asset_region(assets, name, src)?;
        Some(AtlasSlot {
            page: 0,
            page_size: [self.width, self.height],
            rect,
        })
    }

    fn add_sysgraphic_slot(
        &mut self,
        shape: sysgraphic::Shape,
        w: u32,
        h: u32,
    ) -> Option<AtlasSlot> {
        let rect = self.add_sysgraphic(shape, w, h)?;
        Some(AtlasSlot {
            page: 0,
            page_size: [self.width, self.height],
            rect,
        })
    }

    fn source_size_slot(&self, name: &str) -> Option<[u32; 2]> {
        self.source_size(name)
    }
}

/// Packs one named asset into `atlas` and returns a single paged quad covering `src`.
pub fn sprite_from_with<P: AtlasPacker>(
    atlas: &mut P,
    assets: &mut Assets,
    name: &str,
    number: i32,
    src: [u32; 4],
    dst: [f32; 4],
    alpha: f32,
) -> Option<PagedSpriteQuad> {
    let slot = atlas.add_asset_slot(assets, name)?;
    Some(PagedSpriteQuad {
        page: slot.page,
        page_size: slot.page_size,
        quad: SpriteQuad {
            number,
            rect: snap(dst),
            uv: slot.rect.sub_uv(slot.page_size[0], slot.page_size[1], src),
            alpha,
            tint: [1.0, 1.0, 1.0],
            blend: 0,
        },
    })
}

/// Builds the paged draw list for `screen` with optional panel override and pre-pack exclusions.
pub fn sprites_with_panel_rect_excluding_paged<P: AtlasPacker>(
    atlas: &mut P,
    screen: &Screen,
    assets: &mut Assets,
    panel_rect: Option<(i32, [f32; 4])>,
    excluded: &[i32],
) -> Vec<PagedSpriteQuad> {
    let mut out = Vec::new();
    sprites_with_panel_rect_excluding_paged_into(
        atlas, screen, assets, panel_rect, excluded, &mut out,
    );
    out
}

/// Clears `out` and fills it with the sorted paged draw list for `screen`.
pub fn sprites_with_panel_rect_excluding_paged_into<P: AtlasPacker>(
    atlas: &mut P,
    screen: &Screen,
    assets: &mut Assets,
    panel_rect: Option<(i32, [f32; 4])>,
    excluded: &[i32],
    out: &mut Vec<PagedSpriteQuad>,
) {
    out.clear();
    // Window pictures (types 3 and 4) own a UI panel drawn from the 18x18 skin, with
    // their content painted on top. Panels are queued before the content loop and the
    // whole list is stably sorted by picture number afterwards, so a panel sits
    // directly under its own content and in script order relative to other pictures.
    let panels: Vec<Panel> = screen
        .iter()
        .filter_map(|picture| {
            if excluded.contains(&picture.number) {
                return None;
            }
            if !picture.kind.is_window() {
                return None;
            }
            // A window picture whose "file" is a built-in drawing command is not a
            // window: WOLF stores every system graphic as a type-3 command (all 375 of
            // them in this game are type 3), so without this test the author's
            // `<SQUARE>`, `<GRADX-999-274>` or `<TRI-DOWN>` would be painted as a nine-slice
            // panel from the default WindowBase.png and the drawing itself would never
            // appear. The skin path is untouched for every other window picture.
            if sysgraphic::parse(&picture.file).is_some() {
                return None;
            }
            let (w, h) = picture.window?;
            if w <= window::MIN_BOX || h <= window::MIN_BOX {
                return None;
            }
            // The anchor and the scale live in Picture::destination, the same law the
            // sprite pass and the message metrics use, so a centred panel lands centred.
            let dst = match panel_rect {
                Some((number, rect)) if number == picture.number => rect,
                _ => picture.destination(w as f32, h as f32),
            };
            // The balloon library parks its panels off screen between bubbles; a panel
            // that cannot touch the screen would still cost nine quads and a skin pack.
            if !crate::picture::on_screen(dst) {
                return None;
            }
            Some((
                picture.number,
                dst,
                picture.alpha(),
                tone_tint(picture),
                picture.blend,
                picture.window_skin(),
            ))
        })
        .collect();
    for (number, dst, alpha, tint, blend, skin_name) in panels {
        let Some(skin) = atlas.add_asset_slot(assets, skin_name) else {
            continue;
        };
        let tex = atlas.source_size_slot(skin_name).unwrap_or([0, 0]);
        // The cursor skin is a hollow selection frame, not a panel: fill it only when
        // it is used as a panel body (it never is in this game).
        let pieces = if skin_name.ends_with("CursorBase.png") {
            window::nine_slice_frame(dst, tex[0], tex[1], 4)
        } else if skin_name.contains("BalloonBase_CafeLatte") {
            if let Some(piece) = balloon_name_strip_piece(dst, tex[0], tex[1], skin_name) {
                vec![piece]
            } else {
                // The balloon library ships complete rounded skins, not the 18x18
                // 3 px border used by WindowBase. Keeping the generic 3 px corner
                // turned the 72x72 base_Round art into the wide rectangular strip
                // seen in the Godot capture. Cutting at half the short side
                // leaves no middle texel in the skin, so the centre and edges
                // vanish and only four corner patches are drawn. One third keeps
                // the rounded corners while preserving a stretchable middle:
                // 24 for the 72px base_Round, 16 for the 48px base_Square, and
                // 1 for the 3px-wide name strips.
                let corner = balloon_corner(tex[0], tex[1]);
                window::nine_slice_cornered(dst, tex[0], tex[1], corner)
            }
        } else {
            window::nine_slice(dst, tex[0], tex[1])
        };
        for piece in pieces {
            out.push(PagedSpriteQuad {
                page: skin.page,
                page_size: skin.page_size,
                quad: SpriteQuad {
                    number,
                    rect: snap(piece.rect),
                    uv: skin
                        .rect
                        .sub_uv(skin.page_size[0], skin.page_size[1], piece.src),
                    alpha,
                    tint,
                    blend,
                },
            });
        }
    }
    for quad in screen.quads(|name| assets.texture_size(name)) {
        if excluded.contains(&quad.number) {
            continue;
        }
        if quad.kind.is_text() || quad.src[2] == 0 || quad.src[3] == 0 {
            continue;
        }
        // Built-in system graphics are synthesised at exactly the size the quad asks
        // for and cached under their own key, so this branch never touches Assets -
        // whose loader rejects every name containing ':' and would treat the drawing
        // command as a missing file. Everything else keeps the original file path.
        let (slot, size) = match sysgraphic::parse(&quad.file) {
            Some(shape) => match atlas.add_sysgraphic_slot(shape, quad.src[2], quad.src[3]) {
                Some(slot) => (slot, [quad.src[2], quad.src[3]]),
                None => continue,
            },
            None => {
                // The quad already carries the cell it wants, so pack that cell. For an
                // ordinary picture this is the whole image; for a sprite sheet it is one
                // 400x650 character out of a 2400x1300 strip no atlas page could hold.
                let Some(slot) = atlas.add_asset_region_slot(assets, &quad.file, quad.src) else {
                    continue;
                };
                (slot, [quad.src[2], quad.src[3]])
            }
        };
        let uv = if slot.rect.w == size[0] && slot.rect.h == size[1] {
            slot.rect.uv(slot.page_size[0], slot.page_size[1])
        } else {
            slot.rect
                .sub_uv(slot.page_size[0], slot.page_size[1], quad.src)
        };
        out.push(PagedSpriteQuad {
            page: slot.page,
            page_size: slot.page_size,
            quad: SpriteQuad {
                number: quad.number,
                rect: snap(quad.dst),
                uv,
                alpha: quad.alpha,
                tint: [
                    f32::from(quad.tone[0]) / 255.0,
                    f32::from(quad.tone[1]) / 255.0,
                    f32::from(quad.tone[2]) / 255.0,
                ],
                blend: quad.blend,
            },
        });
    }
    for picture in screen.iter() {
        if excluded.contains(&picture.number) || picture.hidden || !picture.kind.is_text() {
            continue;
        }
        // The sprite pass owns only a pure image strip. A picture that mixes
        // text and images keeps the text pass, because the two passes cannot
        // share one pen and dropping the words would be worse.
        if !crate::textpic::is_inline_image_only(&picture.text) {
            continue;
        }
        let alpha = picture.alpha();
        if alpha <= 0.0 {
            continue;
        }
        let (dx, dy) = picture.effect_offset();
        // Measure the strip before placing it: the anchor moves the whole
        // block, so its size must be known before the first image is drawn.
        let mut lines: Vec<Vec<([f32; 2], String)>> = vec![Vec::new()];
        for token in wolf_format::messagetext::tokenize(&picture.text) {
            match token {
                wolf_format::messagetext::TextToken::Newline => {
                    lines.push(Vec::new());
                }
                wolf_format::messagetext::TextToken::Image(ref path)
                | wolf_format::messagetext::TextToken::ImageNearest(ref path) => {
                    let norm = path.replace('\\', "/");
                    let Some(size) = assets.texture_size(&norm) else {
                        continue;
                    };
                    let Some(current_line) = lines.last_mut() else {
                        continue;
                    };
                    current_line.push(([size.0 as f32, size.1 as f32], norm));
                }
                _ => {}
            }
        }
        let line_widths: Vec<f32> = lines
            .iter()
            .map(|line| line.iter().map(|(size, _)| size[0]).sum())
            .collect();
        let line_heights: Vec<f32> = lines
            .iter()
            .map(|line| line.iter().map(|(size, _)| size[1]).fold(0.0_f32, f32::max))
            .collect();
        let block_w = line_widths.iter().copied().fold(0.0_f32, f32::max);
        let block_h: f32 = line_heights.iter().sum();
        let scale_x = picture.scale.unsigned_abs() as f32 / crate::picture::SCALE_ONE as f32;
        let scale_y = picture.scale_y.unsigned_abs() as f32 / crate::picture::SCALE_ONE as f32;
        let (origin_x, origin_y) = crate::textpic::anchor_origin(
            picture.anchor,
            picture.x as f32 + dx,
            picture.y as f32 + dy,
            block_w * scale_x,
            block_h * scale_y,
        );
        let mut line_top = 0.0_f32;
        for (index, line) in lines.iter().enumerate() {
            let mut line_x = 0.0_f32;
            for (size, norm) in line {
                let dst = [
                    origin_x + line_x * scale_x,
                    origin_y + line_top * scale_y,
                    size[0] * scale_x,
                    size[1] * scale_y,
                ];
                let Some(slot) = atlas.add_asset_region_slot(
                    assets,
                    norm,
                    [0, 0, size[0] as u32, size[1] as u32],
                ) else {
                    continue;
                };
                let uv = slot.rect.uv(slot.page_size[0], slot.page_size[1]);
                if crate::picture::on_screen(dst) {
                    out.push(PagedSpriteQuad {
                        page: slot.page,
                        page_size: slot.page_size,
                        quad: SpriteQuad {
                            number: picture.number,
                            rect: snap(dst),
                            uv,
                            alpha,
                            tint: tone_tint(picture),
                            blend: picture.blend,
                        },
                    });
                }
                line_x += size[0];
            }
            line_top += line_heights[index];
        }
    }
    out.sort_by_key(|entry| entry.quad.number);
}

/// Text pictures on the current screen, for the glyph pass.
#[must_use]
pub fn texts(screen: &Screen) -> Vec<TextQuad> {
    screen
        .quads(|_| None)
        .into_iter()
        .filter(|quad| quad.kind.is_text() && !quad.text.is_empty())
        .map(|quad| TextQuad {
            number: quad.number,
            // WOLF message markup (font size, colour, alignment, line breaks) is
            // display control, not characters: a renderer handed the raw string would
            // draw the escapes. The tokenizer keeps a lossless view for tools/tests;
            // the screen wants the stripped one (see wolf-format::messagetext).
            text: wolf_format::messagetext::strip(&quad.text),
            rect: quad.dst,
            alpha: quad.alpha,
            // One quad per picture: no style split here. `Game::text_quads` is the
            // markup-aware path and fills the three fields below.
            font_px: 0.0,
            colour: [255, 255, 255],
            outline: false,
            weight: 700,
        })
        .collect()
}

/// Snaps a destination rectangle to whole pixels.
///
/// WOLF positions pictures in integers anyway, but two things introduce fractions: the
/// scale percent multiplication, and the half-extent shift of a centre-anchored picture.
/// The origin truncates, because the engine hands float coordinates to a blit that casts
/// them to int; the retail title banner (606x35 at y 520, centre anchor) lands on row 502,
/// not 503, which is only reproducible by truncating 502.5. The extent rounds instead, so
/// nearest-neighbour sampling stays on exact texel edges and a 16 px chip never shows a
/// half-pixel seam.
fn snap(rect: [f32; 4]) -> [f32; 4] {
    [
        rect[0].trunc(),
        rect[1].trunc(),
        rect[2].round().max(1.0),
        rect[3].round().max(1.0),
    ]
}

/// The logical screen size, re-exported so callers need not know where it lives.
pub const LOGICAL: [u32; 2] = [SCREEN_W, SCREEN_H];

/// Corner cut for the CafeLatte balloon skins.
///
/// Their source art is a complete rounded panel rather than a thin border. A
/// half-side cut makes `split()` produce a zero-width middle column, which
/// silently drops the centre and edge pieces. A third retains the rounded
/// corners and leaves a real middle texel for the nine-slice stretch.
fn balloon_corner(width: u32, height: u32) -> u32 {
    (width.min(height) / 3).max(1)
}

/// The stretchable centre of a CafeLatte name-plate strip.
///
/// `nameL(Green)_Base.png` is 3x72 and `nameS(Green)_Base.png` is 3x48. They are
/// not nine-slice skins: the top two thirds are fully transparent padding and only
/// the bottom third is the grey body of the plate. Stretching the whole strip into
/// the window box painted that transparent white padding as a pale rectangle over
/// the speaker name. The four corner pictures (`nameL(Green)_Corner.png`) place
/// their 16x24 caps at the bottom of their 32x48 cells, so the body has to keep
/// its natural height and sit on the bottom edge of its window box as well.
///
/// Returns `None` for every other CafeLatte skin, which keeps `base_Round`,
/// `base_Square`, `pauseL` and the corner pieces on the existing nine-slice path.
fn balloon_name_strip_piece(
    dst: [f32; 4],
    width: u32,
    height: u32,
    skin_name: &str,
) -> Option<window::WindowPiece> {
    let is_name_strip = width <= 4
        && height > 2
        && (skin_name.ends_with("nameL(Green)_Base.png")
            || skin_name.ends_with("nameS(Green)_Base.png"));
    if !is_name_strip {
        return None;
    }
    let body_height = (height / 3).max(1);
    let dst_height = dst[3].max(0.0);
    if dst_height <= 0.0 {
        return None;
    }
    let draw_height = dst_height.min(body_height as f32);
    Some(window::WindowPiece {
        rect: [
            dst[0],
            dst[1] + dst_height - draw_height,
            dst[2],
            draw_height,
        ],
        src: [0, height - body_height, width, body_height],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32, fill: u8) -> ImageData {
        ImageData::new(w, h, vec![fill; (w * h * 4) as usize]).expect("image")
    }

    fn rgba_image(w: u32, h: u32, pixels: &[u8]) -> ImageData {
        ImageData::new(w, h, pixels.to_vec()).expect("rgba image")
    }

    #[test]
    fn content_pixels_crop_the_empty_tail_without_moving_source_coordinates() {
        let mut atlas = Atlas::with_size(8, 8);
        assert_eq!(atlas.content_size(), [0, 0]);
        assert!(atlas.content_pixels().is_empty());

        atlas
            .add("red", &rgba_image(3, 2, &[255, 0, 0, 255].repeat(6)))
            .expect("red");
        atlas
            .add("green", &rgba_image(1, 4, &[0, 255, 0, 255].repeat(4)))
            .expect("green");

        assert_eq!(
            atlas.content_size(),
            [3, 6],
            "content size is the packed bottom-right, not the 8x8 page"
        );
        assert_eq!(
            atlas.content_size_aligned(ATLAS_HEIGHT_ALIGN),
            [8, 8],
            "aligned size clamps to backing page"
        );
        let mut sized = vec![0; 4 * 6 * 4];
        assert!(atlas.copy_content_pixels_size([4, 6], &mut sized));
        assert!(!atlas.copy_content_pixels_size([9, 1], &mut sized));
        assert!(atlas.copy_content_pixels_size([0, 0], &mut []));
        let cropped = atlas.content_pixels();
        assert_eq!(cropped.len(), 3 * 6 * 4);
        let pixel = |x: usize, y: usize| {
            let at = (y * 3 + x) * 4;
            &cropped[at..at + 4]
        };
        assert_eq!(pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel(2, 1), [255, 0, 0, 255]);
        assert_eq!(pixel(0, 2), [0, 255, 0, 255]);
        assert_eq!(pixel(0, 5), [0, 255, 0, 255]);
        assert_eq!(pixel(2, 5), [0, 0, 0, 0]);

        // The front-end can fill its PackedByteArray directly instead of
        // allocating this Vec and then copying it a second time.
        let mut direct = vec![0; cropped.len()];
        assert!(atlas.copy_content_pixels(&mut direct));
        assert_eq!(direct, cropped);
        let mut short = vec![0; cropped.len() - 1];
        assert!(
            !atlas.copy_content_pixels(&mut short),
            "a short destination must not be partially trusted"
        );
    }

    #[test]
    fn a_full_page_is_dropped_at_the_next_frame_boundary() {
        let mut atlas = Atlas::with_size(8, 8);
        let first = atlas.add("first", &image(8, 8, 0x11)).expect("first");
        let revision = atlas.revision();
        // Nothing can fit beside a full page; the packer asks for a clean one.
        assert!(atlas.add("second", &image(8, 8, 0x22)).is_none());
        assert_eq!(atlas.len(), 1, "the old entry is still there this frame");
        atlas.begin_frame();
        assert_eq!(atlas.len(), 0, "the page was not cleared");
        assert!(
            atlas.revision() > revision,
            "the reset must change the revision"
        );
        // The visible picture repacks exactly where it was before.
        let again = atlas.add("first", &image(8, 8, 0x11)).expect("first again");
        assert_eq!(again, first);
    }

    #[test]
    fn an_image_too_large_for_an_empty_page_does_not_cause_resets() {
        let mut atlas = Atlas::with_size(8, 8);
        atlas.add("small", &image(4, 4, 0x11)).expect("small");
        // 9 px wide is not a full-page miss: it can never fit, so a reset would be
        // wasted work on every frame.
        assert!(atlas.add("wide", &image(9, 1, 0x22)).is_none());
        atlas.begin_frame();
        assert_eq!(atlas.len(), 1, "a too-large image must not clear the page");
    }

    #[test]
    fn a_revision_changes_when_and_only_when_pixels_change() {
        let mut atlas = Atlas::with_size(16, 16);
        let start = atlas.revision();
        atlas.begin_frame();
        assert_eq!(atlas.revision(), start, "nothing to clear, no new content");
        atlas.add("a", &image(8, 8, 0x33)).expect("a");
        assert!(atlas.revision() > start);
        let after_add = atlas.revision();
        // Re-adding a cached key leaves the pixels untouched.
        atlas.add("a", &image(8, 8, 0x44)).expect("cached");
        assert_eq!(atlas.revision(), after_add);
    }

    #[test]
    fn clear_preserving_revision_clears_entries_and_strictly_advances_revision() {
        let mut atlas = Atlas::with_size(16, 16);
        atlas.add("a", &image(8, 8, 0x33)).expect("a");
        assert_eq!(atlas.len(), 1);
        let rev_after_add = atlas.revision();

        atlas.clear_preserving_revision();
        assert_eq!(atlas.len(), 0);
        assert!(atlas.revision() > rev_after_add);
        assert!(atlas.revision() > 0);

        let rev_after_first_clear = atlas.revision();
        atlas.clear_preserving_revision();
        assert!(atlas.revision() > rev_after_first_clear);
    }

    #[test]
    fn shelf_packing_fills_a_row_before_opening_a_new_one() {
        let mut atlas = Atlas::with_size(16, 16);
        let a = atlas.add("a", &image(8, 4, 0x11)).expect("a");
        let b = atlas.add("b", &image(8, 4, 0x22)).expect("b");
        assert_eq!(
            a,
            AtlasRect {
                x: 0,
                y: 0,
                w: 8,
                h: 4
            }
        );
        assert_eq!(
            b,
            AtlasRect {
                x: 8,
                y: 0,
                w: 8,
                h: 4
            }
        );
        // Third 8x4 does not fit next to b, so it opens a shelf below the first one.
        let c = atlas.add("c", &image(8, 4, 0x33)).expect("c");
        assert_eq!(
            c,
            AtlasRect {
                x: 0,
                y: 4,
                w: 8,
                h: 4
            }
        );
        assert_eq!(atlas.len(), 3);
    }

    #[test]
    fn pixels_land_where_the_rectangle_says() {
        let mut atlas = Atlas::with_size(4, 4);
        let rect = atlas.add("px", &image(2, 1, 0xAB)).expect("px");
        assert_eq!(
            rect,
            AtlasRect {
                x: 0,
                y: 0,
                w: 2,
                h: 1
            }
        );
        // Two RGBA pixels of 0xAB at the start of the buffer.
        assert_eq!(&atlas.pixels()[..8], &[0xAB; 8]);
        // The rest of the atlas is still untouched.
        assert!(atlas.pixels()[8..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn the_same_name_is_packed_once() {
        let mut atlas = Atlas::with_size(16, 16);
        let first = atlas.add("dup", &image(4, 4, 0x10)).expect("first");
        let second = atlas.add("dup", &image(4, 4, 0x99)).expect("second");
        assert_eq!(first, second);
        assert_eq!(atlas.len(), 1);
        // The second call must not overwrite the pixels.
        assert_eq!(atlas.pixels()[0], 0x10);
    }

    #[test]
    fn an_image_that_cannot_fit_is_refused_instead_of_panicking() {
        let mut atlas = Atlas::with_size(8, 8);
        assert!(atlas.add("wide", &image(9, 1, 0)).is_none());
        assert!(atlas.add("tall", &image(1, 9, 0)).is_none());
        assert!(atlas.add("empty", &image(0, 0, 0)).is_none());
        // A full atlas refuses new work but keeps answering for what it already holds.
        assert!(atlas.add("ok", &image(8, 8, 1)).is_some());
        assert!(atlas.add("more", &image(4, 4, 2)).is_none());
        assert!(atlas.entry("ok").is_some());
        // Nothing was refused silently: every `None` above is on the record.
        let misses: Vec<(&str, AtlasMissReason)> = atlas
            .misses()
            .iter()
            .map(|miss| (miss.key.as_str(), miss.reason))
            .collect();
        assert_eq!(
            misses,
            [
                ("wide", AtlasMissReason::TooLarge),
                ("tall", AtlasMissReason::TooLarge),
                ("empty", AtlasMissReason::Empty),
                ("more", AtlasMissReason::Full),
            ]
        );
    }

    #[test]
    fn the_default_page_is_4096_which_is_what_the_retail_saves_need() {
        // A restored save stacks three character layers and needs 129% of a 2048 page
        // (docs/HSCENE.md 4.1), so the shipped page size is part of the contract.
        assert_eq!(ATLAS_SIZE, 4096);
        let atlas = Atlas::new();
        assert_eq!(atlas.size(), [4096, 4096]);
        assert_eq!(atlas.pixels().len(), 0);
        assert_eq!(atlas.pixels.capacity(), 0);
        assert_eq!(atlas.allocated_height(), 0);
    }

    #[test]
    fn atlas_cpu_buffer_starts_empty_and_grows_in_aligned_row_steps() {
        let mut atlas = Atlas::new();
        assert!(atlas.has_pixels());
        assert_eq!(atlas.pixels().len(), 0);
        assert_eq!(atlas.pixels.capacity(), 0);
        assert_eq!(atlas.allocated_height(), 0);

        let a = atlas.add("small", &image(100, 100, 0x3A)).expect("small");
        assert_eq!(
            a,
            AtlasRect {
                x: 0,
                y: 0,
                w: 100,
                h: 100
            }
        );
        assert_eq!(atlas.allocated_height(), ATLAS_HEIGHT_ALIGN);
        assert_eq!(atlas.pixels().len(), 4096 * ATLAS_HEIGHT_ALIGN as usize * 4);

        // Taller than shelf 0 (100 px), so this opens shelf 1 at y=100..300 (> 256).
        let b = atlas.add("wide", &image(3000, 200, 0x7C)).expect("wide");
        assert_eq!(
            b,
            AtlasRect {
                x: 0,
                y: 100,
                w: 3000,
                h: 200
            }
        );
        assert_eq!(atlas.allocated_height(), ATLAS_HEIGHT_ALIGN * 2);
        assert_eq!(
            atlas.pixels().len(),
            4096 * (ATLAS_HEIGHT_ALIGN as usize * 2) * 4
        );

        // Both packed entries retain their exact pixel bytes across buffer growth.
        assert_eq!(&atlas.pixels()[..4], &[0x3A; 4]);
        let b_offset = (100 * 4096) * 4;
        assert_eq!(&atlas.pixels()[b_offset..b_offset + 4], &[0x7C; 4]);
    }

    #[test]
    fn copy_content_pixels_size_zero_fills_rows_beyond_allocated_height() {
        let mut atlas = Atlas::with_size(512, 1024);
        atlas
            .add(
                "top",
                &rgba_image(40, 30, &[12, 34, 56, 255].repeat(40 * 30)),
            )
            .expect("top");
        assert_eq!(atlas.allocated_height(), ATLAS_HEIGHT_ALIGN);
        assert_eq!(atlas.content_size_aligned(ATLAS_HEIGHT_ALIGN), [256, 256]);

        let aligned = atlas.content_size_aligned(ATLAS_HEIGHT_ALIGN);
        let mut aligned_out = vec![0xEEu8; (aligned[0] * aligned[1] * 4) as usize];
        assert!(atlas.copy_content_pixels_size(aligned, &mut aligned_out));
        assert_eq!(&aligned_out[..4], &[12, 34, 56, 255]);
        assert_eq!(
            &aligned_out[(30 * 256 * 4)..(30 * 256 * 4 + 4)],
            &[0, 0, 0, 0]
        );

        // Requesting taller than `allocated_height()` (256 + 64 = 320, and full 1024)
        // must never slice out of bounds and must cleanly zero-fill unwritten rows.
        for target_h in [atlas.allocated_height() + 64, 1024] {
            let mut out = vec![0xDDu8; (512 * target_h * 4) as usize];
            assert!(atlas.copy_content_pixels_size([512, target_h], &mut out));
            assert_eq!(&out[..4], &[12, 34, 56, 255]);
            let last_packed = ((29 * 512) + 39) * 4;
            assert_eq!(&out[last_packed..last_packed + 4], &[12, 34, 56, 255]);
            let tail_start = (atlas.allocated_height() as usize) * 512 * 4;
            assert!(out[tail_start..].iter().all(|&b| b == 0));
        }

        // Empty non-dropped page also zero-fills safely without allocating backing RAM.
        let fresh = Atlas::new();
        let mut out = vec![0xAAu8; 64 * 64 * 4];
        assert!(fresh.copy_content_pixels_size([64, 64], &mut out));
        assert!(out.iter().all(|&b| b == 0));
    }

    #[test]
    fn clear_preserving_revision_and_clear_reusing_buffer_respect_memory_bounds() {
        let mut atlas = Atlas::new();
        atlas.add("tile", &image(100, 100, 0x55)).expect("tile");
        assert_eq!(atlas.allocated_height(), ATLAS_HEIGHT_ALIGN);
        assert_eq!(atlas.pixels().len(), 4096 * 256 * 4);

        // Reusing buffer keeps only the 4 MiB already allocated and does not inflate to 64 MiB.
        let ptr_before = atlas.pixels().as_ptr();
        atlas.clear_page_reusing_buffer();
        assert!(atlas.has_pixels());
        assert_eq!(atlas.allocated_height(), ATLAS_HEIGHT_ALIGN);
        assert_eq!(atlas.pixels().len(), 4096 * 256 * 4);
        assert_eq!(atlas.pixels().as_ptr(), ptr_before);
        assert!(atlas.pixels().iter().all(|&b| b == 0));

        // Dropping pixels followed by clear_page_reusing_buffer stays empty until next pack.
        atlas.drop_pixels();
        assert!(!atlas.has_pixels());
        atlas.clear_page_reusing_buffer();
        assert!(atlas.has_pixels());
        assert!(atlas.pixels().is_empty());
        assert_eq!(atlas.allocated_height(), 0);

        atlas.add("again", &image(100, 100, 0x99)).expect("again");
        assert_eq!(atlas.allocated_height(), ATLAS_HEIGHT_ALIGN);
        assert_eq!(atlas.pixels().len(), 4096 * 256 * 4);

        // Background trim (`clear_preserving_revision`) releases backing capacity completely.
        let rev_before = atlas.revision();
        atlas.clear_preserving_revision();
        assert!(atlas.has_pixels());
        assert!(atlas.is_empty());
        assert!(atlas.pixels().is_empty());
        assert_eq!(atlas.pixels.capacity(), 0);
        assert_eq!(atlas.allocated_height(), 0);
        assert!(atlas.revision() > rev_before);
    }

    #[test]
    fn an_image_too_big_for_a_2048_page_fits_on_the_shipped_page() {
        // `Picture/stand_imouto_paja2.png` is 2400x1300. One 400x650 cell of it fits either
        // page, but the sheet itself - and any full-bleed background of that size - only
        // fits once the page grows, which is exactly what the retail saves ran into.
        let sheet = image(2400, 1300, 0x5A);
        let mut small = Atlas::with_size(2048, 2048);
        assert!(small.add("sheet", &sheet).is_none());
        assert_eq!(small.misses()[0].reason, AtlasMissReason::TooLarge);
        assert_eq!(small.misses()[0].size, [2400, 1300]);

        let mut shipped = Atlas::with_size(ATLAS_SIZE, ATLAS_SIZE);
        let rect = shipped.add("sheet", &sheet).expect("fits on 4096");
        assert_eq!((rect.w, rect.h), (2400, 1300));
        assert!(shipped.misses().is_empty());
    }

    #[test]
    fn a_page_that_runs_out_of_rows_reports_the_names_that_were_dropped() {
        // Four 8x2 rows fill an 8x8 page exactly; the fifth has nowhere to go.
        let mut atlas = Atlas::with_size(8, 8);
        for index in 0..4 {
            atlas
                .add(&format!("row{index}"), &image(8, 2, index as u8))
                .expect("row");
        }
        assert!(atlas.add("late", &image(8, 2, 9)).is_none());
        let warnings = atlas.take_warnings();
        assert_eq!(warnings, ["atlas full: late"]);
        // Draining clears the record so the next frame starts empty.
        assert!(atlas.take_warnings().is_empty());
        assert!(atlas.misses().is_empty());
    }

    #[test]
    fn a_picture_refused_every_frame_is_reported_once() {
        let mut atlas = Atlas::with_size(8, 8);
        for _ in 0..60 {
            assert!(atlas.add("huge", &image(64, 64, 1)).is_none());
        }
        assert_eq!(atlas.misses().len(), 1, "one line, not sixty");
        assert_eq!(atlas.misses()[0].key, "huge");
        // Once the caller drains, the same key may be reported again next frame.
        atlas.take_warnings();
        assert!(atlas.add("huge", &image(64, 64, 1)).is_none());
        assert_eq!(atlas.misses().len(), 1);
    }

    #[test]
    fn a_failed_asset_load_is_a_miss_not_a_quiet_continue() {
        let mut atlas = Atlas::with_size(64, 64);
        let mut assets = Assets::new("no-such-root");
        assert!(atlas
            .add_asset(&mut assets, "Picture/missing.png")
            .is_none());
        assert_eq!(
            atlas.misses(),
            [AtlasMiss {
                key: "Picture/missing.png".to_owned(),
                size: [0, 0],
                reason: AtlasMissReason::LoadFailed,
            }]
        );
        // A cell request on a missing file is the same class of failure.
        assert!(atlas
            .add_asset_region(&mut assets, "Picture/missing.png", [0, 0, 8, 8])
            .is_none());
        assert_eq!(atlas.misses().len(), 2);
    }

    #[test]
    fn a_system_graphic_that_the_shape_refuses_is_a_miss_too() {
        let mut atlas = Atlas::with_size(64, 64);
        // A zero-width `<LINE>` has no pixels to draw (sysgraphic::render returns None).
        assert!(atlas
            .add_sysgraphic(sysgraphic::Shape::Line, 0, 1)
            .is_none());
        assert_eq!(atlas.misses()[0].reason, AtlasMissReason::Empty);
        assert!(atlas.misses()[0].key.starts_with("<sysgraphic:"));
        // The same shape at a usable size packs and clears nothing.
        assert!(atlas
            .add_sysgraphic(sysgraphic::Shape::Line, 32, 1)
            .is_some());
        assert_eq!(atlas.misses().len(), 1);
    }

    #[test]
    fn uv_rectangles_span_the_rect_and_sub_rects_stay_inside_it() {
        let mut atlas = Atlas::with_size(32, 32);
        let rect = atlas.add("uv", &image(16, 8, 0)).expect("uv");
        assert_eq!(rect.uv(32, 32), [0.0, 0.0, 0.5, 0.25]);
        // A sub-rect of the right half of that image.
        let sub = rect.sub_uv(32, 32, [8, 0, 8, 8]);
        assert_eq!(sub, [8.0 / 32.0, 0.0, 16.0 / 32.0, 8.0 / 32.0]);
        // Asking for more than the image holds clamps instead of running into neighbours.
        let clamped = rect.sub_uv(32, 32, [8, 4, 99, 99]);
        assert_eq!(clamped, [8.0 / 32.0, 4.0 / 32.0, 16.0 / 32.0, 8.0 / 32.0]);
    }

    #[test]
    fn fill_ratio_counts_only_packed_pixels() {
        let mut atlas = Atlas::with_size(4, 4);
        assert!(atlas.is_empty());
        assert_eq!(atlas.fill_ratio(), 0.0);
        atlas.add("half", &image(4, 2, 0)).expect("half");
        assert!((atlas.fill_ratio() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn a_text_picture_produces_no_quad_but_does_surface_as_text() {
        use crate::picture::Screen;
        let mut screen = Screen::new();
        screen.apply(&wolf_vm::PictureCmd {
            number: 12500,
            kind: 2,
            action: wolf_vm::exec::PictureAction::Draw,
            file: String::new(),
            text: "hello".to_owned(),
            args: vec![0, 300, 200, 1, 255, 855, 200, 100, 0],
            animate: Vec::new(),
            keep_shift: false,
            relative: false,
            scale_mode: 0,
            anchor: 0,
            owner_event: None,
            span: None,
        });
        let mut atlas = Atlas::with_size(8, 8);
        let mut assets = Assets::new("no-such-root");
        assert!(atlas.sprites(&screen, &mut assets).is_empty());
        let texts = texts(&screen);
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].rect, [855.0, 200.0, 300.0, 200.0]);
        assert_eq!(texts[0].text, "hello");
    }

    #[test]
    fn a_window_picture_paints_its_skin_under_the_content() {
        use crate::picture::Screen;
        use crate::window;
        let mut screen = Screen::new();
        screen.apply(&wolf_vm::PictureCmd {
            number: 12500,
            kind: 4,
            action: wolf_vm::exec::PictureAction::Draw,
            file: String::new(),
            text: "notice".to_owned(),
            args: vec![0, 300, 200, 1, 255, 855, 200, 100, 0],
            animate: Vec::new(),
            keep_shift: false,
            relative: false,
            scale_mode: 0,
            anchor: 0,
            owner_event: None,
            span: None,
        });
        let mut atlas = Atlas::with_size(64, 64);
        // Pre-pack the skin so the atlas never touches the filesystem: add_asset
        // returns the existing rectangle and the panel geometry is what is tested.
        let skin = atlas.add(window::SKIN, &image(18, 18, 0x7F)).expect("skin");
        let mut assets = Assets::new("no-such-root");
        let quads = atlas.sprites(&screen, &mut assets);
        assert_eq!(quads.len(), 9, "nine-slice of the 18x18 skin");
        // Frame 3 px, body stretched: 300-6 = 294 wide, 200-6 = 194 tall.
        assert_eq!(quads[0].rect, [855.0, 200.0, 3.0, 3.0]);
        assert_eq!(quads[4].rect, [858.0, 203.0, 294.0, 194.0]);
        assert_eq!(quads[8].rect, [1152.0, 397.0, 3.0, 3.0]);
        assert!(quads.iter().all(|quad| quad.number == 12500));
        assert!(quads.iter().all(|quad| (quad.alpha - 1.0).abs() < 1e-6));
        assert_eq!(atlas.entry(window::SKIN), Some(skin));
        // Type 4 is not text: it names a FILE through a string variable, so an empty name
        // falls back to the default skin and nothing goes to the glyph pass.
        assert_eq!(texts(&screen).len(), 0);
    }

    #[test]
    fn cafe_latte_balloon_skins_keep_their_stretchable_middle() {
        use crate::window;

        assert_eq!(balloon_corner(72, 72), 24);
        assert_eq!(balloon_corner(48, 48), 16);
        assert_eq!(balloon_corner(3, 72), 1);
        // The 3x72 / 3x48 name bodies are one-dimensional strips and take the
        // dedicated bottom-band path, not the nine-slice path.
        for (width, height) in [(72, 72), (48, 48)] {
            let corner = balloon_corner(width, height);
            let pieces =
                window::nine_slice_cornered([222.0, 506.0, 580.0, 60.0], width, height, corner);
            assert_eq!(
                pieces.len(),
                9,
                "{width}x{height} balloon skin must keep all nine pieces"
            );
        }
    }

    #[test]
    fn cafe_latte_name_strips_use_only_the_opaque_bottom_band() {
        // The name strips are 3x72 / 3x48 with the top two thirds fully
        // transparent. Only the bottom third is the grey body that has to line
        // up with the 16x24 rounded caps. Stretching the whole strip into the
        // 48x34 window painted the transparent white padding as a pale block.
        let long = balloon_name_strip_piece(
            [222.0, 476.0, 48.0, 34.0],
            3,
            72,
            "BalloonBase_CafeLatte/[CafeLatte]nameL(Green)_Base.png",
        )
        .expect("nameL base is a name strip");
        assert_eq!(long.src, [0, 48, 3, 24], "only the opaque bottom third");
        assert_eq!(
            long.rect,
            [222.0, 486.0, 48.0, 24.0],
            "the body sits on the window's bottom edge, level with the caps"
        );

        let short = balloon_name_strip_piece(
            [0.0, 10.0, 40.0, 24.0],
            3,
            48,
            "BalloonBase_CafeLatte/[CafeLatte]nameS(Green)_Base.png",
        )
        .expect("nameS base is a name strip");
        assert_eq!(short.src, [0, 32, 3, 16]);
        assert_eq!(short.rect, [0.0, 18.0, 40.0, 16.0]);

        // The rounded panel skins keep the generic nine-slice path.
        assert!(balloon_name_strip_piece(
            [0.0, 0.0, 580.0, 60.0],
            72,
            72,
            "BalloonBase_CafeLatte/[CafeLatte]base_Round.png"
        )
        .is_none());
        assert!(balloon_name_strip_piece(
            [0.0, 0.0, 48.0, 34.0],
            3,
            72,
            "SystemFile/WindowBase.png"
        )
        .is_none());
    }

    /// A `150` command for a built-in drawing, in the shape the interpreter emits it.
    fn shape_picture(
        number: i32,
        file: &str,
        box_size: (i32, i32),
        at: (i32, i32),
    ) -> wolf_vm::PictureCmd {
        wolf_vm::PictureCmd {
            number,
            // Every built-in graphic in this game is a type-3 (window/file) command.
            kind: 3,
            action: wolf_vm::exec::PictureAction::Draw,
            file: file.to_owned(),
            text: String::new(),
            args: vec![0, box_size.0, box_size.1, 1, 255, at.0, at.1, 100, 0],
            animate: Vec::new(),
            keep_shift: false,
            relative: false,
            scale_mode: 0,
            anchor: 0,
            owner_event: None,
            span: None,
        }
    }

    #[test]
    fn a_system_graphic_becomes_a_quad_under_its_own_key_instead_of_a_skin() {
        let mut screen = Screen::new();
        // The retail progress bar: `<SQUARE>FRAME` 120x5 at (320, 342).
        screen.apply(&shape_picture(40, "<SQUARE>FRAME", (120, 5), (320, 342)));
        let mut atlas = Atlas::with_size(256, 256);
        let mut assets = Assets::new("no-such-root");
        let quads = atlas.sprites(&screen, &mut assets);
        assert_eq!(
            quads.len(),
            1,
            "the drawing, and no nine-slice skin under it"
        );
        let key = sysgraphic::atlas_key(sysgraphic::Shape::SquareFrame, 120, 5);
        assert!(
            key.starts_with("<sysgraphic:") && key.contains("120x5"),
            "unexpected key {key}"
        );
        let rect = atlas.entry(&key).expect("packed under the sysgraphic key");
        assert_eq!((rect.w, rect.h), (120, 5));
        assert_eq!(quads[0].rect, [320.0, 342.0, 120.0, 5.0]);
        assert_eq!(quads[0].uv, rect.uv(256, 256));
        // A frame is a hollow white rectangle: the border is opaque, the middle is not.
        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let offset = ((rect.y + y) * 256 + rect.x + x) as usize * 4;
            let slice = &atlas.pixels()[offset..offset + 4];
            [slice[0], slice[1], slice[2], slice[3]]
        };
        assert_eq!(pixel(0, 0), [255, 255, 255, 255]);
        assert_eq!(pixel(60, 2)[3], 0, "the interior stays transparent");
        // The window skin was never asked for, so it was never packed.
        assert_eq!(atlas.len(), 1);
        assert!(atlas.entry(crate::window::SKIN).is_none());
    }

    #[test]
    fn a_zero_height_line_still_reaches_the_atlas_as_one_pixel() {
        let mut screen = Screen::new();
        // All 7 `<LINE>` instructions in the game arrive with h = 0.
        screen.apply(&shape_picture(41, "<LINE>", (400, 0), (10, 20)));
        let mut atlas = Atlas::with_size(512, 16);
        let mut assets = Assets::new("no-such-root");
        let quads = atlas.sprites(&screen, &mut assets);
        assert_eq!(quads.len(), 1);
        assert_eq!(quads[0].rect, [10.0, 20.0, 400.0, 1.0]);
        let key = sysgraphic::atlas_key(sysgraphic::Shape::Line, 400, 1);
        assert!(atlas.entry(&key).is_some(), "a 400x1 rule is packed");
    }

    #[test]
    fn a_name_that_is_not_a_system_graphic_keeps_the_old_path() {
        // `<C>` is text markup and a real path is a real path: neither may be mistaken for
        // a drawing, so both fall through to the file lookup, which finds nothing here.
        assert!(sysgraphic::parse("<C>").is_none());
        assert!(sysgraphic::parse("Picture/frame.png").is_none());
        let mut screen = Screen::new();
        screen.apply(&shape_picture(42, "<C>", (8, 8), (0, 0)));
        let mut atlas = Atlas::with_size(64, 64);
        let mut assets = Assets::new("no-such-root");
        assert!(atlas.sprites(&screen, &mut assets).is_empty());
        assert!(atlas.is_empty());

        // A window picture that names a real file is drawn with THAT file as its skin: the
        // system-graphic tests above must not have stolen the nine-slice path, and the skin
        // is no longer hard-wired to window::SKIN (common event 63 passes its own).
        let mut screen = Screen::new();
        screen.apply(&wolf_vm::PictureCmd {
            number: 7,
            kind: 3,
            action: wolf_vm::exec::PictureAction::Draw,
            file: "SystemFile/panel.png".to_owned(),
            text: String::new(),
            args: vec![0, 300, 200, 1, 255, 855, 200, 100, 0],
            animate: Vec::new(),
            keep_shift: false,
            relative: false,
            scale_mode: 0,
            anchor: 0,
            owner_event: None,
            span: None,
        });
        let mut atlas = Atlas::with_size(64, 64);
        let skin = atlas
            .add("SystemFile/panel.png", &image(18, 18, 0x7F))
            .expect("skin");
        let quads = atlas.sprites(&screen, &mut assets);
        assert_eq!(quads.len(), 9, "nine-slice of the named 18x18 skin");
        assert_eq!(quads[0].rect, [855.0, 200.0, 3.0, 3.0]);
        assert_eq!(quads[4].rect, [858.0, 203.0, 294.0, 194.0]);
        assert_eq!(atlas.entry("SystemFile/panel.png"), Some(skin));
        // The skin is the only thing in the atlas: no drawing was synthesised for it.
        assert_eq!(atlas.len(), 1);
    }

    #[test]
    fn picture_blend_propagates_through_screen_quad_to_sprite_quad() {
        let mut screen = Screen::new();
        for blend in 0..=3 {
            let mut cmd = shape_picture(10 + blend, "<SQUARE>", (20, 20), (10 * blend, 0));
            cmd.args[crate::picture::field::BLEND] = blend;
            screen.apply(&cmd);
            assert_eq!(screen.get(10 + blend).expect("picture").blend, blend);
        }

        let screen_quads = screen.quads(|_| None);
        assert_eq!(screen_quads.len(), 4);
        for (i, sq) in screen_quads.iter().enumerate() {
            assert_eq!(sq.blend, i as i32);
        }

        let mut atlas = Atlas::with_size(256, 256);
        let mut assets = Assets::new("no-such-root");
        let sprite_quads = atlas.sprites(&screen, &mut assets);
        assert_eq!(sprite_quads.len(), 4);
        for (i, sq) in sprite_quads.iter().enumerate() {
            assert_eq!(sq.number, 10 + i as i32);
            assert_eq!(sq.blend, i as i32);
        }
    }

    #[test]
    fn incremental_content_extent_matches_full_scan_and_resets_on_clear() {
        let mut atlas = Atlas::with_size(64, 64);
        let full_scan = |atlas: &Atlas| -> [u32; 2] {
            let mut max_w = 0u32;
            let mut max_h = 0u32;
            for rect in atlas.entries.values() {
                max_w = max_w.max(rect.x.saturating_add(rect.w));
                max_h = max_h.max(rect.y.saturating_add(rect.h));
            }
            [max_w.min(atlas.width), max_h.min(atlas.height)]
        };

        assert_eq!(atlas.content_size(), [0, 0]);
        assert_eq!(atlas.content_size(), full_scan(&atlas));

        let sheet = ImageData::new(16, 16, (0..16 * 16 * 4).map(|i| (i % 251) as u8).collect())
            .expect("sheet");
        for (name, w, h) in [("a", 12, 8), ("b", 20, 6), ("c", 10, 14), ("d", 30, 6)] {
            atlas.add(name, &image(w, h, 0x22)).expect(name);
            assert_eq!(atlas.content_size(), full_scan(&atlas));
        }
        atlas
            .add_region_if_fits("sheet#4,4,8,10", &sheet, [4, 4, 8, 10])
            .expect("region");
        assert_eq!(atlas.content_size(), full_scan(&atlas));

        atlas.clear_page_reusing_buffer();
        assert_eq!(atlas.content_size(), [0, 0]);
        assert_eq!(atlas.content_size(), full_scan(&atlas));
    }

    #[test]
    fn best_fit_shelf_packing_packs_tighter_than_first_fit() {
        let mut atlas = Atlas::with_size(64, 64);
        // Shelf 0: y=0, h=32, used=32 (32 px wide remaining).
        let a = atlas.add("tall_a", &image(32, 32, 0x11)).expect("tall_a");
        assert_eq!(
            a,
            AtlasRect {
                x: 0,
                y: 0,
                w: 32,
                h: 32
            }
        );
        // Too wide for shelf 0; opens shelf 1: y=32, h=16, used=40 (24 px wide remaining).
        let b = atlas.add("wide_b", &image(40, 16, 0x22)).expect("wide_b");
        assert_eq!(
            b,
            AtlasRect {
                x: 0,
                y: 32,
                w: 40,
                h: 16
            }
        );
        // Fits shelf 0 (slack 16) and shelf 1 (slack 0); Best-Fit selects shelf 1,
        // keeping shelf 0's remaining 32x32 slot intact.
        let c = atlas.add("exact_c", &image(16, 16, 0x33)).expect("exact_c");
        assert_eq!(
            c,
            AtlasRect {
                x: 40,
                y: 32,
                w: 16,
                h: 16
            }
        );
        // Under First-Fit this second 32x32 image would overflow vertically (48 + 32 > 64).
        let d = atlas
            .add("tall_d", &image(32, 32, 0x44))
            .expect("tall_d fits");
        assert_eq!(
            d,
            AtlasRect {
                x: 32,
                y: 0,
                w: 32,
                h: 32
            }
        );
    }

    #[test]
    fn direct_region_blit_matches_crop_and_rejects_out_of_bounds() {
        let mut rgba = Vec::with_capacity(8 * 6 * 4);
        for y in 0..6u8 {
            for x in 0..8u8 {
                rgba.extend_from_slice(&[x * 17, y * 31, x.wrapping_add(y), 255]);
            }
        }
        let sheet = ImageData::new(8, 6, rgba).expect("sheet");
        let src = [3, 2, 4, 3];
        let cropped = sheet.crop(src).expect("crop");

        let mut direct = Atlas::with_size(16, 16);
        let mut via_crop = Atlas::with_size(16, 16);
        let r_direct = direct
            .add_region_if_fits("cell", &sheet, src)
            .expect("direct region");
        let r_crop = via_crop.add("cell", &cropped).expect("cropped add");
        assert_eq!(r_direct, r_crop);
        assert_eq!(direct.pixels(), via_crop.pixels());
        assert_eq!(direct.content_size(), via_crop.content_size());

        assert_eq!(
            direct.try_pack_region("oob_x", &sheet, [6, 0, 3, 2]),
            Err(AtlasMissReason::CropFailed)
        );
        assert_eq!(
            direct.try_pack_region("oob_y", &sheet, [0, 5, 2, 2]),
            Err(AtlasMissReason::CropFailed)
        );
        assert_eq!(
            direct.try_pack_region("zero_w", &sheet, [0, 0, 0, 2]),
            Err(AtlasMissReason::CropFailed)
        );
        assert_eq!(
            direct.try_pack_region("overflow", &sheet, [u32::MAX, 0, 1, 1]),
            Err(AtlasMissReason::CropFailed)
        );
    }

    #[test]
    fn drop_pixels_and_clear_reusing_buffer_behave_safely() {
        let mut atlas = Atlas::with_size(64, 64);
        assert!(atlas.has_pixels());
        assert!(!atlas.is_nearly_full());

        atlas.add("big", &image(64, 56, 0xAB)).expect("big");
        assert!(atlas.is_nearly_full());
        let expected_content = atlas.content_size();
        assert_eq!(expected_content, [64, 56]);

        atlas.drop_pixels();
        assert!(!atlas.has_pixels());
        assert_eq!(atlas.content_size(), expected_content);
        let mut out = vec![0u8; 64 * 56 * 4];
        assert!(!atlas.copy_content_pixels_size([64, 56], &mut out));
        assert!(atlas.content_pixels().is_empty());

        let rev_before = atlas.revision();
        atlas.clear_page_reusing_buffer();
        assert!(atlas.has_pixels());
        assert!(atlas.pixels().is_empty());
        assert_eq!(atlas.allocated_height(), 0);
        assert!(!atlas.is_nearly_full());
        assert_eq!(atlas.content_size(), [0, 0]);
        assert!(atlas.revision() > rev_before);

        atlas.add("next", &image(8, 8, 0xCD)).expect("next");
        assert_eq!(atlas.allocated_height(), 64);
        let ptr_before = atlas.pixels().as_ptr();
        atlas.clear_page_reusing_buffer();
        assert_eq!(atlas.pixels().as_ptr(), ptr_before);
        assert!(atlas.pixels().iter().all(|&b| b == 0));
    }

    #[test]
    fn sprites_with_panel_rect_excluding_paged_into_reuses_output_vec() {
        let mut screen = Screen::new();
        screen.apply(&shape_picture(10, "<SQUARE>", (20, 20), (0, 0)));
        let mut atlas = Atlas::with_size(128, 128);
        let mut assets = Assets::new("no-such-root");
        let mut out = Vec::with_capacity(8);

        sprites_with_panel_rect_excluding_paged_into(
            &mut atlas,
            &screen,
            &mut assets,
            None,
            &[],
            &mut out,
        );
        assert_eq!(out.len(), 1);
        let ptr = out.as_ptr();

        sprites_with_panel_rect_excluding_paged_into(
            &mut atlas,
            &screen,
            &mut assets,
            None,
            &[],
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out.as_ptr(), ptr);
    }

    #[test]
    fn dirty_rows_tracks_union_clears_and_copy_rows_pixels_handles_unallocated_tail() {
        let mut atlas = Atlas::with_size(512, 1024);
        assert_eq!(atlas.dirty_rows(), None);

        // First pack on shelf 0: y=0..20.
        let top = rgba_image(16, 20, &[10, 20, 30, 255].repeat(16 * 20));
        atlas.add("top", &top).expect("top");
        assert_eq!(atlas.dirty_rows(), Some((0, 20)));

        // Second pack on a new shelf: y=20..50 extends the dirty union.
        let mid = rgba_image(24, 30, &[40, 50, 60, 255].repeat(24 * 30));
        atlas.add("mid", &mid).expect("mid");
        assert_eq!(atlas.dirty_rows(), Some((0, 50)));

        // Clearing dirty rows resets to None until the next blit.
        atlas.clear_dirty_rows();
        assert_eq!(atlas.dirty_rows(), None);

        // Direct region blit taller than existing shelves (40 > 30) opens shelf 2 at y=50..90.
        let sheet = rgba_image(16, 44, &[70, 80, 90, 255].repeat(16 * 44));
        atlas
            .add_region_if_fits("sheet#2,2,8,40", &sheet, [2, 2, 8, 40])
            .expect("region");
        assert_eq!(atlas.dirty_rows(), Some((50, 90)));

        // Packing into an earlier shelf (y=0..20) widens the union upward to [0, 90).
        atlas
            .add(
                "backfill",
                &rgba_image(8, 20, &[1, 2, 3, 255].repeat(8 * 20)),
            )
            .expect("backfill");
        assert_eq!(atlas.dirty_rows(), Some((0, 90)));

        // Copy exact band across shelf 1..2 (y=20..90) at cropped width 32.
        let mut band = vec![0xEEu8; 32 * 70 * 4];
        assert!(atlas.copy_rows_pixels(32, 20, 70, &mut band));
        assert_eq!(&band[..4], &[40, 50, 60, 255]);
        let mid_end = (29 * 32 + 23) * 4;
        assert_eq!(&band[mid_end..mid_end + 4], &[40, 50, 60, 255]);
        let region_start = (30 * 32) * 4;
        assert_eq!(&band[region_start..region_start + 4], &[70, 80, 90, 255]);
        let region_end = (69 * 32 + 7) * 4;
        assert_eq!(&band[region_end..region_end + 4], &[70, 80, 90, 255]);
        let region_pad = (30 * 32 + 8) * 4;
        assert_eq!(&band[region_pad..region_pad + 4], &[0, 0, 0, 0]);

        // Copy spanning across `allocated_height()` (256): rows >= 256 zero-fill cleanly.
        assert_eq!(atlas.allocated_height(), ATLAS_HEIGHT_ALIGN);
        let mut span = vec![0xCCu8; 64 * 20 * 4];
        assert!(atlas.copy_rows_pixels(64, ATLAS_HEIGHT_ALIGN - 4, 20, &mut span));
        assert!(span.iter().all(|&b| b == 0));

        // Copy completely beyond `allocated_height()` up to `height` zero-fills without panic.
        let mut tail = vec![0xBBu8; 64 * 16 * 4];
        assert!(atlas.copy_rows_pixels(64, 1024 - 16, 16, &mut tail));
        assert!(tail.iter().all(|&b| b == 0));

        // Reject invalid dimensions, out-of-bounds ranges, wrong buffer lengths, and dropped pages.
        assert!(!atlas.copy_rows_pixels(0, 0, 1, &mut []));
        assert!(!atlas.copy_rows_pixels(1, 0, 0, &mut []));
        assert!(!atlas.copy_rows_pixels(513, 0, 1, &mut vec![0u8; 513 * 4]));
        assert!(!atlas.copy_rows_pixels(8, 1020, 5, &mut [0u8; 8 * 5 * 4]));
        assert!(!atlas.copy_rows_pixels(8, u32::MAX, 1, &mut [0u8; 8 * 4]));
        assert!(!atlas.copy_rows_pixels(8, 0, 2, &mut [0u8; 8 * 2 * 4 - 1]));
        assert!(!atlas.copy_rows_pixels(8, 0, 2, &mut [0u8; 8 * 2 * 4 + 4]));

        // Reset paths clear dirty_rows.
        atlas.drop_pixels();
        assert_eq!(atlas.dirty_rows(), None);
        assert!(!atlas.copy_rows_pixels(8, 0, 1, &mut [0u8; 8 * 4]));

        atlas.clear_page_reusing_buffer();
        assert_eq!(atlas.dirty_rows(), None);
        atlas.add("again", &image(8, 8, 0x55)).expect("again");
        assert_eq!(atlas.dirty_rows(), Some((0, 8)));
        atlas.clear_to_empty();
        assert_eq!(atlas.dirty_rows(), None);

        atlas.clear_page_reusing_buffer();
        atlas.add("again2", &image(8, 8, 0x66)).expect("again2");
        assert_eq!(atlas.dirty_rows(), Some((0, 8)));
        atlas.clear_preserving_revision();
        assert_eq!(atlas.dirty_rows(), None);
    }

    #[test]
    fn missed_and_misses_stay_bounded_beyond_capacity() {
        let mut atlas = Atlas::with_size(8, 8);
        for index in 0..(MAX_MISS_ENTRIES * 2 + 37) {
            atlas.miss(
                &format!("Picture/does_not_exist_{index}.png"),
                [0, 0],
                AtlasMissReason::LoadFailed,
            );
            assert!(atlas.missed.len() <= MAX_MISS_ENTRIES);
            assert!(atlas.misses.len() <= MAX_MISS_ENTRIES);
        }
        assert_eq!(atlas.missed.len(), MAX_MISS_ENTRIES);
        assert_eq!(atlas.misses.len(), MAX_MISS_ENTRIES);
        assert_eq!(atlas.misses().len(), MAX_MISS_ENTRIES);
        for (index, miss) in atlas.misses().iter().enumerate() {
            assert_eq!(miss.key, format!("Picture/does_not_exist_{index}.png"));
            assert_eq!(miss.reason, AtlasMissReason::LoadFailed);
            assert!(atlas.missed.contains(&miss.key));
        }

        let overflow_key = format!("Picture/does_not_exist_{}.png", MAX_MISS_ENTRIES + 500);
        assert!(!atlas.missed.contains(&overflow_key));
        atlas.miss(&overflow_key, [0, 0], AtlasMissReason::LoadFailed);
        assert_eq!(atlas.missed.len(), MAX_MISS_ENTRIES);
        assert_eq!(atlas.misses.len(), MAX_MISS_ENTRIES);

        let retained_key = atlas.misses()[0].key.clone();
        atlas.miss(&retained_key, [0, 0], AtlasMissReason::LoadFailed);
        assert_eq!(atlas.misses.len(), MAX_MISS_ENTRIES);
        assert_eq!(
            atlas
                .misses()
                .iter()
                .filter(|m| m.key == retained_key)
                .count(),
            1
        );

        let drained = atlas.take_misses();
        assert_eq!(drained.len(), MAX_MISS_ENTRIES);
        assert!(atlas.missed.is_empty());
        assert!(atlas.misses().is_empty());

        atlas.miss(&overflow_key, [0, 0], AtlasMissReason::LoadFailed);
        assert_eq!(atlas.missed.len(), 1);
        assert_eq!(atlas.misses().len(), 1);
    }

    #[test]
    fn public_miss_paths_respect_the_same_cap() {
        let mut atlas = Atlas::with_size(8, 8);
        let mut assets = Assets::new("no-such-root");
        for index in 0..(MAX_MISS_ENTRIES + 16) {
            let name = format!("Picture/missing_public_{index}.png");
            assert!(atlas.add_asset(&mut assets, &name).is_none());
        }
        assert_eq!(atlas.missed.len(), MAX_MISS_ENTRIES);
        assert_eq!(atlas.misses().len(), MAX_MISS_ENTRIES);

        let zero = image(0, 0, 0);
        for index in 0..(MAX_MISS_ENTRIES + 16) {
            assert!(atlas.add(&format!("empty_{index}"), &zero).is_none());
        }
        assert_eq!(atlas.missed.len(), MAX_MISS_ENTRIES);
        assert_eq!(atlas.misses().len(), MAX_MISS_ENTRIES);

        let warnings = atlas.take_warnings();
        assert_eq!(warnings.len(), MAX_MISS_ENTRIES);
        assert!(atlas.missed.is_empty());
        assert!(atlas.misses().is_empty());
    }
}
