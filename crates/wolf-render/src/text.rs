//! GPU text pass for the 1024x576 logical framebuffer.
//!
//! WHY glyphon + cosmic-text instead of a hand-rolled bitmap or SDF font path:
//! WOLF text is runtime-shaped, proportional CJK. The retail game ships its own
//! CJK TTF files (07yasashi.ttf, Lolita.ttf, MSGOTHIC.TTF, ...) and the CN patch
//! mixes Japanese and Simplified-Chinese strings inside the same archive, so no
//! glyph atlas can be baked at build time -- glyphs have to be rasterised from
//! the player's own font copy at whatever pixel size a picture asks for.
//! cosmic-text gives UAX#14 line breaking, bidi and swash rasterisation; glyphon
//! gives the instanced-quad atlas path on top of it; and glyphon 0.12.0 depends
//! on wgpu 30.0.0 while this crate is on 30.0.1, so exactly one wgpu is linked
//! (see docs/ARCHITECTURE.md section 3).
//!
//! WHY the font arrives as bytes and never as a path: all game assets, fonts
//! included, are read at runtime from the player's own install
//! (docs/ARCHITECTURE.md section 4). A hard-coded path here would make the
//! renderer depend on one machine's layout, and the font file names differ
//! between the retail JP build and the CN patch.
//!
//! WHAT WOLF actually asks for (measured against CommonEvent 94, the save/load
//! screen): a text picture is a rectangle plus a string, and the string already
//! has every WOLF escape (font, colour, outline, newline) expanded by the data
//! layer, so this module lays out plain text only. Pictures of type 2 routinely
//! carry a 1x1 rectangle because WOLF itself sizes them from the text, which is
//! why `layout_box` derives the width when the rectangle is degenerate.

use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use glyphon::cosmic_text::Align;
use glyphon::{
    fontdb, Attrs, Buffer, Cache, Color, Family, FontSystem, Metrics, Resolution, Shaping,
    SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer as GlyphonTextRenderer, Viewport,
    Weight, Wrap,
};
use wgpu::{Device, MultisampleState, Queue, RenderPass, TextureFormat};

use crate::scaler::{LOGICAL_H, LOGICAL_W};

/// Zero-copy shared font bytes backed by an owned buffer or memory-mapped file.
pub type SharedFontBytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// U+FFFD, substituted for every character the loaded font has no glyph for.
///
/// WHY substitute instead of dropping the character: a dropped CJK glyph turns
/// text into silent nonsense, while a visible replacement character makes a
/// missing-glyph regression obvious in a screenshot diff.
pub const REPLACEMENT_CHAR: char = '\u{FFFD}';

/// Line pitch as a multiple of the font size, matching WOLF's default row
/// height (it draws message text on a fixed pitch, not on the font's own
/// ascender+descender box).
pub const LINE_HEIGHT_FACTOR: f32 = 1.25;

/// Smallest font size the pass will honour (guards `Metrics` against 0).
pub const MIN_SIZE_PX: f32 = 6.0;

/// Largest font size the pass will honour (allows 4K / high-DPR Pass 2.5 glyphs).
pub const MAX_SIZE_PX: f32 = 512.0;

/// A rectangle whose width or height is at most this many logical pixels is
/// treated as "size me from my content".
///
/// WHY: WOLF text pictures are emitted with a 1x1 rectangle (CommonEvent 94,
/// picture 12501 = 1x1 at (715,115) carrying a seven-line notice) because the
/// engine sizes the window from the text; a renderer that trusted the rectangle
/// would clip that picture to a single pixel.
pub const AUTO_BOX_THRESHOLD: f32 = 2.0;

/// Maximum number of distinct glyph hashes tracked to skip no-op periodic atlas trims.
const MAX_TRACKED_GLYPH_HASHES: usize = 16_384;

/// Locale handed to cosmic-text.
///
/// WHY zh-CN: Han unification makes the same code point pick different glyph
/// shapes in Japanese and Simplified-Chinese fonts, and this install is the CN
/// patch on top of the Japanese base game, so the Chinese shapes are the ones
/// the patch author saw.
const LOCALE: &str = "zh-CN";

/// Failure modes of the text pass.
#[derive(Debug)]
pub enum TextError {
    /// `TextRenderer::set_font` was handed an empty byte slice.
    EmptyFont,
    /// The font bytes parsed but the database exposes no face for them.
    FontRejected,
    /// `TextRenderer::prepare` ran before a font was set.
    NoFont,
    /// Glyph layout / atlas upload failed (message is glyphon's own).
    Prepare(String),
    /// Encoding the glyph draw call failed.
    Render(String),
}

impl core::fmt::Display for TextError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::EmptyFont => f.write_str("font bytes are empty"),
            Self::FontRejected => f.write_str("font parsed but exposes no usable face"),
            Self::NoFont => f.write_str("no font has been loaded into the text pass"),
            Self::Prepare(e) => write!(f, "glyph preparation failed: {e}"),
            Self::Render(e) => write!(f, "glyph render failed: {e}"),
        }
    }
}

impl std::error::Error for TextError {}

/// Horizontal alignment of a text picture.
///
/// WOLF pictures are left-aligned by default; the other two exist because menu
/// pictures on the title/save screens are right- or centre-aligned in their box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextAlign {
    /// Flush left (WOLF default).
    #[default]
    Left,
    /// Centred inside the box.
    Center,
    /// Flush right.
    Right,
}

impl TextAlign {
    const fn to_cosmic(self) -> Align {
        match self {
            Self::Left => Align::Left,
            Self::Center => Align::Center,
            Self::Right => Align::Right,
        }
    }
}

/// Outline (WOLF `\E`) parameters for one text picture.
///
/// WOLF draws an outline by stamping the glyphs in a solid colour at a ring of
/// offsets *before* the body. `TextRenderer::prepare` does exactly that: one
/// extra shaped buffer (which shares the glyph-atlas entries with the body, so
/// nothing is rasterised twice) plus eight offset copies (cardinal + diagonal)
/// of the same layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outline {
    /// Ring radius in logical pixels. Zero is normalised to "no outline" by
    /// `TextItem::with_outline`, so an escape width can be passed straight
    /// through.
    pub width_px: u8,
    /// Outline colour, RGB. Opaque by construction -- see `TextItem::colour`.
    pub colour: [u8; 3],
}

/// One text picture to draw this frame.
///
/// This is to text what `crate::SpriteInstance` is to sprites: a flat
/// description that owns no GPU state, so the game layer can build the list from
/// WOLF pictures without knowing that glyphon exists.
#[derive(Clone, Debug, PartialEq)]
pub struct TextItem {
    /// UTF-8 text with WOLF escapes already expanded (newlines are real newlines).
    pub text: String,
    /// Destination rectangle in logical pixels: [x, y, w, h] from the top-left
    /// of the 1024x576 canvas.
    pub rect: [f32; 4],
    /// Opacity multiplier in 0.0..=1.0 (WOLF picture alpha).
    pub alpha: f32,
    /// Font size in logical pixels.
    pub size_px: f32,
    /// Horizontal alignment inside `rect`.
    pub align: TextAlign,
    /// Body colour (WOLF `\c[n]`), RGB. Defaults to opaque white, which is what
    /// every text picture without a colour escape uses.
    ///
    /// WHY RGB and not RGBA: the alpha axis of a glyph is not a property of the
    /// colour, it is the picture's opacity, which lives in `Self::alpha` and is
    /// folded into `Attrs::color` at prepare time. Keeping the two apart is what
    /// lets a caller recolour a picture without accidentally un-fading it.
    ///
    /// WHY the opacity has to ride on `Attrs` at all: glyphon resolves a glyph's
    /// colour as `glyph.color_opt.unwrap_or(area.default_color)`, and
    /// cosmic-text copies `Attrs::color` into every glyph, so a body colour
    /// always wins over the area colour -- alpha channel included. A
    /// `TextArea::default_color` alpha is therefore dead for any item that
    /// carries a body colour, which is every item. See `TextRenderer::prepare`.
    pub colour: [u8; 3],
    /// Optional `\E` outline, drawn behind the body.
    pub outline: Option<Outline>,
    /// Font weight for the retail face. `700` is Microsoft YaHei UI Bold, the only
    /// face `Game.dat` names; `400` is used by regular save-grid labels.
    pub weight: u16,
}

impl TextItem {
    /// A left-aligned, fully opaque item.
    #[must_use]
    pub fn new(text: impl Into<String>, rect: [f32; 4], size_px: f32) -> Self {
        Self {
            text: text.into(),
            rect,
            alpha: 1.0,
            size_px,
            align: TextAlign::Left,
            colour: [255, 255, 255],
            outline: None,
            weight: 700,
        }
    }

    /// Set the face weight (400 regular, 700 bold).
    #[must_use]
    pub fn with_weight(mut self, weight: u16) -> Self {
        self.weight = weight;
        self
    }

    /// Set opacity (clamped to 0.0..=1.0 at prepare time).
    #[must_use]
    pub fn with_alpha(mut self, alpha: f32) -> Self {
        self.alpha = alpha;
        self
    }

    /// Set horizontal alignment.
    #[must_use]
    pub fn with_align(mut self, align: TextAlign) -> Self {
        self.align = align;
        self
    }

    /// Set the body colour (WOLF `\c[n]`).
    #[must_use]
    pub fn with_colour(mut self, colour: [u8; 3]) -> Self {
        self.colour = colour;
        self
    }

    /// Draw an outline behind the body (WOLF `\E`).
    ///
    /// A zero width is normalised to "no outline" rather than drawing four
    /// copies at offset zero, which would merely overdraw the body.
    #[must_use]
    pub fn with_outline(mut self, width_px: u8, colour: [u8; 3]) -> Self {
        self.outline = if width_px == 0 {
            None
        } else {
            Some(Outline { width_px, colour })
        };
        self
    }
}

/// One text picture annotated with its draw-order Z coordinate.
#[derive(Clone, Debug, PartialEq)]
pub struct LayeredText {
    /// Draw-order Z coordinate (ascending; equal Z renders sprites before texts).
    pub z: i32,
    /// Text layout and style payload.
    pub item: TextItem,
}

/// Maps a logical `1024x576` text item into physical swapchain pixels for Pass 2.5.
///
/// Position, size and font pixels scale uniformly; outline width scales with
/// `round().max(1.0)` so stroke stamps stay integer-aligned and evenly thick at
/// high magnification instead of landing on fractional offsets. Degenerate
/// auto-size boxes (`w`/`h <= AUTO_BOX_THRESHOLD`) keep an auto-size sentinel so
/// `layout_box` derives them from the physical screen rather than clipping.
#[must_use]
pub fn map_text_item_to_physical(item: &TextItem, offset: [f32; 2], scale: f32) -> TextItem {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let mut mapped = item.clone();
    let mapped_w = if item.rect[2] <= AUTO_BOX_THRESHOLD {
        AUTO_BOX_THRESHOLD
    } else {
        item.rect[2] * scale
    };
    let mapped_h = if item.rect[3] <= AUTO_BOX_THRESHOLD {
        AUTO_BOX_THRESHOLD
    } else {
        item.rect[3] * scale
    };
    mapped.rect = [
        offset[0] + item.rect[0] * scale,
        offset[1] + item.rect[1] * scale,
        mapped_w,
        mapped_h,
    ];
    if item.size_px.is_finite() {
        mapped.size_px = item.size_px * scale;
    }
    mapped.outline = item.outline.map(|outline| Outline {
        width_px: (f32::from(outline.width_px) * scale)
            .round()
            .max(1.0)
            .min(f32::from(u8::MAX)) as u8,
        colour: outline.colour,
    });
    mapped
}

/// Logical `[x0, y0, x1, y1]` bounds of an item (including outline radius),
/// used for cross-layer occlusion checks before routing to Pass 2.5.
#[must_use]
pub fn logical_item_bounds(item: &TextItem) -> Option<[f32; 4]> {
    let bx = layout_box(item.rect, [LOGICAL_W, LOGICAL_H])?;
    let pad = item.outline.map_or(0.0, |o| f32::from(o.width_px));
    Some([
        bx.left - pad,
        bx.top - pad,
        bx.left + bx.width + pad,
        bx.top + bx.height + pad,
    ])
}

/// Resolved placement of one `TextItem` inside the framebuffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutBox {
    /// Rounded left edge in logical pixels (may be negative: glyphon clips).
    pub left: f32,
    /// Rounded top edge in logical pixels (may be negative).
    pub top: f32,
    /// Width of the layout box in logical pixels, always >= 1.
    pub width: f32,
    /// Height of the layout box in logical pixels, always >= 1.
    pub height: f32,
    /// Integer scissor rectangle [left, top, right, bottom], half-open, already
    /// intersected with the framebuffer.
    pub clip: [i32; 4],
}

/// Resolve a WOLF picture rectangle into a layout box.
///
/// Returns `None` when the item can never be visible (non-finite values,
/// zero-sized canvas, or a rectangle entirely outside the canvas) so the caller
/// can skip it instead of asking the GPU for an empty scissor.
///
/// WHY round the origin: text on a 1024x576 pixel-art canvas that starts on a
/// fractional pixel gets resampled by the integer blit and turns into grey
/// mush; WOLF coordinates are integral anyway.
///
/// WHY clip: glyphon rasterises outside the viewport quite happily, but its
/// scissor is expressed in integer target pixels, and negative bounds make the
/// scissor disagree with the glyph positions it computed, so the box is
/// intersected here instead.
#[must_use]
pub fn layout_box(rect: [f32; 4], screen: [u32; 2]) -> Option<LayoutBox> {
    let [x, y, w, h] = rect;
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return None;
    }
    if screen[0] == 0 || screen[1] == 0 {
        return None;
    }
    let (screen_w, screen_h) = (screen[0] as f32, screen[1] as f32);

    let left = x.round();
    let top = y.round();
    let width = if w <= AUTO_BOX_THRESHOLD {
        (screen_w - left).max(1.0)
    } else {
        w.round().max(1.0)
    };
    let height = if h <= AUTO_BOX_THRESHOLD {
        (screen_h - top).max(1.0)
    } else {
        h.round().max(1.0)
    };

    let clip_left = left.max(0.0);
    let clip_top = top.max(0.0);
    let clip_right = (left + width).min(screen_w);
    let clip_bottom = (top + height).min(screen_h);
    if clip_right <= clip_left || clip_bottom <= clip_top {
        return None;
    }

    Some(LayoutBox {
        left,
        top,
        width,
        height,
        clip: [
            clip_left.floor() as i32,
            clip_top.floor() as i32,
            clip_right.ceil() as i32,
            clip_bottom.ceil() as i32,
        ],
    })
}

/// Grow a scissor rectangle by `pad` pixels, clamped to the canvas.
///
/// WHY grow at all: an outline sits *outside* the body's box by design, so
/// clipping it to the body box would erase exactly the ring it exists to draw.
/// Why clamp afterwards: glyphon clamps `TextArea::bounds` to the viewport
/// anyway, and an out-of-range integer scissor is a validation error rather than
/// a no-op.
fn expand_clip(clip: [i32; 4], pad: i32, screen: [u32; 2]) -> [i32; 4] {
    let pad = pad.max(0);
    let width = i32::try_from(screen[0]).unwrap_or(i32::MAX);
    let height = i32::try_from(screen[1]).unwrap_or(i32::MAX);
    [
        clip[0].saturating_sub(pad).clamp(0, width),
        clip[1].saturating_sub(pad).clamp(0, height),
        clip[2].saturating_add(pad).clamp(0, width),
        clip[3].saturating_add(pad).clamp(0, height),
    ]
}

/// Replace every character listed in `missing` with `REPLACEMENT_CHAR`.
///
/// Returns the rewritten string and how many characters were replaced. Pure, so
/// it can be tested without a GPU or a font.
#[must_use]
pub fn substitute_missing(text: &str, missing: &[char]) -> (String, usize) {
    if missing.is_empty() {
        return (text.to_owned(), 0);
    }
    let mut out = String::with_capacity(text.len());
    let mut replaced = 0_usize;
    for ch in text.chars() {
        if missing.contains(&ch) {
            out.push(REPLACEMENT_CHAR);
            replaced += 1;
        } else {
            out.push(ch);
        }
    }
    (out, replaced)
}

/// What the last `TextRenderer::prepare` did, for logging and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextStats {
    /// Items that survived layout (were on screen).
    pub items: usize,
    /// Glyph quads submitted.
    pub glyphs: usize,
    /// Layout lines produced.
    pub lines: usize,
    /// Distinct characters the font could not cover, in first-seen order.
    pub missing: Vec<char>,
    /// Total characters substituted with U+FFFD.
    pub substituted: usize,
    /// Outline copies submitted this frame (eight per outlined item). The body
    /// counters above stay body-only, so a log line does not change merely
    /// because one picture gained an outline.
    pub outlines: usize,
}

/// Turn a freshly loaded font blob into a `FontSystem` holding only that font.
///
/// WHY a private font database instead of `FontSystem::new()`: the default
/// constructor loads every system font (slow, and noisy), and more importantly it
/// silently borrows a system fallback for characters the game font lacks --
/// which would turn a real coverage bug into a "looks fine on my machine" render.
/// With a single-font database the platform fallback family names never resolve,
/// so `LayoutGlyph::glyph_id == 0` means what it says.
fn build_font_system(
    ttf: &[u8],
) -> Result<(FontSystem, fontdb::ID, String, Vec<fontdb::ID>), TextError> {
    build_font_system_with(ttf, &[])
}

/// Like [`build_font_system`], but adds extra blobs to the same private database.
///
/// The extra faces are deliberately *not* a general system-font fallback: the caller
/// names them, and [`missing_chars`] treats their glyphs as covered rather than as a
/// miss. This is what lets a CN-patch UI font draw Chinese while a symbol font supplies
/// the few geometric shapes (the choice cursor U+25B6 is the real case) the UI face
/// does not contain.
fn build_font_system_with(
    ttf: &[u8],
    fallbacks: &[&[u8]],
) -> Result<(FontSystem, fontdb::ID, String, Vec<fontdb::ID>), TextError> {
    if ttf.is_empty() {
        return Err(TextError::EmptyFont);
    }
    let primary: SharedFontBytes = Arc::new(ttf.to_vec());
    let fallback_sources: Vec<SharedFontBytes> = fallbacks
        .iter()
        .filter(|bytes| !bytes.is_empty())
        .map(|bytes| Arc::new(bytes.to_vec()) as SharedFontBytes)
        .collect();
    let (system, id, family, fallback_ids, _) =
        build_font_system_sources(&primary, &fallback_sources)?;
    Ok((system, id, family, fallback_ids))
}

/// Compute the horizontal double-stamp offset for synthetic bold when the loaded
/// font family has no true bold face (static weight >= 600 or variable `wght` axis).
///
/// Scales proportionally with `size_px` (which already includes HiDPI scale in
/// Pass 2.5) instead of capping at `1.0px`, so high-DPI bold strokes keep their
/// intended relative weight.
#[must_use]
fn synthetic_bold_offset(size_px: f32) -> f32 {
    if !size_px.is_finite() {
        return 0.5;
    }
    (size_px * 0.03).max(0.5)
}

/// Adjust per-stamp opacity for two-pass synthetic bold so overlapping strokes
/// composite to `alpha` (`1 - (1 - a')^2 == a`) instead of over-darkening.
#[must_use]
fn synthetic_bold_stamp_alpha(alpha: u8) -> u8 {
    match alpha {
        0 => 0,
        255 => 255,
        a => {
            let norm = f32::from(a) / 255.0;
            let per_stamp = 1.0 - (1.0 - norm).sqrt();
            (per_stamp * 255.0).round().clamp(1.0, 255.0) as u8
        }
    }
}

/// Inspects a single SFNT table directory at `offset` for an OpenType `fvar`
/// `wght` axis capable of reaching bold (`>= 600.0`).
fn sfnt_has_variable_bold(bytes: &[u8], offset: usize) -> bool {
    let Some(header) = bytes.get(offset..offset.saturating_add(12)) else {
        return false;
    };
    let sfnt_ver = &header[0..4];
    if sfnt_ver != [0, 1, 0, 0] && sfnt_ver != b"OTTO" && sfnt_ver != b"true" && sfnt_ver != b"typ1"
    {
        return false;
    }
    let num_tables = u16::from_be_bytes([header[4], header[5]]) as usize;
    let records_start = offset.saturating_add(12);
    for i in 0..num_tables {
        let rec_off = records_start.saturating_add(i.saturating_mul(16));
        let Some(rec) = bytes.get(rec_off..rec_off.saturating_add(16)) else {
            break;
        };
        if &rec[0..4] != b"fvar" {
            continue;
        }
        let fvar_off = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
        let fvar_len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
        let Some(fvar) = bytes.get(fvar_off..fvar_off.saturating_add(fvar_len)) else {
            return false;
        };
        if fvar.len() < 16 {
            return false;
        }
        let axes_offset = u16::from_be_bytes([fvar[4], fvar[5]]) as usize;
        let axis_count = u16::from_be_bytes([fvar[8], fvar[9]]) as usize;
        let axis_size = u16::from_be_bytes([fvar[10], fvar[11]]) as usize;
        if axis_size < 20 {
            return false;
        }
        for a in 0..axis_count {
            let a_off = axes_offset.saturating_add(a.saturating_mul(axis_size));
            let Some(axis) = fvar.get(a_off..a_off.saturating_add(20)) else {
                break;
            };
            if &axis[0..4] == b"wght" {
                let max_fixed = i32::from_be_bytes([axis[12], axis[13], axis[14], axis[15]]);
                let max_weight = max_fixed as f32 / 65536.0;
                if max_weight >= 600.0 {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns `true` when `bytes` (TTF/OTF or TTC collection) exposes a variable
/// `wght` axis whose maximum weight is at least `600`.
fn font_bytes_has_variable_bold(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    if &bytes[0..4] == b"ttcf" {
        let num_fonts = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        for i in 0..num_fonts.min(128) {
            let off_pos = 12usize.saturating_add(i.saturating_mul(4));
            let Some(off_bytes) = bytes.get(off_pos..off_pos.saturating_add(4)) else {
                break;
            };
            let font_off =
                u32::from_be_bytes([off_bytes[0], off_bytes[1], off_bytes[2], off_bytes[3]])
                    as usize;
            if sfnt_has_variable_bold(bytes, font_off) {
                return true;
            }
        }
        return false;
    }
    sfnt_has_variable_bold(bytes, 0)
}

/// Returns `true` if `face` belongs to `family`.
fn face_matches_family(face: &fontdb::FaceInfo, family: &str) -> bool {
    face.families.iter().any(|(name, _)| name == family)
}

/// Zero-copy counterpart of [`build_font_system_with`] using `fontdb::Source::Binary`.
fn build_font_system_sources(
    primary: &SharedFontBytes,
    fallbacks: &[SharedFontBytes],
) -> Result<(FontSystem, fontdb::ID, String, Vec<fontdb::ID>, bool), TextError> {
    if primary.as_ref().as_ref().is_empty() {
        return Err(TextError::EmptyFont);
    }
    let mut db = fontdb::Database::new();
    let primary_var_bold = font_bytes_has_variable_bold(primary.as_ref().as_ref());
    let primary_ids = db.load_font_source(fontdb::Source::Binary(Arc::clone(primary)));
    let (id, family) = {
        let face = db.faces().next().ok_or(TextError::FontRejected)?;
        let family = face
            .families
            .first()
            .map(|(name, _language)| name.clone())
            .ok_or(TextError::FontRejected)?;
        (face.id, family)
    };
    let mut primary_has_real_bold = primary_var_bold;
    let mut fallback_ids: Vec<fontdb::ID> = Vec::new();
    for fid in primary_ids {
        if let Some(face) = db.face(fid) {
            if face.weight.0 >= 600 && face_matches_family(face, &family) {
                primary_has_real_bold = true;
            }
        }
        if fid != id && !fallback_ids.contains(&fid) {
            fallback_ids.push(fid);
        }
    }
    for source in fallbacks {
        if source.as_ref().as_ref().is_empty() {
            continue;
        }
        let source_var_bold = font_bytes_has_variable_bold(source.as_ref().as_ref());
        let added = db.load_font_source(fontdb::Source::Binary(Arc::clone(source)));
        for fid in added {
            if let Some(face) = db.face(fid) {
                if face_matches_family(face, &family) && (face.weight.0 >= 600 || source_var_bold) {
                    primary_has_real_bold = true;
                }
            }
            if fid != id && !fallback_ids.contains(&fid) {
                fallback_ids.push(fid);
            }
        }
    }
    let system = FontSystem::new_with_locale_and_db(LOCALE.to_string(), db);
    Ok((system, id, family, fallback_ids, primary_has_real_bold))
}

/// Characters in `buffer` that neither the primary face nor a named fallback can draw.
fn missing_chars(buffer: &Buffer, font_id: fontdb::ID, fallback_ids: &[fontdb::ID]) -> Vec<char> {
    let mut out: Vec<char> = Vec::new();
    for run in buffer.layout_runs() {
        for glyph in run.glyphs {
            // glyph_id 0 is .notdef; a face outside the allowed set means cosmic-text
            // silently swapped in a font the caller did not offer, which is a miss.
            if glyph.glyph_id != 0
                && (glyph.font_id == font_id || fallback_ids.contains(&glyph.font_id))
            {
                continue;
            }
            let Some(slice) = run.text.get(glyph.start..glyph.end) else {
                continue;
            };
            let Some(ch) = slice.chars().next() else {
                continue;
            };
            if ch.is_whitespace() || ch.is_control() || ch == REPLACEMENT_CHAR {
                continue;
            }
            if !out.contains(&ch) {
                out.push(ch);
            }
        }
    }
    out
}

/// Checks nominal glyph coverage across the faces accepted by the renderer.
/// The source stays shared, and no host fallback fonts enter the database.
#[must_use]
pub fn font_source_covers(source: &SharedFontBytes, sample: &str) -> bool {
    let Ok((mut system, primary, _, siblings, _)) = build_font_system_sources(source, &[]) else {
        return false;
    };
    sample.chars().all(|ch| {
        std::iter::once(primary)
            .chain(siblings.iter().copied())
            .any(|id| {
                system.get_font(id, Weight(700)).is_some_and(|font| {
                    let glyph = font.as_swash().charmap().map(ch);
                    font.metrics().units_per_em != 0
                        && glyph != 0
                        && glyph < font.metrics().glyph_count
                })
            })
    })
}

/// Report which characters of `text` the given font cannot draw.
///
/// Pure CPU work (no GPU): a caller can use it to pick between the fonts a WOLF
/// install ships before building a renderer at all, which is exactly what
/// `examples/text_blit.rs` does.
#[must_use]
pub fn missing_glyphs(font: &[u8], text: &str, size_px: f32) -> Vec<char> {
    let Ok((mut system, font_id, family, fallback_ids)) = build_font_system(font) else {
        return Vec::new();
    };
    let size = size_px.clamp(MIN_SIZE_PX, MAX_SIZE_PX);
    let mut buffer = Buffer::new(&mut system, Metrics::new(size, size * LINE_HEIGHT_FACTOR));
    let attrs = Attrs::new()
        .family(Family::Name(&family))
        .weight(Weight(700))
        .color(Color::rgb(255, 255, 255));
    buffer.set_text(text, &attrs, Shaping::Advanced, Some(Align::Left));
    buffer.shape_until_scroll(&mut system, false);
    missing_chars(&buffer, font_id, &fallback_ids)
}

/// One shaped buffer placed on the canvas for this frame.
///
/// WHY a struct instead of the previous `(buffer index, layout box, alpha)`
/// tuple: an outlined item contributes nine areas (eight outline copies plus the
/// body) that share one layout box but differ in origin and scissor, so the
/// offset has to travel with the entry.
#[derive(Clone, Copy, Debug)]
struct Placed {
    /// Index into `TextRenderer::buffers`.
    buffer: usize,
    /// Area origin in logical pixels, from the top-left of the 1024x576 canvas.
    left: f32,
    /// Area origin in logical pixels, from the top-left of the 1024x576 canvas.
    top: f32,
    /// Integer scissor `[left, top, right, bottom]`, already intersected with the
    /// canvas.
    clip: [i32; 4],
    /// Opacity byte for `TextArea::default_color`.
    alpha: u8,
}

/// The CPU-side layout of the frame currently being prepared.
///
/// Kept separate from the GPU resources so the "empty list clears the previous
/// frame" contract is testable without a device.
#[derive(Default)]
struct PreparedFrame {
    /// Shaped buffers for the current frame, indexed by `placed`.
    buffers: Vec<Buffer>,
    /// Every area to draw this frame, in the order glyphon must emit it.
    placed: Vec<Placed>,
    /// Statistics from the last successful `prepare`.
    stats: TextStats,
}

impl PreparedFrame {
    /// Drop every shaped buffer, placement and statistic from the previous frame.
    fn clear(&mut self) {
        self.buffers.clear();
        self.placed.clear();
        self.stats = TextStats::default();
    }
}

/// Owns the glyphon atlas + font system and draws `TextItem`s into a render pass.
///
/// One instance per `super::Renderer`. The atlas and the shaped buffers live
/// here so that sprite and text draws can share one render pass, and therefore
/// one load/clear, which is what keeps the 1024x576 canvas compositing right.
pub struct TextRenderer {
    cache: Cache,
    target_format: TextureFormat,
    color_mode: glyphon::ColorMode,
    atlas: TextAtlas,
    /// Set when `set_font_sources` replaces an already-loaded `fontdb::Database`
    /// so the GPU glyph atlas is recreated before the next prepare and cannot
    /// collide with recycled `fontdb::ID` keys.
    atlas_dirty: bool,
    viewport: Viewport,
    glyphs: GlyphonTextRenderer,
    /// Reusable pool of per-layer glyph renderers sharing `self.atlas` for
    /// Z-interleaved text passes (zero extra glyph atlas memory).
    layer_glyphs: Vec<GlyphonTextRenderer>,
    font_system: FontSystem,
    swash: SwashCache,
    /// Face id of the loaded font; `None` until `set_font` / `set_font_source`.
    font_id: Option<fontdb::ID>,
    /// Extra faces explicitly offered for glyphs the primary face lacks.
    fallback_ids: Vec<fontdb::ID>,
    /// Family name to ask cosmic-text for; empty until `set_font` / `set_font_source`.
    font_family: String,
    /// True when the primary family has a native bold face (`weight >= 600` or variable `wght`).
    primary_has_real_bold: bool,
    /// Logical canvas size the pass renders into.
    screen: [u32; 2],
    /// Everything `prepare` produced for the current single-layer frame.
    frame: PreparedFrame,
    /// Per-layer shaped buffers produced by `prepare_layers`.
    layer_frames: Vec<PreparedFrame>,
    /// Number of active layers populated by the most recent `prepare_layers`
    /// (`0` after `clear` or single-layer `prepare`). Used by `trim` to shrink
    /// trailing idle `layer_glyphs` / `layer_frames`.
    active_layers: usize,
    /// Distinct glyph keys uploaded since the last `trim()`; capped at
    /// `MAX_TRACKED_GLYPH_HASHES` so memory stays bounded.
    seen_glyph_hashes: HashSet<u64>,
    /// True when new glyphs were rasterized into `atlas` (or tracking overflowed)
    /// since the last `trim()`.
    atlas_needs_trim: bool,
}

impl TextRenderer {
    /// Create the text pass for a framebuffer of `screen_size` in `target_format`.
    ///
    /// `target_format` must match the texture the render pass targets
    /// (`crate::FRAME_FORMAT` for the game canvas), because glyphon bakes it into
    /// its pipeline. Uses `ColorMode::Accurate` for sRGB targets and `ColorMode::Web`
    /// for UNORM targets so gamma-encoded glyph colours are not darkened twice.
    #[must_use]
    pub fn new(
        device: &Device,
        queue: &Queue,
        target_format: TextureFormat,
        screen_size: [u32; 2],
    ) -> Self {
        let cache = Cache::new(device);
        let color_mode = if target_format.is_srgb() {
            glyphon::ColorMode::Accurate
        } else {
            glyphon::ColorMode::Web
        };
        let mut atlas =
            TextAtlas::with_color_mode(device, queue, &cache, target_format, color_mode);
        let glyphs =
            GlyphonTextRenderer::new(&mut atlas, device, MultisampleState::default(), None);
        let mut viewport = Viewport::new(device, &cache);
        let screen = [screen_size[0].max(1), screen_size[1].max(1)];
        viewport.update(
            queue,
            Resolution {
                width: screen[0],
                height: screen[1],
            },
        );
        // Empty font database: set_font() installs the real one. Starting empty
        // keeps construction cheap (FontSystem::new() parses ~1000 system faces).
        let empty_db = fontdb::Database::new();
        let font_system = FontSystem::new_with_locale_and_db(LOCALE.to_string(), empty_db);
        Self {
            cache,
            target_format,
            color_mode,
            atlas,
            atlas_dirty: false,
            viewport,
            glyphs,
            layer_glyphs: Vec::new(),
            font_system,
            swash: SwashCache::new(),
            font_id: None,
            fallback_ids: Vec::new(),
            font_family: String::new(),
            primary_has_real_bold: false,
            screen,
            frame: PreparedFrame::default(),
            layer_frames: Vec::new(),
            active_layers: 0,
            seen_glyph_hashes: HashSet::new(),
            atlas_needs_trim: false,
        }
    }

    /// Install the TTF/OTF blob the pass will shape text with.
    ///
    /// The bytes come from the player's install (see the module docs); nothing is
    /// cached on disk here. On failure the previously loaded font keeps working.
    pub fn set_font(&mut self, ttf: &[u8]) -> Result<(), TextError> {
        self.set_fonts(&[ttf])
    }

    /// Install one primary font plus optional fallback blobs.
    ///
    /// The first blob is the UI face; later blobs only fill glyphs it lacks. See
    /// [`build_font_system_with`] for why a fallback is not the platform's implicit one.
    pub fn set_fonts(&mut self, fonts: &[&[u8]]) -> Result<(), TextError> {
        let Some(primary) = fonts.first() else {
            return Err(TextError::EmptyFont);
        };
        if primary.is_empty() {
            return Err(TextError::EmptyFont);
        }
        let sources: Vec<SharedFontBytes> = fonts
            .iter()
            .map(|bytes| Arc::new(bytes.to_vec()) as SharedFontBytes)
            .collect();
        self.set_font_sources(&sources)
    }

    /// Add one fallback font blob to an already loaded pass.
    ///
    /// Used by the CLI so it can try several system files without rebuilding the
    /// primary font selection. Invalid or empty bytes are rejected without disturbing
    /// the current font.
    pub fn add_fallback_font(&mut self, ttf: &[u8]) -> Result<(), TextError> {
        if ttf.is_empty() {
            return Err(TextError::EmptyFont);
        }
        let source: SharedFontBytes = Arc::new(ttf.to_vec());
        self.add_fallback_font_source(source)
    }

    /// Install a zero-copy shared font source (e.g. an mmap-backed buffer).
    pub fn set_font_source(&mut self, source: SharedFontBytes) -> Result<(), TextError> {
        self.set_font_sources(&[source])
    }

    /// Install a primary font source plus optional zero-copy fallback sources.
    pub fn set_font_sources(&mut self, sources: &[SharedFontBytes]) -> Result<(), TextError> {
        let Some(primary) = sources.first() else {
            return Err(TextError::EmptyFont);
        };
        let (system, id, family, fallback_ids, primary_has_real_bold) =
            build_font_system_sources(primary, &sources[1..])?;
        let had_font = self.font_id.is_some();
        self.font_system = system;
        self.font_id = Some(id);
        self.fallback_ids = fallback_ids;
        self.font_family = family;
        self.primary_has_real_bold = primary_has_real_bold;
        self.swash = SwashCache::new();
        self.atlas.trim();
        self.seen_glyph_hashes.clear();
        self.atlas_needs_trim = false;
        if had_font {
            self.atlas_dirty = true;
        }
        self.clear();
        Ok(())
    }

    /// Add one zero-copy fallback font source to an already loaded pass.
    pub fn add_fallback_font_source(&mut self, source: SharedFontBytes) -> Result<(), TextError> {
        if source.as_ref().as_ref().is_empty() {
            return Err(TextError::EmptyFont);
        }
        let Some(primary) = self.font_id else {
            return Err(TextError::NoFont);
        };
        let source_var_bold = font_bytes_has_variable_bold(source.as_ref().as_ref());
        let added = self
            .font_system
            .db_mut()
            .load_font_source(fontdb::Source::Binary(source));
        for id in added {
            if let Some(face) = self.font_system.db().face(id) {
                if face_matches_family(face, &self.font_family)
                    && (face.weight.0 >= 600 || source_var_bold)
                {
                    self.primary_has_real_bold = true;
                }
            }
            if id != primary && !self.fallback_ids.contains(&id) {
                self.fallback_ids.push(id);
            }
        }
        self.swash = SwashCache::new();
        self.atlas.trim();
        self.clear();
        Ok(())
    }

    /// Drop the prepared layout for the current frame and reset its statistics.
    ///
    /// After this call [`TextRenderer::render`] is a no-op until the next
    /// [`TextRenderer::prepare`], so a frame with no text pictures cannot leave
    /// the previous frame's glyphs on the canvas.
    pub fn clear(&mut self) {
        self.frame.clear();
        for layer in &mut self.layer_frames {
            layer.clear();
        }
        self.active_layers = 0;
    }

    fn reset_atlas_if_dirty(&mut self, device: &Device, queue: &Queue) {
        if self.atlas_dirty {
            self.atlas = TextAtlas::with_color_mode(
                device,
                queue,
                &self.cache,
                self.target_format,
                self.color_mode,
            );
            self.atlas_dirty = false;
        }
    }

    /// Whether `set_font` has succeeded at least once.
    #[must_use]
    pub const fn has_font(&self) -> bool {
        self.font_id.is_some()
    }

    /// Family name of the loaded font, if any.
    #[must_use]
    pub fn font_family(&self) -> Option<&str> {
        self.font_id.map(|_| self.font_family.as_str())
    }

    /// Whether synthetic bold double-stamping is active for `weight >= 600` items.
    #[must_use]
    pub const fn uses_synthetic_bold(&self) -> bool {
        self.font_id.is_some() && !self.primary_has_real_bold
    }

    /// Change the logical canvas the pass lays text out on.
    ///
    /// WOLF is fixed at 1024x576, so this only matters to tests.
    pub fn set_screen_size(&mut self, queue: &Queue, screen: [u32; 2]) {
        self.screen = [screen[0].max(1), screen[1].max(1)];
        self.viewport.update(
            queue,
            Resolution {
                width: self.screen[0],
                height: self.screen[1],
            },
        );
    }

    /// Shape and upload every item, and remember them for `Self::render`.
    ///
    /// Call before opening the render pass (it only writes to the queue and the
    /// glyph atlas), then `Self::render` inside the pass. Splitting the two is
    /// what lets sprites and text share one pass.
    pub fn prepare(
        &mut self,
        device: &Device,
        queue: &Queue,
        items: &[TextItem],
    ) -> Result<TextStats, TextError> {
        let font_id = self.font_id.ok_or(TextError::NoFont)?;
        self.clear();
        self.reset_atlas_if_dirty(device, queue);

        shape_items_into(
            &mut self.font_system,
            font_id,
            &self.fallback_ids,
            &self.font_family,
            self.primary_has_real_bold,
            self.screen,
            items,
            &mut self.frame,
        );

        if self.frame.placed.is_empty() {
            return Ok(self.frame.stats.clone());
        }

        let areas = build_text_areas(&self.frame);
        if self
            .glyphs
            .prepare(
                device,
                queue,
                &mut self.font_system,
                &mut self.atlas,
                &self.viewport,
                areas,
                &mut self.swash,
            )
            .is_err()
        {
            // AtlasFull or transient cache pressure: evict unused glyphs and retry once.
            self.atlas.trim();
            self.seen_glyph_hashes.clear();
            self.atlas_needs_trim = false;
            let retry_areas = build_text_areas(&self.frame);
            self.glyphs
                .prepare(
                    device,
                    queue,
                    &mut self.font_system,
                    &mut self.atlas,
                    &self.viewport,
                    retry_areas,
                    &mut self.swash,
                )
                .map_err(|err| TextError::Prepare(format!("{err}")))?;
        }
        record_buffers_glyphs(
            &self.frame.buffers,
            &mut self.seen_glyph_hashes,
            &mut self.atlas_needs_trim,
        );

        Ok(self.frame.stats.clone())
    }

    /// Shape and upload multiple Z-ordered text layers sharing the single glyph atlas.
    ///
    /// Each slice in `layers` becomes a distinct draw call encoded via
    /// [`Self::render_layer`] at its corresponding Z position inside the render pass.
    pub fn prepare_layers(
        &mut self,
        device: &Device,
        queue: &Queue,
        layers: &[&[TextItem]],
    ) -> Result<TextStats, TextError> {
        let font_id = self.font_id.ok_or(TextError::NoFont)?;
        self.clear();
        self.reset_atlas_if_dirty(device, queue);

        while self.layer_glyphs.len() < layers.len() {
            self.layer_glyphs.push(GlyphonTextRenderer::new(
                &mut self.atlas,
                device,
                MultisampleState::default(),
                None,
            ));
        }
        if self.layer_frames.len() < layers.len() {
            self.layer_frames
                .resize_with(layers.len(), PreparedFrame::default);
        }
        self.active_layers = layers.len();

        let mut total = TextStats::default();
        for (idx, items) in layers.iter().enumerate() {
            let layer_frame = &mut self.layer_frames[idx];
            shape_items_into(
                &mut self.font_system,
                font_id,
                &self.fallback_ids,
                &self.font_family,
                self.primary_has_real_bold,
                self.screen,
                items,
                layer_frame,
            );

            total.items += layer_frame.stats.items;
            total.glyphs += layer_frame.stats.glyphs;
            total.lines += layer_frame.stats.lines;
            total.substituted += layer_frame.stats.substituted;
            total.outlines += layer_frame.stats.outlines;
            for &ch in &layer_frame.stats.missing {
                if !total.missing.contains(&ch) {
                    total.missing.push(ch);
                }
            }
        }

        let mut trimmed = false;
        let mut idx = 0;
        while idx < layers.len() {
            let layer_frame = &self.layer_frames[idx];
            if !layer_frame.placed.is_empty() {
                let areas = build_text_areas(layer_frame);
                if let Err(err) = self.layer_glyphs[idx].prepare(
                    device,
                    queue,
                    &mut self.font_system,
                    &mut self.atlas,
                    &self.viewport,
                    areas,
                    &mut self.swash,
                ) {
                    if !trimmed {
                        trimmed = true;
                        self.atlas.trim();
                        self.seen_glyph_hashes.clear();
                        self.atlas_needs_trim = false;
                        idx = 0;
                        continue;
                    }
                    return Err(TextError::Prepare(format!("{err}")));
                }
            }
            idx += 1;
        }
        for idx in 0..layers.len() {
            record_buffers_glyphs(
                &self.layer_frames[idx].buffers,
                &mut self.seen_glyph_hashes,
                &mut self.atlas_needs_trim,
            );
        }

        self.frame.stats = total.clone();
        Ok(total)
    }

    /// Encode the prepared glyphs into an already-open render pass.
    ///
    /// Must share the pass with the sprite batch: whichever pass runs first owns
    /// the load/clear, and a second pass would clear the sprites away.
    pub fn render<'pass>(&'pass self, pass: &mut RenderPass<'pass>) -> Result<(), TextError> {
        if self.frame.placed.is_empty() {
            return Ok(());
        }
        self.glyphs
            .render(&self.atlas, &self.viewport, pass)
            .map_err(|err| TextError::Render(format!("{err}")))
    }

    /// Encode one prepared layer from [`Self::prepare_layers`] into `pass`.
    pub fn render_layer<'pass>(
        &'pass self,
        layer_index: usize,
        pass: &mut RenderPass<'pass>,
    ) -> Result<(), TextError> {
        let Some(frame) = self.layer_frames.get(layer_index) else {
            return Ok(());
        };
        if frame.placed.is_empty() {
            return Ok(());
        }
        let Some(glyphs) = self.layer_glyphs.get(layer_index) else {
            return Ok(());
        };
        glyphs
            .render(&self.atlas, &self.viewport, pass)
            .map_err(|err| TextError::Render(format!("{err}")))
    }

    /// Statistics from the last `Self::prepare`.
    #[must_use]
    pub const fn stats(&self) -> &TextStats {
        &self.frame.stats
    }

    fn seed_active_glyph_hashes(&mut self) {
        self.seen_glyph_hashes.clear();
        let mut overflow = false;
        let mut _ignored_dirty = false;
        if self.active_layers > 0 {
            for idx in 0..self.active_layers.min(self.layer_frames.len()) {
                if !record_buffers_glyphs(
                    &self.layer_frames[idx].buffers,
                    &mut self.seen_glyph_hashes,
                    &mut _ignored_dirty,
                ) {
                    overflow = true;
                    break;
                }
            }
        } else if !record_buffers_glyphs(
            &self.frame.buffers,
            &mut self.seen_glyph_hashes,
            &mut _ignored_dirty,
        ) {
            overflow = true;
        }
        self.atlas_needs_trim = overflow;
    }

    /// Release glyphs the atlas no longer needs, reset the CPU swash cache, and
    /// shrink trailing idle per-layer GPU text renderers.
    ///
    /// WHY it is not called per frame: trimming walks every cached glyph, so a
    /// 0.5 s cadence keeps the atlas and layer pool from growing under churn
    /// without paying for it on every frame.
    pub fn trim(&mut self) {
        let _ = &self.cache;
        self.swash = SwashCache::new();
        self.atlas.trim();
        let keep = self.active_layers;
        if self.layer_glyphs.len() > keep {
            self.layer_glyphs.truncate(keep);
        }
        if self.layer_frames.len() > keep {
            self.layer_frames.truncate(keep);
        }
        // Keep the glyphs retained by `atlas.trim()` seeded so steady-state
        // frames showing identical text skip subsequent periodic trims.
        self.seed_active_glyph_hashes();
    }

    /// Runs [`Self::trim`] only when new glyphs were written since the previous
    /// trim or trailing idle layer renderers can be reclaimed.
    ///
    /// Returns `true` if a trim actually executed, or `false` when skipped.
    pub fn trim_if_dirty(&mut self) -> bool {
        let layers_can_shrink = self.layer_glyphs.len() > self.active_layers
            || self.layer_frames.len() > self.active_layers;
        if !self.atlas_needs_trim && !layers_can_shrink {
            return false;
        }
        self.trim();
        true
    }
}

/// Tracks distinct glyph keys from `buffers` in `seen` up to `MAX_TRACKED_GLYPH_HASHES`.
/// Sets `*dirty = true` whenever a new glyph is observed or tracking capacity overflows.
/// Returns `true` when all glyphs fit inside `MAX_TRACKED_GLYPH_HASHES`, or `false` on overflow.
fn record_buffers_glyphs(buffers: &[Buffer], seen: &mut HashSet<u64>, dirty: &mut bool) -> bool {
    for buffer in buffers {
        for run in buffer.layout_runs() {
            for glyph in run.glyphs {
                let key = glyph.physical((0.0, 0.0), 1.0).cache_key;
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                key.hash(&mut hasher);
                let h = hasher.finish();
                if seen.len() >= MAX_TRACKED_GLYPH_HASHES && !seen.contains(&h) {
                    seen.clear();
                    *dirty = true;
                    return false;
                }
                if seen.insert(h) {
                    *dirty = true;
                }
            }
        }
    }
    true
}

/// Shape `text` into a fresh buffer appended to `frame.buffers`.
#[allow(clippy::too_many_arguments)]
fn shape_buffer_into(
    font_system: &mut FontSystem,
    family: &str,
    frame: &mut PreparedFrame,
    text: &str,
    size: f32,
    bx: &LayoutBox,
    align: TextAlign,
    colour: [u8; 3],
    alpha: u8,
    weight: u16,
) -> usize {
    let mut buffer = Buffer::new(font_system, Metrics::new(size, size * LINE_HEIGHT_FACTOR));
    buffer.set_size(Some(bx.width), Some(bx.height));
    buffer.set_wrap(Wrap::WordOrGlyph);
    let attrs = Attrs::new()
        .family(Family::Name(family))
        .weight(Weight(weight))
        .color(Color::rgba(colour[0], colour[1], colour[2], alpha));
    buffer.set_text(text, &attrs, Shaping::Advanced, Some(align.to_cosmic()));
    buffer.shape_until_scroll(font_system, false);
    frame.buffers.push(buffer);
    frame.buffers.len() - 1
}

/// Shape every item into `frame` (buffers, placements and statistics).
#[allow(clippy::too_many_arguments)]
fn shape_items_into(
    font_system: &mut FontSystem,
    font_id: fontdb::ID,
    fallback_ids: &[fontdb::ID],
    family: &str,
    primary_has_real_bold: bool,
    screen: [u32; 2],
    items: &[TextItem],
    frame: &mut PreparedFrame,
) {
    frame.clear();
    for item in items {
        let Some(bx) = layout_box(item.rect, screen) else {
            continue;
        };
        let size = if item.size_px.is_finite() {
            item.size_px.clamp(MIN_SIZE_PX, MAX_SIZE_PX)
        } else {
            MIN_SIZE_PX
        };
        let alpha = if item.alpha.is_finite() {
            (item.alpha.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            255
        };
        if alpha == 0 || item.text.is_empty() {
            continue;
        }

        let use_synthetic_bold = !primary_has_real_bold && item.weight >= 600;
        let body_alpha = if use_synthetic_bold {
            synthetic_bold_stamp_alpha(alpha)
        } else {
            alpha
        };

        let mut buffer = Buffer::new(font_system, Metrics::new(size, size * LINE_HEIGHT_FACTOR));
        buffer.set_size(Some(bx.width), Some(bx.height));
        // CJK has no spaces, so WordOrGlyph breaks inside a word when needed.
        buffer.set_wrap(Wrap::WordOrGlyph);
        // Colour and opacity both ride on `Attrs`: glyphon resolves a glyph's
        // colour as `glyph.color_opt.unwrap_or(area.default_color)` and
        // cosmic-text copies `Attrs::color` into every `LayoutGlyph`.
        let attrs = Attrs::new()
            .family(Family::Name(family))
            .weight(Weight(item.weight))
            .color(Color::rgba(
                item.colour[0],
                item.colour[1],
                item.colour[2],
                body_alpha,
            ));
        buffer.set_text(
            &item.text,
            &attrs,
            Shaping::Advanced,
            Some(item.align.to_cosmic()),
        );
        buffer.shape_until_scroll(font_system, false);

        let mut shaped: Cow<'_, str> = Cow::Borrowed(item.text.as_str());
        let mut missing = missing_chars(&buffer, font_id, fallback_ids);
        if !missing.is_empty() {
            let (rewritten, replaced) = substitute_missing(&item.text, &missing);
            buffer.set_text(
                &rewritten,
                &attrs,
                Shaping::Advanced,
                Some(item.align.to_cosmic()),
            );
            buffer.shape_until_scroll(font_system, false);
            missing.retain(|ch| !frame.stats.missing.contains(ch));
            frame.stats.missing.append(&mut missing);
            frame.stats.substituted += replaced;
            shaped = Cow::Owned(rewritten);
        }

        for run in buffer.layout_runs() {
            frame.stats.lines += 1;
            frame.stats.glyphs += run.glyphs.len();
        }
        frame.stats.items += 1;
        frame.buffers.push(buffer);
        let body = frame.buffers.len() - 1;

        if let Some(outline) = item.outline {
            let index = shape_buffer_into(
                font_system,
                family,
                frame,
                &shaped,
                size,
                &bx,
                item.align,
                outline.colour,
                alpha,
                item.weight,
            );
            let pad = i32::from(outline.width_px);
            let clip = expand_clip(bx.clip, pad, screen);
            let w = f32::from(outline.width_px);
            let d = w * std::f32::consts::FRAC_1_SQRT_2;
            for (dx, dy) in [
                (w, 0.0),
                (-w, 0.0),
                (0.0, w),
                (0.0, -w),
                (d, d),
                (d, -d),
                (-d, d),
                (-d, -d),
            ] {
                frame.placed.push(Placed {
                    buffer: index,
                    left: bx.left + dx,
                    top: bx.top + dy,
                    clip,
                    alpha,
                });
            }
            frame.stats.outlines += 8;
        }
        frame.placed.push(Placed {
            buffer: body,
            left: bx.left,
            top: bx.top,
            clip: bx.clip,
            alpha: body_alpha,
        });
        if use_synthetic_bold {
            let dx = synthetic_bold_offset(size);
            let max_right = i32::try_from(screen[0]).unwrap_or(i32::MAX);
            let shifted_clip = [
                bx.clip[0],
                bx.clip[1],
                bx.clip[2].saturating_add(dx.ceil() as i32).min(max_right),
                bx.clip[3],
            ];
            frame.placed.push(Placed {
                buffer: body,
                left: bx.left + dx,
                top: bx.top,
                clip: shifted_clip,
                alpha: body_alpha,
            });
        }
    }
}

/// Build glyphon `TextArea` descriptors in push order (outlines before body).
fn build_text_areas(frame: &PreparedFrame) -> Vec<TextArea<'_>> {
    frame
        .placed
        .iter()
        .map(|placed| TextArea {
            buffer: &frame.buffers[placed.buffer],
            left: placed.left,
            top: placed.top,
            scale: 1.0,
            bounds: TextBounds {
                left: placed.clip[0],
                top: placed.clip[1],
                right: placed.clip[2],
                bottom: placed.clip[3],
            },
            default_color: Color::rgba(255, 255, 255, placed.alpha),
            custom_glyphs: &[],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `clear` must drop every shaped buffer, placement and statistic so `render`
    /// has nothing left to replay.
    #[test]
    fn clearing_a_prepared_frame_drops_buffers_placements_and_stats() {
        let mut frame = PreparedFrame::default();
        frame.placed.push(Placed {
            buffer: 0,
            left: 1.0,
            top: 2.0,
            clip: [0, 0, 10, 10],
            alpha: 255,
        });
        frame.stats.items = 1;
        frame.stats.glyphs = 7;

        frame.clear();

        // `buffers` cannot be populated without a real font (cosmic-text's
        // `Buffer::new` needs one), but the same `clear` empties it alongside the
        // placements and stats.
        assert!(frame.buffers.is_empty());
        assert!(frame.placed.is_empty());
        assert_eq!(frame.stats, TextStats::default());
    }

    /// WOLF ships text pictures with a 1x1 rect (it computes its own box from the
    /// strings), so the only layout decision the renderer gets to make is "grow to
    /// the canvas edge". Picture 12501 of CommonEvent 94 is the real case:
    /// (715,115) 1x1 on 1024x576 must become a 309x461 box.
    #[test]
    fn a_unit_rect_grows_to_the_canvas_edge() {
        let bx = layout_box([715.0, 115.0, 1.0, 1.0], [1024, 576]).expect("on screen");
        assert_eq!(bx.left, 715.0);
        assert_eq!(bx.top, 115.0);
        assert_eq!(bx.width, 309.0);
        assert_eq!(bx.height, 461.0);
        assert_eq!(bx.clip, [715, 115, 1024, 576]);
    }

    #[test]
    fn an_explicit_rect_is_used_verbatim_and_rounded() {
        let bx = layout_box([44.4, 90.6, 512.0, 400.0], [1024, 576]).expect("on screen");
        assert_eq!((bx.left, bx.top), (44.0, 91.0));
        assert_eq!((bx.width, bx.height), (512.0, 400.0));
        assert_eq!(bx.clip, [44, 91, 556, 491]);
    }

    /// Negative WOLF coordinates happen (pictures slide in from off-screen). The
    /// clip is what keeps glyphon's integer scissor in agreement with the layout.
    #[test]
    fn a_partly_offscreen_box_is_clipped_not_moved() {
        let bx = layout_box([-20.0, -10.0, 100.0, 100.0], [1024, 576]).expect("partly visible");
        assert_eq!((bx.left, bx.top), (-20.0, -10.0));
        assert_eq!(bx.clip, [0, 0, 80, 90]);
    }

    #[test]
    fn entirely_offscreen_or_degenerate_boxes_are_dropped() {
        assert!(layout_box([2000.0, 10.0, 100.0, 100.0], [1024, 576]).is_none());
        assert!(layout_box([10.0, 700.0, 100.0, 100.0], [1024, 576]).is_none());
        assert!(layout_box([f32::NAN, 10.0, 100.0, 100.0], [1024, 576]).is_none());
        assert!(layout_box([10.0, 10.0, f32::INFINITY, 100.0], [1024, 576]).is_none());
        assert!(layout_box([10.0, 10.0, 100.0, 100.0], [0, 576]).is_none());
    }

    /// A zero rect is a *request* for the canvas edge, not an empty box, so it must
    /// never collapse to nothing -- otherwise pictures would silently vanish.
    #[test]
    fn a_zero_size_rect_still_yields_at_least_one_pixel() {
        let bx = layout_box([1000.0, 500.0, 0.0, 0.0], [1024, 576]).expect("on screen");
        assert_eq!((bx.width, bx.height), (24.0, 76.0));
        assert!(layout_box([1.0e6, 1.0e6, 0.0, 0.0], [1024, 576]).is_none());
    }

    #[test]
    fn substitution_replaces_every_occurrence_and_counts_it() {
        // The CN DLC notice really does repeat a missing character: 栏 appears in
        // "存档的第一栏" and again in "第一栏已有存档数据时".
        let text = "第一栏已有存档数据时，请先读取该存档。";
        let (out, replaced) = substitute_missing(text, &['栏', '读']);
        assert_eq!(replaced, 2);
        assert_eq!(out, "第一�已有存档数据时，请先�取该存档。");
        assert!(!out.contains('栏') && !out.contains('读'));
    }

    #[test]
    fn substitution_is_the_identity_when_nothing_is_missing() {
        let (out, replaced) = substitute_missing("はじめから", &[]);
        assert_eq!(replaced, 0);
        assert_eq!(out, "はじめから");
    }

    /// Read a Windows system font by file name, or `None` on a machine without it.
    fn windows_font(name: &str) -> Option<Vec<u8>> {
        let dir = std::env::var_os("WINDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("C:/Windows"))
            .join("Fonts");
        std::fs::read(dir.join(name)).ok().filter(|b| !b.is_empty())
    }

    /// The CN UI face has no U+25B6 (the night-menu cursor). A named symbol fallback
    /// must make it drawable, and the missing-glyph accounting must treat that face
    /// as covered rather than substituting a replacement character.
    #[test]
    fn a_named_fallback_covers_a_glyph_the_primary_lacks() {
        let (Some(primary), Some(fallback)) =
            (windows_font("msyhbd.ttc"), windows_font("seguisym.ttf"))
        else {
            eprintln!("skipping fallback test: Microsoft YaHei / Segoe UI Symbol missing");
            return;
        };
        assert_eq!(
            missing_glyphs(&primary, "▶", 20.0),
            vec!['▶'],
            "the primary face unexpectedly covers the choice cursor"
        );
        let Ok((mut system, font_id, family, fallback_ids)) =
            build_font_system_with(&primary, &[&fallback])
        else {
            panic!("both system fonts parsed for missing_glyphs but not for the fallback builder");
        };
        assert!(
            !fallback_ids.is_empty(),
            "the fallback face was not registered"
        );
        let size = 20.0_f32;
        let mut buffer = Buffer::new(&mut system, Metrics::new(size, size * LINE_HEIGHT_FACTOR));
        let attrs = Attrs::new()
            .family(Family::Name(&family))
            .weight(Weight(700))
            .color(Color::rgb(255, 255, 255));
        buffer.set_text("▶", &attrs, Shaping::Advanced, Some(Align::Left));
        buffer.shape_until_scroll(&mut system, false);
        assert!(
            missing_chars(&buffer, font_id, &fallback_ids).is_empty(),
            "cosmic-text did not borrow the named fallback for U+25B6"
        );
    }

    /// Multi-face `.ttc` collections (such as `msyhbd.ttc`, `msgothic.ttc`, or
    /// `NotoSansCJK-Regular.ttc`) register multiple `fontdb::ID`s from the primary
    /// blob. Every sister face must be included in `fallback_ids` so `missing_chars`
    /// treats glyphs drawn by sibling faces in the same `.ttc` as covered.
    #[test]
    fn multi_face_ttc_primary_registers_sister_faces_as_covered() {
        let ttc = windows_font("msgothic.ttc")
            .or_else(|| windows_font("msyhbd.ttc"))
            .or_else(|| windows_font("msyh.ttc"))
            .or_else(|| std::fs::read("/System/Library/Fonts/PingFang.ttc").ok())
            .or_else(|| {
                std::fs::read("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc").ok()
            })
            .or_else(|| std::fs::read("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc").ok());
        let Some(ttc_bytes) = ttc.filter(|b| !b.is_empty()) else {
            eprintln!("skipping multi-face .ttc test: no multi-face system .ttc found");
            return;
        };

        let primary: SharedFontBytes = Arc::new(ttc_bytes);
        let (mut system, primary_id, _family, fallback_ids, _) =
            build_font_system_sources(&primary, &[]).expect("parse multi-face .ttc");

        let all_faces: Vec<(fontdb::ID, String, u16)> = system
            .db()
            .faces()
            .map(|face| {
                let name = face
                    .families
                    .first()
                    .map(|(n, _)| n.clone())
                    .unwrap_or_default();
                (face.id, name, face.weight.0)
            })
            .collect();
        assert!(
            all_faces.len() > 1,
            "expected a multi-face .ttc collection, got {} face(s)",
            all_faces.len()
        );
        assert_eq!(fallback_ids.len(), all_faces.len() - 1);
        assert!(!fallback_ids.contains(&primary_id));
        for &(fid, _, _) in &all_faces {
            assert!(
                fid == primary_id || fallback_ids.contains(&fid),
                "sister face {fid:?} from primary .ttc was missing from fallback_ids"
            );
        }

        // Shape using a sister face from the same `.ttc` and verify `missing_chars`
        // treats it as covered with `fallback_ids` (whereas an empty fallback list
        // would falsely flag it as missing).
        let (sister_id, sister_family, sister_weight) = all_faces
            .iter()
            .find(|(fid, name, _)| *fid != primary_id && !name.is_empty())
            .cloned()
            .expect("at least one named sister face in .ttc");
        let size = 20.0_f32;
        let mut buffer = Buffer::new(&mut system, Metrics::new(size, size * LINE_HEIGHT_FACTOR));
        let attrs = Attrs::new()
            .family(Family::Name(&sister_family))
            .weight(Weight(sister_weight))
            .color(Color::rgb(255, 255, 255));
        buffer.set_text("A", &attrs, Shaping::Advanced, Some(Align::Left));
        buffer.shape_until_scroll(&mut system, false);

        let used_sister = buffer
            .layout_runs()
            .flat_map(|run| run.glyphs.iter())
            .any(|g| g.glyph_id != 0 && g.font_id == sister_id);
        assert!(
            used_sister,
            "expected shaping with {sister_family:?} to select sister face {sister_id:?}"
        );
        assert_eq!(
            missing_chars(&buffer, primary_id, &[]),
            vec!['A'],
            "without sister faces in fallback_ids, sister glyphs would be flagged missing"
        );
        assert!(
            missing_chars(&buffer, primary_id, &fallback_ids).is_empty(),
            "sister face from primary .ttc must be treated as covered"
        );
    }

    /// Garbage font bytes must be an error, never a panic: the game has to keep
    /// running (with blank pictures) if the player's Data/ is damaged.
    #[test]
    fn empty_font_bytes_are_rejected() {
        assert!(matches!(missing_glyphs(&[], "a", 12.0), v if v.is_empty()));
        let system = build_font_system(&[]);
        assert!(matches!(system, Err(TextError::EmptyFont)));
        let system = build_font_system(&[0_u8; 64]);
        assert!(matches!(system, Err(TextError::FontRejected)));
    }

    /// Size is clamped so a broken picture record cannot ask the shaper for a
    /// 0-pixel or 100k-pixel font (cosmic-text asserts on the former).
    #[test]
    fn font_sizes_are_clamped_into_the_supported_window() {
        assert_eq!(MIN_SIZE_PX.clamp(MIN_SIZE_PX, MAX_SIZE_PX), MIN_SIZE_PX);
        assert_eq!(0.0_f32.clamp(MIN_SIZE_PX, MAX_SIZE_PX), MIN_SIZE_PX);
        assert_eq!(1.0e9_f32.clamp(MIN_SIZE_PX, MAX_SIZE_PX), MAX_SIZE_PX);
    }

    // -- colour (`\c[n]`) and outline (`\E`) -------------------------------

    /// Every existing call site builds items through `new`, so the defaults are
    /// what keep the pre-colour captures bit-identical: white body, no ring.
    #[test]
    fn an_unstyled_item_is_white_without_an_outline() {
        let item = TextItem::new("めにゅー", [0.0, 0.0, 100.0, 20.0], 16.0);
        assert_eq!(item.colour, [255, 255, 255]);
        assert_eq!(item.outline, None);
    }

    /// WOLF's `\E` width is a plain number that can legitimately be 0, so the
    /// builder normalises it instead of every call site branching.
    #[test]
    fn a_zero_width_outline_means_no_outline() {
        let plain = TextItem::new("x", [0.0, 0.0, 100.0, 20.0], 16.0).with_outline(0, [1, 2, 3]);
        assert_eq!(plain.outline, None);
        let ringed = TextItem::new("x", [0.0, 0.0, 100.0, 20.0], 16.0).with_outline(2, [1, 2, 3]);
        assert_eq!(
            ringed.outline,
            Some(Outline {
                width_px: 2,
                colour: [1, 2, 3]
            })
        );
    }

    /// The ring has to be allowed to spill outside the body's box, but glyphon
    /// validates the integer scissor against the viewport, so an unclamped grow
    /// would abort the frame instead of merely being clipped.
    #[test]
    fn outline_clip_grows_but_stays_inside_the_canvas() {
        assert_eq!(
            expand_clip([10, 10, 20, 20], 3, [1024, 576]),
            [7, 7, 23, 23]
        );
        assert_eq!(expand_clip([0, 0, 5, 5], 3, [1024, 576]), [0, 0, 8, 8]);
        assert_eq!(
            expand_clip([1020, 570, 1024, 576], 3, [1024, 576]),
            [1017, 567, 1024, 576]
        );
        assert_eq!(
            expand_clip([10, 10, 20, 20], 0, [1024, 576]),
            [10, 10, 20, 20]
        );
    }

    #[test]
    fn expand_clip_saturates_extreme_bounds_without_wrap_or_panic() {
        assert_eq!(
            expand_clip([10, 20, 30, 40], 5, [u32::MAX, u32::MAX]),
            [5, 15, 35, 45]
        );
        assert_eq!(
            expand_clip([0, 0, i32::MAX - 1, i32::MAX], 16, [u32::MAX, u32::MAX]),
            [0, 0, i32::MAX, i32::MAX]
        );
        assert_eq!(
            expand_clip(
                [i32::MIN, i32::MIN + 5, i32::MAX, i32::MAX],
                i32::MAX,
                [u32::MAX, u32::MAX]
            ),
            [0, 0, i32::MAX, i32::MAX]
        );
        assert_eq!(
            expand_clip([10, 10, 20, 20], i32::MIN, [1024, 576]),
            [10, 10, 20, 20]
        );
        assert_eq!(expand_clip([10, 10, 20, 20], 4, [0, 0]), [0, 0, 0, 0]);
    }

    /// The game's own font, if this checkout sits next to the data root.
    fn test_font() -> Option<Vec<u8>> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let mut candidates: Vec<std::path::PathBuf> = Vec::new();
        if let Some(dir) = std::env::var_os("WOLF_GAME_DIR") {
            candidates.push(std::path::PathBuf::from(dir).join("Lolita.ttf"));
        }
        for base in ["work/full", "work/alldata", "work/full/Data"] {
            candidates.push(root.join(base).join("Fonts").join("Lolita.ttf"));
        }
        candidates.push(std::path::PathBuf::from(
            "E:/SteamLibrary/steamapps/common/Living With SIster Monochrome Fantasy/Lolita.ttf",
        ));
        for path in candidates {
            match std::fs::read(&path) {
                Ok(bytes) if !bytes.is_empty() => return Some(bytes),
                _ => {}
            }
        }
        eprintln!("skipping GPU text test: no Lolita.ttf found");
        None
    }

    /// Offscreen renderer with the game font, or `None` when the machine has
    /// neither a GPU adapter nor the font -- a missing GPU must not fail the
    /// suite (same posture as `crates/wolf-render/tests/offscreen.rs`).
    fn offscreen() -> Option<crate::Renderer> {
        let font = test_font()?;
        let mut renderer = match crate::Renderer::new_offscreen() {
            Ok(renderer) => renderer,
            Err(err) => {
                eprintln!("skipping GPU text test: {err}");
                return None;
            }
        };
        if let Err(err) = renderer.set_font(&font) {
            eprintln!("skipping GPU text test: font rejected: {err}");
            return None;
        }
        Some(renderer)
    }

    fn count_pixels(pixels: &[u8], want: impl Fn([u8; 4]) -> bool) -> usize {
        pixels
            .chunks_exact(4)
            .filter(|c| want([c[0], c[1], c[2], c[3]]))
            .count()
    }

    /// Lit = anything the frame did not leave black, which is the clear colour.
    fn lit(pixels: &[u8]) -> usize {
        count_pixels(pixels, |p| p[0] | p[1] | p[2] != 0)
    }

    const BODY_RECT: [f32; 4] = [40.0, 40.0, 400.0, 200.0];

    /// An empty text list must not replay the previous frame's placements: `present`
    /// clears the text pass instead of calling `prepare` with an empty list.
    #[test]
    fn an_empty_text_list_clears_the_previous_frames_glyphs() {
        let Some(mut renderer) = offscreen() else {
            return;
        };
        renderer.draw_text(&[TextItem::new("M", BODY_RECT, 96.0)]);
        renderer.present();
        let with_text = renderer.capture_rgba().expect("offscreen capture");
        assert!(lit(&with_text) > 100, "the text never drew");
        assert_eq!(renderer.text_stats().items, 1);

        renderer.draw_text(&[]);
        assert!(renderer.text_items().is_empty());
        assert_eq!(renderer.text_stats().items, 0);
        renderer.present();
        let cleared = renderer.capture_rgba().expect("offscreen capture");
        assert_eq!(lit(&cleared), 0, "stale glyphs survived an empty text list");
        assert_eq!(renderer.text_stats().items, 0);
    }

    /// The whole point of the field: two items that differ only in `colour` must
    /// land on different pixels, and the coloured one must actually be red where
    /// the white one is white. ("M" has vertical stems, so it has glyph pixels at
    /// full coverage no matter how the hinting rounds.)
    #[test]
    fn body_colour_reaches_the_framebuffer() {
        let Some(mut renderer) = offscreen() else {
            return;
        };
        renderer.draw_text(&[TextItem::new("M", BODY_RECT, 96.0)]);
        renderer.present();
        let white = renderer.capture_rgba().expect("offscreen capture");
        renderer.draw_text(&[TextItem::new("M", BODY_RECT, 96.0).with_colour([255, 0, 0])]);
        renderer.present();
        let red = renderer.capture_rgba().expect("offscreen capture");

        let differing = white
            .chunks_exact(4)
            .zip(red.chunks_exact(4))
            .filter(|(a, b)| a != b)
            .count();
        let solid_red = count_pixels(&red, |p| p == [255, 0, 0, 255]);
        let solid_white = count_pixels(&white, |p| p == [255, 255, 255, 255]);
        assert!(
            differing > 100,
            "colour never reached the framebuffer: {differing} pixels differ"
        );
        assert_eq!(
            solid_red, solid_white,
            "red body should cover the same area"
        );
        assert!(solid_red > 10, "no fully covered glyph pixels: {solid_red}");
    }

    /// `\E` must add coverage outside the glyphs and must not disturb the body
    /// counters. Four offsets, one extra shaped buffer, same atlas entries.
    #[test]
    fn an_outline_adds_a_ring_the_body_does_not_cover() {
        let Some(mut renderer) = offscreen() else {
            return;
        };
        let plain = TextItem::new("M", BODY_RECT, 96.0);
        renderer.draw_text(std::slice::from_ref(&plain));
        renderer.present();
        let bare = renderer.capture_rgba().expect("offscreen capture");
        let bare_stats = renderer.text_stats().clone();

        renderer.draw_text(&[plain.with_outline(3, [0, 255, 0])]);
        renderer.present();
        let ringed = renderer.capture_rgba().expect("offscreen capture");
        let ringed_stats = renderer.text_stats().clone();

        let (bare_lit, ringed_lit) = (lit(&bare), lit(&ringed));
        // Pure green can only come from the outline: the body is white, so every
        // pixel the two share is mixed, and every outline-only pixel is (0, g, 0).
        let ring_only = count_pixels(&ringed, |p| p[0] == 0 && p[2] == 0 && p[1] > 0);
        let bare_green = count_pixels(&bare, |p| p[0] == 0 && p[2] == 0 && p[1] > 0);

        assert_eq!(bare_stats.outlines, 0);
        assert_eq!(
            ringed_stats.outlines, 8,
            "eight ring offsets (cardinal + diagonal) per item"
        );
        assert_eq!(ringed_stats.items, bare_stats.items);
        assert_eq!(
            ringed_stats.glyphs, bare_stats.glyphs,
            "outline quads are shaped separately and must not inflate body counts"
        );
        assert_eq!(bare_green, 0);
        assert!(
            ring_only > 100,
            "the ring never reached the frame: {ring_only}"
        );
        assert!(
            ringed_lit > bare_lit,
            "outline must add coverage: {ringed_lit} vs {bare_lit}"
        );
    }

    /// Peak of one channel over the whole frame, on a black clear.
    fn peak_channel(pixels: &[u8]) -> u8 {
        pixels
            .chunks_exact(4)
            .flat_map(|c| [c[0], c[1], c[2]])
            .max()
            .unwrap_or(0)
    }

    /// Draw `item` alone over the black clear and return (frame, peak channel).
    fn render_and_peak(renderer: &mut crate::Renderer, item: TextItem) -> (Vec<u8>, u8) {
        renderer.draw_text(std::slice::from_ref(&item));
        renderer.present();
        let frame = renderer.capture_rgba().expect("offscreen capture");
        let peak = peak_channel(&frame);
        (frame, peak)
    }

    /// The bug this task exists for: `with_alpha` used to be a no-op because the
    /// glyph colour was pinned at `Color::rgb` (alpha 255) on `Attrs`, and
    /// glyphon's per-glyph colour always wins over `TextArea::default_color`.
    /// A half-opacity white glyph over a black clear must therefore peak near
    /// 128, not 255.
    #[test]
    fn alpha_fades_the_glyphs() {
        let Some(mut renderer) = offscreen() else {
            return;
        };
        let (opaque, peak_opaque) =
            render_and_peak(&mut renderer, TextItem::new("M", BODY_RECT, 96.0));
        let (half, peak_half) = render_and_peak(
            &mut renderer,
            TextItem::new("M", BODY_RECT, 96.0).with_alpha(0.5),
        );

        assert_eq!(
            peak_opaque, 255,
            "an opaque white glyph should reach full white"
        );
        let delta = (i32::from(peak_half) - 128).abs();
        assert!(
            delta <= 3,
            "half-opacity glyph peaked at {peak_half}, expected ~128 (+/-3)"
        );
        // And the fade must be uniform, not a handful of pixels: the lit area
        // stays essentially the same, only its brightness halves. It is not
        // bit-identical because an anti-aliased edge pixel at coverage c drops
        // from round(255*c) to round(127.5*c) and the faintest ones round to 0.
        let (lit_opaque, lit_half) = (lit(&opaque), lit(&half));
        let drift = lit_opaque.abs_diff(lit_half);
        assert!(
            drift * 100 <= lit_opaque * 2,
            "alpha changed glyph coverage by {drift} px ({lit_opaque} -> {lit_half})"
        );
        assert!(lit_half > 100, "no glyph coverage to fade: {lit_half}");
    }

    /// Peak of the green channel over pixels that only the ring can have painted
    /// (pure green: the white body always lights red and blue as well).
    fn green_only(pixels: &[u8]) -> (usize, u8) {
        let mut count = 0;
        let mut peak = 0;
        for c in pixels.chunks_exact(4) {
            if c[0] == 0 && c[2] == 0 && c[1] > 0 {
                count += 1;
                peak = peak.max(c[1]);
            }
        }
        (count, peak)
    }

    /// An outlined item has to fade as a whole: the ring shares the body's
    /// opacity, otherwise a fading picture grows a bright halo as its glyphs
    /// disappear.
    ///
    /// WHY the ring's peak is bounded from above instead of being pinned at 128:
    /// glyphon stamps the ring as four offset copies of the same glyph, so where
    /// two copies overlap their alphas compose (0.5 then 0.5*(1-0.5) = 0.75) and
    /// such a pixel lands at 191 rather than 128. What must not happen is a
    /// single copy staying at 255 -- that would mean the ring never faded.
    #[test]
    fn alpha_fades_the_outline_too() {
        let Some(mut renderer) = offscreen() else {
            return;
        };
        let ringed = TextItem::new("M", BODY_RECT, 96.0).with_outline(3, [0, 255, 0]);
        let (opaque, _) = render_and_peak(&mut renderer, ringed.clone());
        let (half, _) = render_and_peak(&mut renderer, ringed.with_alpha(0.5));

        let (opaque_ring, opaque_peak) = green_only(&opaque);
        let (half_ring, half_peak) = green_only(&half);
        assert!(opaque_ring > 100, "no ring pixels at all: {opaque_ring}");
        assert_eq!(opaque_peak, 255, "an opaque ring must reach full green");
        assert!(
            half_peak >= 120,
            "ring faded more than the body did: peak {half_peak}"
        );
        // The ceiling is the eight-fold overlap case, not 128: 1 - (1 - 0.5)^8 =
        // 0.996 -> 254 (8-bit unorm rounding may hit 255). Verify the ring fades
        // appreciably relative to the opaque ring rather than pinning to 240.
        assert!(
            half_ring > 100,
            "the ring vanished instead of fading: {half_ring} px"
        );
        let opaque_mean: f64 = opaque
            .chunks_exact(4)
            .filter(|c| c[0] == 0 && c[2] == 0 && c[1] > 0)
            .map(|c| f64::from(c[1]))
            .sum::<f64>()
            / opaque_ring as f64;
        let half_mean: f64 = half
            .chunks_exact(4)
            .filter(|c| c[0] == 0 && c[2] == 0 && c[1] > 0)
            .map(|c| f64::from(c[1]))
            .sum::<f64>()
            / half_ring as f64;
        assert!(
            half_mean < opaque_mean,
            "half-alpha ring mean ({half_mean:.1}) did not fade below opaque mean ({opaque_mean:.1})"
        );
    }

    /// Zero alpha means "invisible", not "opaque": the item is skipped entirely
    /// and the frame stays black.
    #[test]
    fn zero_alpha_draws_nothing() {
        let Some(mut renderer) = offscreen() else {
            return;
        };
        let (frame, peak) = render_and_peak(
            &mut renderer,
            TextItem::new("M", BODY_RECT, 96.0).with_alpha(0.0),
        );
        assert_eq!(peak, 0, "alpha 0 must leave the frame black");
        assert_eq!(lit(&frame), 0);
        assert_eq!(
            renderer.text_stats().items,
            0,
            "the item is skipped, not drawn"
        );
    }

    /// A half-transparent item plus an outline is the nastiest combination the
    /// data layer can produce; the outline must still be visible and the body
    /// counters must stay body-only.
    #[test]
    fn an_outlined_item_keeps_its_alpha_path() {
        let Some(mut renderer) = offscreen() else {
            return;
        };
        renderer.draw_text(&[TextItem::new("M", BODY_RECT, 96.0)
            .with_alpha(0.5)
            .with_colour([200, 200, 200])
            .with_outline(2, [255, 0, 0])]);
        renderer.present();
        let frame = renderer.capture_rgba().expect("offscreen capture");
        let stats = renderer.text_stats().clone();
        assert_eq!(stats.items, 1);
        assert_eq!(stats.outlines, 8);
        assert!(
            count_pixels(&frame, |p| p[0] > 0 && p[1] == 0 && p[2] == 0) > 10,
            "red outline missing from the alpha path"
        );
    }

    #[test]
    fn synthetic_bold_offset_and_alpha_helpers_behave_conservatively() {
        assert_eq!(synthetic_bold_offset(10.0), 0.5);
        assert!((synthetic_bold_offset(20.0) - 0.6).abs() < 1e-5);
        // Scales proportionally at HiDPI sizes instead of capping at 1.0px.
        assert!((synthetic_bold_offset(64.0) - 1.92).abs() < 1e-5);
        assert!((synthetic_bold_offset(120.0) - 3.6).abs() < 1e-5);
        assert_eq!(synthetic_bold_offset(f32::NAN), 0.5);
        const { assert!(MAX_TRACKED_GLYPH_HASHES >= 16_384) };

        assert_eq!(synthetic_bold_stamp_alpha(0), 0);
        assert_eq!(synthetic_bold_stamp_alpha(255), 255);
        // Two stamps of `stamp` composite to 1 - (1 - s)^2 ≈ 0.50 -> 128.
        let half_stamp = synthetic_bold_stamp_alpha(128);
        let s = f32::from(half_stamp) / 255.0;
        let combined = ((1.0 - (1.0 - s) * (1.0 - s)) * 255.0).round() as i32;
        assert!(
            (combined - 128).abs() <= 2,
            "double-stamp alpha mismatch: stamp={half_stamp}, combined={combined}"
        );

        // Minimal synthetic SFNT with an `fvar` `wght` axis reaching 700.
        let mut fake_vf = vec![0u8; 64];
        fake_vf[0..4].copy_from_slice(&[0, 1, 0, 0]);
        fake_vf[4..6].copy_from_slice(&1u16.to_be_bytes());
        fake_vf[12..16].copy_from_slice(b"fvar");
        fake_vf[20..24].copy_from_slice(&28u32.to_be_bytes()); // offset
        fake_vf[24..28].copy_from_slice(&36u32.to_be_bytes()); // length
        fake_vf[28 + 4..28 + 6].copy_from_slice(&16u16.to_be_bytes()); // axesArrayOffset
        fake_vf[28 + 8..28 + 10].copy_from_slice(&1u16.to_be_bytes()); // axisCount
        fake_vf[28 + 10..28 + 12].copy_from_slice(&20u16.to_be_bytes()); // axisSize
        fake_vf[44..48].copy_from_slice(b"wght");
        fake_vf[56..60].copy_from_slice(&(700i32 << 16).to_be_bytes());
        assert!(font_bytes_has_variable_bold(&fake_vf));

        // Lowering max weight to 500 must not report variable bold.
        fake_vf[56..60].copy_from_slice(&(500i32 << 16).to_be_bytes());
        assert!(!font_bytes_has_variable_bold(&fake_vf));
        assert!(!font_bytes_has_variable_bold(&[]));
    }

    /// Non-sRGB UNORM framebuffers must use `ColorMode::Web` so mid-tone RGB values
    /// land directly in the framebuffer without an unwanted `srgb_to_linear` pass.
    #[test]
    fn mid_tone_colours_are_not_darkened_on_unorm_target() {
        let Some(mut renderer) = offscreen() else {
            return;
        };
        let want = [200u8, 128, 64];
        renderer.draw_text(&[TextItem::new("M", BODY_RECT, 96.0).with_colour(want)]);
        renderer.present();
        let frame = renderer.capture_rgba().expect("offscreen capture");

        let mut peaks = [0u8; 3];
        for px in frame.chunks_exact(4) {
            for c in 0..3 {
                peaks[c] = peaks[c].max(px[c]);
            }
        }
        for c in 0..3 {
            let delta = (i32::from(peaks[c]) - i32::from(want[c])).abs();
            assert!(
                delta <= 2,
                "channel {c} darkened or shifted on Rgba8Unorm: got {peaks:?}, expected {want:?}"
            );
        }
    }

    /// When a static 400-weight font (such as `Lolita.ttf`) is asked to render
    /// `weight = 700`, synthetic bold must visibly widen glyph coverage relative
    /// to `weight = 400`.
    #[test]
    fn synthetic_bold_widens_static_regular_font_coverage() {
        let Some(mut renderer) = offscreen() else {
            return;
        };
        renderer.draw_text(&[TextItem::new("M", BODY_RECT, 96.0).with_weight(400)]);
        renderer.present();
        let regular = renderer.capture_rgba().expect("regular capture");

        renderer.draw_text(&[TextItem::new("M", BODY_RECT, 96.0).with_weight(700)]);
        renderer.present();
        let bold = renderer.capture_rgba().expect("bold capture");

        assert!(
            lit(&bold) > lit(&regular),
            "expected synthetic bold (weight 700) to light more pixels than regular (400): {} vs {}",
            lit(&bold),
            lit(&regular)
        );
    }

    fn any_test_font() -> Option<Vec<u8>> {
        windows_font("msyhbd.ttc")
            .or_else(|| windows_font("arial.ttf"))
            .or_else(|| windows_font("segoeui.ttf"))
            .or_else(|| std::fs::read("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf").ok())
            .or_else(|| std::fs::read("/System/Library/Fonts/Helvetica.ttc").ok())
            .or_else(test_font)
            .filter(|b| !b.is_empty())
    }

    fn second_test_font() -> Option<Vec<u8>> {
        windows_font("segoeui.ttf")
            .or_else(|| windows_font("times.ttf"))
            .or_else(|| windows_font("consola.ttf"))
            .filter(|b| !b.is_empty())
    }

    /// Hot-swapping fonts via `set_font_sources` must reset the CPU swash cache and
    /// mark the GPU atlas dirty so subsequent `prepare` calls rebuild it instead of
    /// reusing stale `fontdb::ID` bitmaps.
    #[test]
    fn font_hot_swap_recreates_swash_cache_and_rebuilds_atlas() {
        let Some(font_a) = any_test_font() else {
            eprintln!("skipping font hot-swap test: no system or game font found");
            return;
        };
        let renderer = match crate::Renderer::new_offscreen() {
            Ok(r) => r,
            Err(err) => {
                eprintln!("skipping font hot-swap test: {err}");
                return;
            }
        };
        let (device, queue) = renderer.test_device_queue();
        let mut text = TextRenderer::new(device, queue, crate::FRAME_FORMAT, [1024, 576]);

        let src_a: SharedFontBytes = Arc::new(font_a);
        text.set_font_sources(&[Arc::clone(&src_a)])
            .expect("initial font load");
        assert!(
            !text.atlas_dirty,
            "initial font load should not mark freshly created atlas dirty"
        );

        let item = [TextItem::new("Hello M", BODY_RECT, 32.0)];
        let stats_a = text
            .prepare(device, queue, &item)
            .expect("prepare with font A");
        assert_eq!(stats_a.items, 1);

        let src_b: SharedFontBytes = second_test_font()
            .map(|b| Arc::new(b) as SharedFontBytes)
            .unwrap_or(src_a);
        text.set_font_sources(&[src_b]).expect("hot-swap font");
        assert!(
            text.atlas_dirty,
            "hot-swapping font must mark atlas dirty for rebuild on next prepare"
        );
        assert_eq!(text.active_layers, 0);

        let stats_b = text
            .prepare(device, queue, &item)
            .expect("prepare after hot-swap");
        assert_eq!(stats_b.items, 1);
        assert!(
            !text.atlas_dirty,
            "prepare must rebuild the dirty atlas and clear the dirty flag"
        );
    }

    /// Dropping from 20 active text layers back to 1 and calling `trim()` must
    /// truncate trailing idle `layer_glyphs` and `layer_frames` GPU objects.
    #[test]
    fn trim_shrinks_layer_glyphs_after_dropping_from_20_layers_to_1() {
        let Some(font) = any_test_font() else {
            eprintln!("skipping layer-shrink test: no system or game font found");
            return;
        };
        let renderer = match crate::Renderer::new_offscreen() {
            Ok(r) => r,
            Err(err) => {
                eprintln!("skipping layer-shrink test: {err}");
                return;
            }
        };
        let (device, queue) = renderer.test_device_queue();
        let mut text = TextRenderer::new(device, queue, crate::FRAME_FORMAT, [1024, 576]);
        text.set_font(&font).expect("font load");

        let twenty_items: Vec<Vec<TextItem>> = (0..20)
            .map(|i| {
                vec![TextItem::new(
                    format!("L{i}"),
                    [10.0, (i as f32) * 24.0, 200.0, 24.0],
                    16.0,
                )]
            })
            .collect();
        let twenty_slices: Vec<&[TextItem]> = twenty_items.iter().map(Vec::as_slice).collect();
        let stats_20 = text
            .prepare_layers(device, queue, &twenty_slices)
            .expect("prepare 20 layers");
        assert_eq!(stats_20.items, 20);
        assert_eq!(text.layer_glyphs.len(), 20);
        assert_eq!(text.layer_frames.len(), 20);

        // Trimming while 20 layers are still active keeps all 20 renderers.
        text.trim();
        assert_eq!(text.layer_glyphs.len(), 20);
        assert_eq!(text.layer_frames.len(), 20);

        // Drop back to 1 layer; pool stays warm until `trim()` runs.
        let one_slice = [twenty_items[0].as_slice()];
        let stats_1 = text
            .prepare_layers(device, queue, &one_slice)
            .expect("prepare 1 layer");
        assert_eq!(stats_1.items, 1);
        assert_eq!(text.layer_glyphs.len(), 20);

        // Trimming shrinks trailing idle layers down to the active count (1).
        text.trim();
        assert_eq!(text.layer_glyphs.len(), 1);
        assert_eq!(text.layer_frames.len(), 1);

        // Clearing all layers and trimming releases the final idle layer renderer.
        text.clear();
        text.trim();
        assert_eq!(text.layer_glyphs.len(), 0);
        assert_eq!(text.layer_frames.len(), 0);
    }

    #[test]
    fn trim_if_dirty_skips_unchanged_glyph_sets_and_runs_after_new_glyphs() {
        let Some(font) = any_test_font() else {
            eprintln!("skipping trim_if_dirty test: no system or game font found");
            return;
        };
        let renderer = match crate::Renderer::new_offscreen() {
            Ok(r) => r,
            Err(err) => {
                eprintln!("skipping trim_if_dirty test: {err}");
                return;
            }
        };
        let (device, queue) = renderer.test_device_queue();
        let mut text = TextRenderer::new(device, queue, crate::FRAME_FORMAT, [1024, 576]);
        text.set_font(&font).expect("font load");

        // Freshly initialized with no glyphs prepared -> skip.
        assert!(!text.trim_if_dirty());

        let hello = [TextItem::new("Hello", [10.0, 10.0, 200.0, 32.0], 18.0)];
        text.prepare(device, queue, &hello).expect("prepare hello");
        // New glyphs were rasterized -> trim executes.
        assert!(text.trim_if_dirty());
        // Immediately calling again without new glyphs -> skip.
        assert!(!text.trim_if_dirty());

        // Preparing the exact same glyphs after trim must NOT re-dirty the atlas.
        text.prepare(device, queue, &hello)
            .expect("prepare hello again");
        assert!(!text.trim_if_dirty());

        // Introducing a brand-new glyph marks the atlas dirty again.
        let world = [TextItem::new("Hello!", [10.0, 10.0, 200.0, 32.0], 18.0)];
        text.prepare(device, queue, &world).expect("prepare hello!");
        assert!(text.trim_if_dirty());
        assert!(!text.trim_if_dirty());
    }

    #[test]
    fn max_size_px_accommodates_4k_hidpi_scaling() {
        assert_eq!(MAX_SIZE_PX, 512.0);
        let big = TextItem::new("4K", [0.0, 0.0, 200.0, 50.0], 160.0);
        let mapped = map_text_item_to_physical(&big, [40.0, 20.0], 3.0);
        assert_eq!(mapped.size_px, 480.0);
        assert_eq!(mapped.rect, [40.0, 20.0, 600.0, 150.0]);
        assert!(mapped.size_px <= MAX_SIZE_PX);
    }

    #[test]
    fn physical_mapping_rounds_outline_width_and_keeps_auto_boxes() {
        let item =
            TextItem::new("text", [10.0, 20.0, 120.0, 24.0], 18.0).with_outline(2, [0, 0, 0]);
        let mapped = map_text_item_to_physical(&item, [100.0, 60.0], 2.5);
        assert_eq!(mapped.rect, [125.0, 110.0, 300.0, 60.0]);
        assert_eq!(mapped.size_px, 45.0);
        assert_eq!(mapped.outline.map(|o| o.width_px), Some(5));
        assert_eq!(mapped.outline.map(|o| o.colour), Some([0, 0, 0]));

        // Thin outline on small scale never rounds to 0 (would disable outline).
        let thin = TextItem::new("x", [0.0, 0.0, 50.0, 20.0], 16.0).with_outline(1, [0, 0, 0]);
        let mapped_thin = map_text_item_to_physical(&thin, [0.0, 0.0], 1.2);
        assert_eq!(mapped_thin.outline.map(|o| o.width_px), Some(1));
        let mapped_thick = map_text_item_to_physical(&thin, [0.0, 0.0], 1.6);
        assert_eq!(mapped_thick.outline.map(|o| o.width_px), Some(2));

        // Degenerate WOLF 1x1 picture rect must stay auto-sized at scale 3.
        let auto = TextItem::new("多行\n文本", [50.0, 60.0, 1.0, 1.0], 16.0);
        let mapped_auto = map_text_item_to_physical(&auto, [10.0, 10.0], 3.0);
        assert_eq!(mapped_auto.rect[2], AUTO_BOX_THRESHOLD);
        assert_eq!(mapped_auto.rect[3], AUTO_BOX_THRESHOLD);
        let bx = layout_box(mapped_auto.rect, [3072, 1728]).expect("auto box");
        assert!(bx.width > 100.0 && bx.height > 50.0);

        // Bounds helper covers outline radius and rejects offscreen rects.
        let bounds = logical_item_bounds(&item).expect("bounds");
        assert_eq!(bounds, [8.0, 18.0, 132.0, 46.0]);
        assert!(
            logical_item_bounds(&TextItem::new("x", [5000.0, 0.0, 10.0, 10.0], 12.0)).is_none()
        );
    }

    #[test]
    fn outline_emits_eight_cardinal_and_diagonal_placements() {
        let Some(font) = any_test_font() else {
            eprintln!("skipping diagonal outline test: no system or game font found");
            return;
        };
        let (mut system, font_id, family, fallback_ids) =
            build_font_system(&font).expect("build font system");
        let mut frame = PreparedFrame::default();
        let item = TextItem::new("M", [40.0, 40.0, 100.0, 60.0], 24.0).with_outline(4, [0, 0, 0]);
        shape_items_into(
            &mut system,
            font_id,
            &fallback_ids,
            &family,
            true,
            [1024, 576],
            &[item],
            &mut frame,
        );
        // 8 outline stamps + 1 body stamp.
        assert_eq!(frame.stats.outlines, 8);
        assert_eq!(frame.placed.len(), 9);
        let d = 4.0 * std::f32::consts::FRAC_1_SQRT_2;
        let expected_offsets = [
            (4.0, 0.0),
            (-4.0, 0.0),
            (0.0, 4.0),
            (0.0, -4.0),
            (d, d),
            (d, -d),
            (-d, d),
            (-d, -d),
        ];
        for (i, (dx, dy)) in expected_offsets.iter().enumerate() {
            assert!((frame.placed[i].left - (40.0 + dx)).abs() < 1e-4);
            assert!((frame.placed[i].top - (40.0 + dy)).abs() < 1e-4);
        }
    }
}
