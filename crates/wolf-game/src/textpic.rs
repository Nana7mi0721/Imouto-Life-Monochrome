//! Layout of `150` Picture *text pictures* (display types 2 and 4).
//!
//! # Why this module exists
//!
//! `150` has seven display kinds. Kinds 2 and 4 do not name an asset at all: their
//! argument tail is a *markup string* that the engine lays out with a font inside
//! the picture box. 2,736 of this game's 20,424 `150` instructions are text pictures
//! (2,645 of type 2, 91 of type 4) and 2,403 of those carry a markup string, so this
//! is not a corner case - it is the whole HUD.
//!
//! Stripping the markup (`messagetext::strip`) and drawing every text picture at
//! `choice::TEXT_PX` collapses the HUD into overlapping labels: CE217 alone places
//! three text pictures that only make sense with their own sizes *and* their own
//! anchors - `\f[18]73\f[14]日` right-aligned on x=66,
//! `\f[24]\v[4]:\v[5]` right-aligned on x=140, `\f[18]周六` left-aligned on x=150.
//!
//! # Scope
//!
//! Pure maths, like the rest of this crate: no GPU, no font rasteriser, no clock. One
//! markup string plus an anchor becomes a list of [Run]s, and each run is one text area
//! for the renderer. Everything the layout needs from the outside world comes through
//! [Ctx], so the module is unit-testable on a machine that has never seen `Data/` - which
//! matters, because the retail game is the only reference implementation and it cannot
//! be scripted.
//!
//! # Escape grammar
//!
//! The grammar is not re-implemented here: `wolf_format::messagetext::tokenize` is the single
//! source of truth for markup (the same tokeniser the message window and the text dump
//! use; its catalogue is docs/TEXT_SPEC.md section 2). This module only decides what
//! each token *means for layout*:
//!
//! | token | effect |
//! | --- | --- |
//! | `\f[n]` | font size in pixels; starts a new [Run] |
//! | `\c[n]` | font colour *index* into SystemDB `12:文字色`; starts a new run |
//! | `\E` / `\N` | outline on / off; starts a new run |
//! | `\v[n]` | numeric variable `n`, rendered in decimal |
//! | `\s[n]`, `\cself[n]` | string variable `n` (see the [Vars] contract) |
//! | `\cdb[a:b:c]`, `\udb[a:b:c]` | database cell; a missing cell renders as empty |
//! | `\n` | hard line break |
//! | `<R>` | right-align the *rest of the line* against the block's right edge |
//!
//! Everything else the tokeniser knows about (ruby, inline icons, typewriter speed,
//! letter spacing, `\ax`/`\ay` absolute positioning) is layout-neutral here and is
//! dropped intentionally rather than guessed at.
//!
//! # Anchors
//!
//! `150` carries the anchor in bits 12..14 of its head word (crate::picture::Screen
//! already decodes it). Only the top-left and centre anchors were ever verified; the
//! other three are derived from the retail screenshot `Save/save1.jpg`:
//!
//! * anchor 3 (`0x3000`) puts the block's *right edge* on x. Pic 6200 is
//!   `\f[24]\v[4]:\v[5]` at x=140 and its ink lands on x 85..138; pic 6211 is
//!   `\f[18]\v[160]\f[14]日` at x=66 and its ink lands on x 32..64.
//! * anchor 0 puts the *left edge* on x (pic 6210 at x=150 draws from x=151).
//! * anchors 2 and 4 move the block's *bottom edge* to y, by symmetry with 1.
//!
//! # Widths (read this before trusting a number)
//!
//! [measure] uses the crate's single width rule, `choice::advance_at`: a full-width glyph
//! advances one em, anything else half an em. The message window and the choice list
//! already use that rule, and one rule beats three.
//!
//! It is, however, an *approximation* of the retail engine, and the difference is
//! measurable. WOLF draws text pictures with DxLib and the real font (this game ships
//! `Fonts/Lolita.ttf`, upm 2048), so advances are proportional:
//!
//! * `21:40` at 24 px: real advances sum to 56.31 px (2=0.4990 em, 1=0.4595,
//!   :=0.2993, 4=0.4888, 0=0.5996). With the block's right edge on x=140 the left edge
//!   lands on 83.7 and the first ink pixel on 85 - exactly what the retail screenshot
//!   shows. The half-em rule gives 60, i.e. a left edge of 80 and a 5 px left bearing
//!   that no digit in this font has.
//! * `90日` (`\f[18]90\f[14]日`) at x=66: real advances give 34.6 px, left edge
//!   31.4, measured ink starts on 32. The half-em rule gives 32, left edge 34.
//!
//! So the half-em rule over-measures a digit run by about 6%, which shows up as a 3-4 px
//! shift on anchors 1, 3 and 4. Rather than smuggle a font metrics table into this crate
//! (the renderer already owns the font, and this module must stay testable without one),
//! every entry point has a `_with` twin that takes the advance function. The host can pass
//! cosmic-text's shaped advances once the renderer is wired to it; until then [measure] is
//! the documented approximation.
//!
//! # Variables and self variables
//!
//! Two conventions matter, and both exist because of how this game writes its HUD:
//!
//! * `Vars::text_in` receives the bank so a host can route `\s[n]`, `\self[n]` and
//!   `\cself[n]` to different stores. Its default forwards to [Vars::text], which must
//!   return the *decimal rendering of numeric slots too*. The game writes
//!   `\f[\cself[19]]` - a font size read from a self variable - so the evaluator asks
//!   [Vars::text_in] for it and parses the digits.
//! * [Vars::num] is only used for `\v[n]`, whose bank is the normal numeric array.
//!
//! That split keeps the module free of any "is this slot numeric?" heuristic, which this
//! crate cannot answer without the VM's own type information.

use crate::choice;
use wolf_format::messagetext::{tokenize, Align, CodeKind, TextToken, VarBank, VarRef};

/// Line pitch as a multiple of the largest font size on the line.
///
/// 1.3 is the ratio the message window uses (a 20 px font advances 23 px, a 26 px one
/// 29 px with the scaled Game.dat spacing), and it is the only ratio the retail HUD is
/// consistent with. For the
/// uniform-font lines that every multi-line text picture in this game uses, it
/// reproduces the brief's "rows x font_px x ratio" exactly while still keeping a
/// mixed-size line from colliding with the line under it.
pub const DEFAULT_LINE_PITCH_RATIO: f32 = 1.3;

/// How far above [Run::y] the glyph ink of a line actually starts, as a fraction of the
/// font size.
///
/// A [Run] box is one 1.3 em text line (see [DEFAULT_LINE_PITCH_RATIO]); cosmic-text
/// puts the glyph's cap height in the middle of that line, leaving roughly 0.3 em of
/// blank half-leading above it. WOLF's GDI text pass anchors the *ink* near the picture's
/// y, so the host lifts the quad by this fraction to line the two up. The save-slot
/// screenshot measures 16 px labels 5 px low without this nudge (data row 4 px, time row
/// 5 px, slot name 6 px below their retail positions) and the same ~0.3 em offset holds
/// at 20 px.
pub const TEXT_TOP_NUDGE_RATIO: f32 = 0.3;

/// Extra downward shift applied to plain-pixel text pictures.
///
/// The retail HUD puts 24 px `19:30` ink at y 11 for a picture at y 7, four pixels
/// below the ink position the half-leading lift produces; 18 px `周一` and 16 px
/// `持有金钱` show the same four-to-five pixel gap. Save-grid rows (12xxx slots)
/// match without it, so this is only added when `ui <= 1`.
pub const PLAIN_TEXT_TOP_OFFSET: f32 = 4.0;

/// Smallest font size an escape may set, in pixels.
///
/// `\f[0]` and `\f+[-40]` both occur in the wild; a zero or negative size would make
/// every advance zero, which collapses the line to a point and loses the text. One
/// pixel keeps the run visible and the arithmetic finite.
pub const MIN_FONT_PX: f32 = 1.0;

/// Which line-advance rule a layout uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pitch {
    /// Text pictures and HUD blocks: the 1.3 em ratio measured on the static labels.
    Standard,
    /// Message content copied into a picture (CE270's balloon body): the engine's
    /// message line height, `Sys8 + scaled text_line_spacing` (23 px at Sys8 = 20).
    Message,
}

/// Guards `\f[\cself[\cself[\cself[...]]]]`, which the tokeniser alone would
/// happily keep unwrapping.
const MAX_ESCAPE_DEPTH: u8 = 8;

/// The escape state a run inherits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// Layout font size for this run, in pixels.
    pub font_px: f32,
    /// Size requested by the last `\f[n]`, before the no-antialias adjustment.
    pub requested_px: f32,
    /// Whether `\A+` is in effect. Retail turns antialiasing off for the save-slot
    /// names with `\A-`, and its raster path then draws with the fixed 16 px base
    /// face; keeping the requested size here lets a later `\A+` restore it.
    pub anti_alias: bool,
    /// Colour index as set by the last `\c[n]`, or `None` for the default (white; the
    /// picture's own tone still applies on top).
    pub colour: Option<i32>,
    /// Whether `\E` is in effect for this run.
    pub outline: bool,
}

/// One contiguous piece of one line that renders with a single [Style].
///
/// The renderer turns each run into one text area, so a style change *has* to split:
/// glyphon applies colour per glyph attribute and size per layout, and a run is the
/// smallest unit that keeps both right. One shaping call per style change is cheap -
/// the retail HUD averages well under two per picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// Text to draw, with every escape already resolved.
    pub text: String,
    /// Left edge in picture-local pixels.
    pub x: f32,
    /// Top edge of this line's box in picture-local pixels.
    pub y: f32,
    /// Font size for this run.
    pub font_px: f32,
    /// Colour index, resolved through [Colours] by the renderer (see [rgb]).
    pub colour: Option<i32>,
    /// Whether the text is outlined (the `\E` flag).
    pub outline: bool,
    /// True when `<R>` placed this run against the block's right edge.
    ///
    /// Reported separately from [Run::x] so the host can tell the two placements apart
    /// when it has to re-flow a picture on its own.
    pub align_right: bool,
    /// Advance width of [Run::text] at [Run::font_px], in pixels.
    ///
    /// The layout already walks every chunk to advance the cursor, so keeping the width
    /// here lets the host build its render quads without measuring the same run again.
    pub width: f32,
}

/// Everything the layout reads from the running game.
///
/// All three are trait objects so this crate keeps its "no GPU, no data files"
/// property: the host hands over live VM state, a test hands over constants.
pub struct Ctx<'a> {
    /// Variable banks.
    pub vars: &'a dyn Vars,
    /// Database cells.
    pub cells: &'a dyn Cells,
    /// The SystemDB `12:文字色` palette that `\c[n]` indexes.
    pub colours: &'a dyn Colours,
    /// Font size to use before any `\f` escape, normally SystemDB `8:フォントサイズ`
    /// (20 px in this game, written there by common event 48). A literal `\f[0]` also
    /// means "default", i.e. this same size: the save-slot data/time rows use `\f[0]`
    /// and measure 20 px in the reference screenshot.
    pub default_font_px: f32,
    /// Size of retail's non-antialiased raster face (`A-`), 16 px in this game.
    ///
    /// The save-slot names switch antialiasing off right before their text; their glyphs
    /// then measure 16 px while the same `\f[0]` rows above them draw at 20 px. Keeping
    /// this as a separate value models that raster path without pretending `\f[0]` is
    /// 16 px, which made every date/time row too small.
    pub base_font_px: f32,
}

/// Numeric and string variable reads.
///
/// Implementors point this at the *caller's* self-variable bank when the picture
/// belongs to a common event, which is what `\cself` means.
pub trait Vars {
    /// A numeric variable, `\v[n]`.
    fn num(&self, index: usize) -> i32;

    /// A string or self variable, `\s[n]` and `\cself[n]`.
    ///
    /// Must return the decimal form for slots that currently hold a number, because
    /// `\f[\cself[19]]` reads a font size through this method.
    fn text(&self, index: usize) -> String;

    /// A string or self variable read from a specific bank.
    ///
    /// The default keeps existing hosts working: `\s[n]`, `\self[n]` and `\cself[n]`
    /// all forward to [Vars::text]. A host that owns more than one string store overrides
    /// this so each escape keeps the bank its tokeniser assigned.
    fn text_in(&self, _bank: VarBank, index: usize) -> String {
        self.text(index)
    }
}

/// Database cell reads, `\cdb`, `\udb` and `\sdb`.
pub trait Cells {
    /// A cell of the type-`ty` common database.
    fn cdb(&self, ty: i32, row: i32, column: i32) -> Option<String>;

    /// A cell of the type-`ty` user database.
    fn udb(&self, ty: i32, row: i32, column: i32) -> Option<String>;

    /// A cell of the type-`ty` system database (`\sdb[ty:row:col]`).
    fn sdb(&self, _ty: i32, _row: i32, _column: i32) -> Option<String> {
        None
    }
}

/// The palette `\c[n]` indexes.
pub trait Colours {
    /// RGB for a colour index, or `None` for "default".
    fn colour(&self, index: i32) -> Option<[u8; 3]>;
}

/// Advance width of one character, in pixels.
type Advance<'a> = &'a dyn Fn(char, f32) -> f32;

/// Width of a plain, markup-free string at `font_px`.
///
/// Newlines have no advance, so a whole string can be measured at once; a caller that
/// wants per-line widths splits first ([block_size] does).
#[must_use]
pub fn measure(text: &str, font_px: f32) -> f32 {
    measure_with(text, font_px, &|ch, px| choice::advance_at(ch, px))
}

/// [measure] with a caller-supplied advance function.
///
/// The host should pass the renderer's shaped advances: the half-em rule in
/// `choice::advance_at` over-measures a digit run by about 6% (see the module docs), and
/// that error is what pushes right-aligned HUD text a few pixels off.
#[must_use]
pub fn measure_with(text: &str, font_px: f32, advance: Advance<'_>) -> f32 {
    text.chars()
        .filter(|ch| *ch != '\n')
        .map(|ch| advance(ch, font_px))
        .sum()
}

/// True when the markup carries at least one inline `\img` image.
///
/// The engine draws inline images through the atlas sprite pass, not through the
/// font, so the text pass has to know whether a text picture owns its pixels
/// entirely or only borrows them.
#[must_use]
pub fn has_inline_image(raw: &str) -> bool {
    wolf_format::messagetext::contains_inline_image(raw)
}

/// True when the markup carries inline images and nothing else that draws ink.
///
/// A picture that is *only* images belongs to the atlas sprite pass. A picture
/// that mixes images and text belongs to the text pass instead: the passes cannot
/// share one pen, and the shipped data contains no mixed picture, so keeping the
/// words is safer than silently dropping the whole picture.
#[must_use]
pub fn is_inline_image_only(raw: &str) -> bool {
    let mut images = 0_usize;
    for token in tokenize(raw) {
        match token {
            TextToken::Image(_) | TextToken::ImageNearest(_) => images += 1,
            TextToken::Text(text) => {
                if !text.trim().is_empty() {
                    return false;
                }
            }
            TextToken::Backslash
            | TextToken::Var(_)
            | TextToken::Ruby { .. }
            | TextToken::Icon(_)
            | TextToken::IconNearest(_) => return false,
            _ => {}
        }
    }
    images > 0
}

/// A cheap fingerprint of everything about `raw` that its laid-out runs depend on.
///
/// `Game::text_quads` caches one `Vec<TextQuad>` per text picture and needs a key that
/// changes whenever re-laying the picture would produce different quads. Position, anchor
/// and alpha are folded in by the caller; this function covers the part that comes from
/// the markup itself, including every variable, database cell and palette colour an escape
/// reads. Two calls with the same resolved content return the same value; a variable that
/// changes what the picture renders returns a different one, which invalidates the cache.
///
/// The value is only required to be stable within one process (the cache lives in memory),
/// so [DefaultHasher](std::collections::hash_map::DefaultHasher) is enough.
///
/// A markup string with no variable or computed-code escape lays out the same for the same
/// bytes, so the common static label hashes its raw text and skips the layout walk entirely.
/// Dynamic markup is resolved through `ctx` with a zero advance (no glyph shaping) and the
/// resolved text, per-run style and palette colour are hashed instead.
#[must_use]
pub fn fingerprint(raw: &str, ctx: &Ctx<'_>) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    ctx.default_font_px.to_bits().hash(&mut hasher);
    ctx.base_font_px.to_bits().hash(&mut hasher);
    if !raw.as_bytes().contains(&b'\\') || is_static_no_color(raw) {
        // Without any `Var`, `Code`, or `Color` token, hashing `raw` directly matches
        // the `!dynamic` branch below bit-for-bit without allocating a token vector.
        raw.hash(&mut hasher);
        return hasher.finish();
    }
    let tokens = tokenize(raw);
    let dynamic = tokens
        .iter()
        .any(|token| matches!(token, TextToken::Var(_) | TextToken::Code { .. }));
    if !dynamic {
        // The raw bytes (plus the default size above) are the whole input. Still fold in
        // the palette so a `\c[n]` label follows a palette change.
        raw.hash(&mut hasher);
        for token in &tokens {
            if let TextToken::Color(index) = token {
                rgb(ctx, Some(*index as i32)).hash(&mut hasher);
            }
        }
        return hasher.finish();
    }
    let zero = |_ch: char, _px: f32| 0.0_f32;
    let runs = layout_with(raw, 0.0, 0.0, 0, ctx, &zero);
    runs.len().hash(&mut hasher);
    for run in &runs {
        run.text.hash(&mut hasher);
        run.font_px.to_bits().hash(&mut hasher);
        run.colour.hash(&mut hasher);
        run.outline.hash(&mut hasher);
        run.align_right.hash(&mut hasher);
        rgb(ctx, run.colour).hash(&mut hasher);
    }
    hasher.finish()
}

/// Returns `true` only when `tokenize(raw)` is guaranteed to emit neither
/// `TextToken::Var`, `TextToken::Code`, nor `TextToken::Color`.
///
/// Any unknown, unclosed, nested, colour, or variable-like escape returns `false`
/// so [`fingerprint`] falls back to `tokenize(raw)` with identical output.
fn is_static_no_color(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let after = i + 1;
        let Some(&head) = bytes.get(after) else {
            return true;
        };
        match head {
            b'\\' | b'E' | b'N' | b'>' | b'<' | b'!' | b'^' | b'.' => {
                i = after + 1;
                continue;
            }
            b'A' => match bytes.get(after + 1).copied() {
                Some(b'+' | b'-') => {
                    i = after + 2;
                    continue;
                }
                _ => return false,
            },
            _ => {}
        }
        let Some((name_len, signed)) = static_int_code_prefix(&raw[after..]) else {
            return false;
        };
        let body_start = after + name_len + 1;
        let mut cursor = body_start;
        while cursor < bytes.len() && bytes[cursor] != b']' {
            if bytes[cursor] == b'[' {
                return false;
            }
            cursor += 1;
        }
        if cursor >= bytes.len() {
            return false;
        }
        let body = &raw[body_start..cursor];
        let valid = if signed {
            is_canonical_i32(body)
        } else {
            is_canonical_u32(body)
        };
        if !valid {
            return false;
        }
        i = cursor + 1;
    }
    true
}

/// Matches bracketed integer codes from `wolf_format::messagetext::CODE_NAMES`
/// whose canonical integer arguments never emit `Var`, `Code`, or `Color`.
fn static_int_code_prefix(rest: &str) -> Option<(usize, bool)> {
    const CODES: &[(&str, bool)] = &[
        ("space", true),
        ("ax", true),
        ("ay", true),
        ("bx", true),
        ("f+", true),
        ("mx", true),
        ("my", true),
        ("sp", false),
        ("-", true),
        ("f", false),
        ("m", true),
    ];
    for &(name, signed) in CODES {
        if rest.starts_with(name) && rest.as_bytes().get(name.len()).copied() == Some(b'[') {
            return Some((name.len(), signed));
        }
    }
    None
}

fn is_canonical_u32(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.is_empty() || (bytes.len() > 1 && bytes[0] == b'0') {
        return false;
    }
    bytes.iter().all(u8::is_ascii_digit) && text.parse::<u32>().is_ok()
}

fn is_canonical_i32(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let bytes = digits.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if text.len() > digits.len() {
        if bytes[0] == b'0' {
            return false;
        }
    } else if bytes.len() > 1 && bytes[0] == b'0' {
        return false;
    }
    bytes.iter().all(u8::is_ascii_digit) && text.parse::<i32>().is_ok()
}

/// Size of the block `raw` would occupy, in pixels.
///
/// The picture layer needs this for text pictures: their box is not given by an asset
/// (there is no asset), so the laid-out block is the box.
#[must_use]
pub fn block_size(raw: &str, ctx: &Ctx<'_>) -> (f32, f32) {
    block_size_with(raw, ctx, Pitch::Standard)
}

/// [block_size] with message line spacing.
///
/// CE270 copies the message body into picture 36013 and asks the engine for that
/// picture's height. The body must therefore advance by the message window's 23 px
/// pitch, not the 26 px static-label ratio, or a three-line balloon measures too tall
/// and the last row is pushed past the frame.
#[must_use]
pub fn block_size_message(raw: &str, ctx: &Ctx<'_>) -> (f32, f32) {
    block_size_with(raw, ctx, Pitch::Message)
}

fn block_size_with(raw: &str, ctx: &Ctx<'_>, pitch: Pitch) -> (f32, f32) {
    let mut builder = Builder::for_pitch(ctx, &|ch, px| choice::advance_at(ch, px), pitch);
    builder.run(raw);
    let lines = std::mem::take(&mut builder.lines);
    let width = lines.iter().map(|line| line.width).fold(0.0_f32, f32::max);
    let height = lines.iter().map(|line| line_pitch(ctx, line, pitch)).sum();
    (width, height)
}

/// Lay `raw` out inside a block whose anchor sits on `(x, y)`.
///
/// `anchor` is the 3-bit code from `150`'s head word: 0 top-left, 1 centre,
/// 2 bottom-left, 3 top-right, 4 bottom-right; anything else is treated as top-left.
#[must_use]
pub fn layout(raw: &str, x: f32, y: f32, anchor: u8, ctx: &Ctx<'_>) -> Vec<Run> {
    layout_with(raw, x, y, anchor, ctx, &|ch, px| choice::advance_at(ch, px))
}

/// [layout] with a caller-supplied advance function.
#[must_use]
pub fn layout_with(
    raw: &str,
    x: f32,
    y: f32,
    anchor: u8,
    ctx: &Ctx<'_>,
    advance: Advance<'_>,
) -> Vec<Run> {
    layout_with_pitch(raw, x, y, anchor, ctx, advance, Pitch::Standard)
}

/// [layout_with] with message line spacing for CE270's balloon body.
#[must_use]
pub fn layout_message_with(
    raw: &str,
    x: f32,
    y: f32,
    anchor: u8,
    ctx: &Ctx<'_>,
    advance: Advance<'_>,
) -> Vec<Run> {
    layout_with_pitch(raw, x, y, anchor, ctx, advance, Pitch::Message)
}

fn layout_with_pitch(
    raw: &str,
    x: f32,
    y: f32,
    anchor: u8,
    ctx: &Ctx<'_>,
    advance: Advance<'_>,
    pitch: Pitch,
) -> Vec<Run> {
    let mut builder = Builder::for_pitch(ctx, advance, pitch);
    builder.run(raw);
    let lines = std::mem::take(&mut builder.lines);

    let block_w = lines.iter().map(|line| line.width).fold(0.0_f32, f32::max);
    let block_h: f32 = lines.iter().map(|line| line_pitch(ctx, line, pitch)).sum();
    let (left, mut top) = anchor_origin(anchor, x, y, block_w, block_h);

    let mut runs = Vec::new();
    for line in &lines {
        let split = line
            .tail_from
            .unwrap_or(line.chunks.len())
            .min(line.chunks.len());
        let line_font_px = line_font_px(ctx, line);
        let mut line_top = top;
        let mut cursor = left;
        for chunk in &line.chunks[..split] {
            if let Some(absolute_x) = chunk.absolute_x {
                cursor = x + absolute_x;
            }
            if let Some(absolute_y) = chunk.absolute_y {
                line_top = y + absolute_y;
            }
            let width = width_of(&chunk.text, chunk.style.font_px, advance);
            // Retail aligns every run on a line to the line's tallest font baseline:
            // the engine draws at `y + (line_max_font - run_font) * scale`. Without
            // this a small run after a large one sits too high, e.g. the HUD
            // `[32]1[14]天` block.
            let run_y = line_top + (line_font_px - chunk.style.font_px);
            let mut run = run_of(chunk, cursor, run_y, false);
            run.width = width;
            runs.push(run);
            cursor += width;
        }
        if split < line.chunks.len() {
            let tail: f32 = line.chunks[split..]
                .iter()
                .map(|chunk| width_of(&chunk.text, chunk.style.font_px, advance))
                .sum();
            cursor = left + block_w - tail;
            for chunk in &line.chunks[split..] {
                if let Some(absolute_x) = chunk.absolute_x {
                    cursor = x + absolute_x;
                }
                if let Some(absolute_y) = chunk.absolute_y {
                    line_top = y + absolute_y;
                }
                let width = width_of(&chunk.text, chunk.style.font_px, advance);
                let run_y = line_top + (line_font_px - chunk.style.font_px);
                let mut run = run_of(chunk, cursor, run_y, true);
                run.width = width;
                runs.push(run);
                cursor += width;
            }
        }
        top = line_top + line_pitch(ctx, line, pitch);
    }
    runs
}

/// Resolve a run's colour index to RGB through the picture's palette.
///
/// Kept out of [layout] so the layout never needs a palette: the index survives even
/// when SystemDB is not loaded, and the renderer decides what "default" means (white
/// here, because `150` text pictures carry colour in the picture tone instead).
#[must_use]
pub fn rgb(ctx: &Ctx<'_>, colour: Option<i32>) -> Option<[u8; 3]> {
    colour.and_then(|index| ctx.colours.colour(index))
}

/// One piece of one line, before placement.
#[derive(Clone, Debug)]
struct Chunk {
    text: String,
    style: Style,
    absolute_x: Option<f32>,
    absolute_y: Option<f32>,
}

/// One output line: its chunks, the width of the whole line, and where `<R>` cut it.
#[derive(Clone, Debug, Default)]
struct Line {
    chunks: Vec<Chunk>,
    /// Index of the first chunk that `<R>` moved to the right edge.
    tail_from: Option<usize>,
    width: f32,
    /// `\space[n]` active when this line ended, if the author set one. `None` uses the
    /// HUD's default 1.3 em pitch; `Some(gap)` means the retail "font size + line gap"
    /// pitch, which is how the save-slot names ask for a tight two-line block
    /// (`\space[0]` -> exactly one em between baselines).
    gap: Option<f32>,
}

/// Turns a markup string into [Line]s.
struct Builder<'a, 'b> {
    ctx: &'a Ctx<'b>,
    advance: Advance<'a>,
    pitch: Pitch,
    style: Style,
    /// Text accumulated since the last style change or line end.
    buf: String,
    /// `\ax[n]` / `\ay[n]` position the next visible run inside the picture.
    /// They are one-shot pen moves and do not survive the newline that closes
    /// the line carrying them.
    pending_absolute_x: Option<f32>,
    pending_absolute_y: Option<f32>,
    lines: Vec<Line>,
    /// The line being built; taken when the line ends.
    line: Line,
    /// Line gap set by `\space[n]`; carried into every line that ends after it.
    line_gap: Option<f32>,
    depth: u8,
}

impl<'a, 'b> Builder<'a, 'b> {
    fn for_pitch(ctx: &'a Ctx<'b>, advance: Advance<'a>, pitch: Pitch) -> Self {
        Self {
            ctx,
            advance,
            pitch,
            style: Style {
                font_px: ctx.default_font_px.max(MIN_FONT_PX),
                requested_px: ctx.default_font_px.max(MIN_FONT_PX),
                anti_alias: true,
                colour: None,
                outline: false,
            },
            buf: String::new(),
            pending_absolute_x: None,
            pending_absolute_y: None,
            lines: Vec::new(),
            line: Line::default(),
            line_gap: None,
            depth: 0,
        }
    }

    /// Build every line of `raw`.
    fn run(&mut self, raw: &str) {
        // CE270 prefixes the balloon body with `\ax[...]\n` solely to move the pen;
        // the empty line it leaves behind must not consume a row. Strip only leading
        // position-escape + newline pairs, leaving a bare `\ay[...]` attached to the
        // first visible run (the layout honours it as an absolute pen move).
        let raw = if self.pitch == Pitch::Message {
            strip_leading_positioning(raw)
        } else {
            raw
        };
        for token in tokenize(raw) {
            self.token(&token);
        }
        self.end_line();
        // A trailing `\n` closes the last line and leaves an empty one behind. Retail text
        // pictures never draw it (a one-line picture ending in `\n` is 1.3 em tall, not
        // 2.6), so drop it - but keep a lone empty line, which is how `\n` alone means
        // "one blank row".
        if self.lines.len() > 1 && self.lines.last().is_some_and(|line| line.chunks.is_empty()) {
            self.lines.pop();
        }
    }

    fn token(&mut self, token: &TextToken) {
        match token {
            TextToken::Text(text) => self.buf.push_str(text),
            // `\\` is a literal backslash; the tokeniser already made it its own token.
            TextToken::Backslash => self.buf.push('\\'),
            TextToken::Newline => self.end_line(),
            // The tokeniser turns a literal `\space[n]` into this dedicated token, not
            // into [TextToken::Code]. Without this arm the gap stays `None`, so the
            // slot-name block uses the 1.3 em pitch (measured 20.8 px at 16 px instead
            // of the retail 16).
            TextToken::LineGap(gap) => self.line_gap = Some(*gap as f32),
            TextToken::AbsoluteX(x) => {
                self.flush();
                self.pending_absolute_x = Some(*x as f32);
            }
            TextToken::AbsoluteY(y) => {
                self.flush();
                self.pending_absolute_y = Some(*y as f32);
            }
            TextToken::Align(Align::Right) => self.right_align(),
            // `<C>` (centre) and `<L>` (left) are line-start alignment for the message window.
            // Inside a picture box the host already knows where the block goes, and this game
            // only ever pairs them with single-line labels, so they stay no-ops.
            TextToken::Align(_) => {}
            TextToken::Outline(on) => {
                self.flush();
                self.style.outline = *on;
            }
            TextToken::Color(index) => {
                self.flush();
                // The token is the raw `\c[n]` index (u32). The palette is
                // 1-based in the editor but 0-based in the data, so no shift.
                self.style.colour = Some(*index as i32);
            }
            TextToken::FontSize(px) => {
                self.set_font_px(*px as f32);
            }
            // `\A-` switches retail to its non-antialiased raster path, which uses the
            // fixed base face (16 px here). The save-slot names rely on it: their markup
            // starts with \f[0] (Sys8 = 20 px) but the reference screenshot draws them
            // at 16 px. `\A+` goes back to the size the last \f asked for.
            TextToken::AntiAlias(on) => {
                self.flush();
                self.style.anti_alias = *on;
                self.style.font_px = self.effective_font_px();
            }
            TextToken::FontSizeDelta(delta) => {
                let next = self.style.requested_px + *delta as f32;
                self.set_font_px(next);
            }
            TextToken::Var(var) => {
                let text = self.var_text(var);
                self.buf.push_str(&text);
            }
            TextToken::Code { kind, args } => {
                self.code(*kind, args);
            }
            // Ruby, icons, sounds, speed, spacing, absolute positioning: none of them move
            // the glyphs of the runs themselves, and this game barely uses them.
            _ => {}
        }
    }

    /// Apply a new font size, clamping it to something drawable.
    ///
    /// A non-positive size is the game's way of asking for the default: CE132's settings
    /// screen writes `\f[0]` on all 23 row labels, so treating zero as one pixel would
    /// render the whole panel at 1/20 scale. Only positive values are literal sizes.
    fn set_font_px(&mut self, px: f32) {
        self.flush();
        self.style.requested_px = if px.is_finite() && px > 0.0 {
            px.max(MIN_FONT_PX)
        } else {
            self.ctx.default_font_px.max(MIN_FONT_PX)
        };
        self.style.font_px = self.effective_font_px();
    }

    /// The size the current style actually draws at.
    ///
    /// Antialiasing on is the normal path and keeps the requested size. Antialiasing
    /// off selects retail's raster face, which is fixed at [`Ctx::base_font_px`].
    fn effective_font_px(&self) -> f32 {
        if self.style.anti_alias {
            self.style.requested_px
        } else {
            self.ctx.base_font_px.max(MIN_FONT_PX)
        }
    }

    /// A `\code[...]` whose argument did not parse as a plain integer.
    ///
    /// The tokeniser only falls back to [TextToken::Code] when the bracket contains
    /// markup, which is the common case in this game: `\f[\cself[19]]` and
    /// `\f[\cself[17]]` are how every HUD label picks its size. So the arguments here are
    /// markup fragments, not numbers, and they have to go back through the same
    /// evaluator before the kind can be applied.
    fn code(&mut self, kind: CodeKind, args: &[String]) {
        match kind {
            CodeKind::FontSize => {
                if let Some(px) = args.first().and_then(|arg| self.int_raw(arg)) {
                    self.set_font_px(px as f32);
                }
            }
            CodeKind::FontSizeDelta => {
                if let Some(delta) = args.first().and_then(|arg| self.int_raw(arg)) {
                    let next = self.style.requested_px + delta as f32;
                    self.set_font_px(next);
                }
            }
            CodeKind::Color => {
                if let Some(index) = args.first().and_then(|arg| self.int_raw(arg)) {
                    self.flush();
                    self.style.colour = Some(index);
                }
            }
            // `\ax[n]` / `\ay[n]` move the pen of the next visible run to an
            // absolute coordinate inside the picture. CE270's balloon prefix
            // `\ax[...]\n\ay[0]...` depends on this: without the Y reset the
            // newline before it consumes one line pitch and the third body row
            // falls below the 576 px screen.
            CodeKind::AbsoluteX => {
                if let Some(x) = args.first().and_then(|arg| self.int_raw(arg)) {
                    self.flush();
                    self.pending_absolute_x = Some(x as f32);
                }
            }
            CodeKind::AbsoluteY => {
                if let Some(y) = args.first().and_then(|arg| self.int_raw(arg)) {
                    self.flush();
                    self.pending_absolute_y = Some(y as f32);
                }
            }
            // `\space[n]` must be honoured: the save-slot name block writes
            // `\space[0]` before its two lines and the retail pitch is then exactly one
            // em, not the default 1.3 em. Ignoring it puts the second line 10 px too low.
            CodeKind::LineGap => {
                if let Some(gap) = args.first().and_then(|arg| self.int_raw(arg)) {
                    self.line_gap = Some(gap as f32);
                }
            }
            // Every other code is either an inline object (icons, ruby) or a message-window
            // animation knob; neither moves the glyphs of this run.
            _ => {}
        }
    }

    /// Close the pending text into a chunk, if there is any.
    fn flush(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.buf);
        self.line.width += width_of(&text, self.style.font_px, self.advance);
        self.line.chunks.push(Chunk {
            text,
            style: self.style,
            absolute_x: self.pending_absolute_x.take(),
            absolute_y: self.pending_absolute_y.take(),
        });
    }

    /// Finish the current line and start a new one.
    fn end_line(&mut self) {
        self.flush();
        let mut line = std::mem::take(&mut self.line);
        line.gap = self.line_gap;
        self.lines.push(line);
        self.pending_absolute_x = None;
        self.pending_absolute_y = None;
    }

    /// `<R>`: everything after this point hugs the block's right edge.
    ///
    /// Only the first `<R>` on a line counts. A second one would have to right-align an
    /// already right-aligned tail against itself, and the game never writes one.
    fn right_align(&mut self) {
        self.flush();
        if self.line.tail_from.is_none() {
            self.line.tail_from = Some(self.line.chunks.len());
        }
    }

    /// Resolve one variable escape to text.
    fn var_text(&mut self, var: &VarRef) -> String {
        if self.depth >= MAX_ESCAPE_DEPTH {
            return String::new();
        }
        self.depth += 1;
        let text = self.var_text_inner(var);
        self.depth -= 1;
        text
    }

    fn var_text_inner(&mut self, var: &VarRef) -> String {
        match var.bank {
            // Common database (`\cdb`).
            VarBank::VarDb => {
                let [ty, row, column] = self.db_coords(var);
                self.ctx.cells.cdb(ty, row, column).unwrap_or_default()
            }
            // System database (`\sdb`).
            VarBank::SysDb => {
                let [ty, row, column] = self.db_coords(var);
                self.ctx.cells.sdb(ty, row, column).unwrap_or_default()
            }
            VarBank::UserDb => {
                let [ty, row, column] = self.db_coords(var);
                self.ctx.cells.udb(ty, row, column).unwrap_or_default()
            }
            VarBank::Normal => match self.slot(var) {
                Some(index) => self.ctx.vars.num(index).to_string(),
                None => String::new(),
            },
            // Keep the bank in the call: `\s`, `\self` and `\cself` may name different
            // stores. The default [Vars::text_in] still forwards to [Vars::text].
            VarBank::Str | VarBank::SelfVar | VarBank::CommonSelf => match self.slot(var) {
                Some(index) => self.ctx.vars.text_in(var.bank, index),
                None => String::new(),
            },
            // Reserve numbers, XY coordinates and named XY have no picture-side meaning.
            _ => String::new(),
        }
    }

    /// The slot number of an escape, resolving indirection like `\v[\v[12]]`.
    fn slot(&mut self, var: &VarRef) -> Option<usize> {
        match var.slot() {
            Some(slot) => Some(slot as usize),
            None => {
                let first = var.args.first()?;
                let value = self.int(first)?;
                usize::try_from(value).ok()
            }
        }
    }

    /// The three bracket fields of a database escape, missing fields defaulting to 0.
    fn db_coords(&mut self, var: &VarRef) -> [i32; 3] {
        let mut coords = [0_i32; 3];
        for (index, field) in var.args.iter().take(3).enumerate() {
            coords[index] = self.int(field).unwrap_or(0);
        }
        coords
    }

    /// Render a token list back to plain text, resolving the escapes inside it.
    fn display(&mut self, tokens: &[TextToken]) -> String {
        if self.depth >= MAX_ESCAPE_DEPTH {
            return String::new();
        }
        self.depth += 1;
        let mut out = String::new();
        for token in tokens {
            match token {
                TextToken::Text(text) => out.push_str(text),
                TextToken::Backslash => out.push('\\'),
                TextToken::Newline => out.push('\n'),
                TextToken::Var(var) => {
                    let text = self.var_text(var);
                    out.push_str(&text);
                }
                TextToken::Code { args, .. } => {
                    for (index, arg) in args.iter().enumerate() {
                        if index > 0 {
                            out.push(':');
                        }
                        let inner = tokenize(arg);
                        let text = self.display(&inner);
                        out.push_str(&text);
                    }
                }
                _ => {}
            }
        }
        self.depth -= 1;
        out
    }

    /// Evaluate a token list as an integer, if it resolves to one.
    fn int(&mut self, tokens: &[TextToken]) -> Option<i32> {
        let text = self.display(tokens);
        text.trim().parse::<i32>().ok()
    }

    /// Evaluate a markup fragment (a [TextToken::Code] argument) as an integer.
    fn int_raw(&mut self, source: &str) -> Option<i32> {
        let tokens = tokenize(source);
        self.int(&tokens)
    }
}

/// Width of a plain string at `font_px`, through the caller's advance function.
fn width_of(text: &str, font_px: f32, advance: Advance<'_>) -> f32 {
    text.chars()
        .filter(|ch| *ch != '\n')
        .map(|ch| advance(ch, font_px))
        .sum()
}

/// Vertical advance from this line's top edge to the next line's.
///
/// The tallest font on the line sets the pitch, so a `\f[24]` label followed by
/// `\f[12]` body text keeps the same rhythm as the retail HUD instead of stacking
/// two different baselines. An empty line still occupies one default pitch, which is
/// what `\n`-only text pictures rely on.
fn line_font_px(ctx: &Ctx<'_>, line: &Line) -> f32 {
    let font_px = line
        .chunks
        .iter()
        .map(|chunk| chunk.style.font_px)
        .fold(0.0_f32, f32::max);
    if font_px > 0.0 {
        font_px
    } else {
        ctx.default_font_px.max(MIN_FONT_PX)
    }
}

fn line_pitch(ctx: &Ctx<'_>, line: &Line, pitch: Pitch) -> f32 {
    let font_px = line_font_px(ctx, line);
    if pitch == Pitch::Message {
        return crate::message::line_height(font_px);
    }
    // `\space[n]` is the author's explicit line gap; retail then advances by exactly
    // font + gap. Without it the HUD labels use the default 1.3 em approximation.
    match line.gap {
        Some(gap) => font_px + gap.max(0.0),
        None => font_px * DEFAULT_LINE_PITCH_RATIO,
    }
}

/// Removes a leading run of `\ax[...]\n` / `\ay[...]\n` positioning preambles.
///
/// These escapes move the pen and are normally written as their own line, so the
/// newline after them would otherwise add an empty row. Only escapes that end in a
/// newline are removed; a bare `\ay[0]` stays attached to the visible text and the
/// layout's absolute-position handling applies it.
fn strip_leading_positioning(mut raw: &str) -> &str {
    loop {
        let rest = raw
            .strip_prefix("\\ax[")
            .or_else(|| raw.strip_prefix("\\ay["));
        let Some(rest) = rest else { return raw };
        let Some(end) = rest.find(']') else {
            return raw;
        };
        let tail = &rest[end + 1..];
        let Some(after) = tail.strip_prefix('\n').or_else(|| tail.strip_prefix("\\n")) else {
            return raw;
        };
        raw = after;
    }
}

/// Top-left corner of a block of `(w, h)` whose anchor sits on `(x, y)`.
///
/// The atlas sprite pass uses this for a text picture that is a strip of inline
/// images: the strip is a block like a text block, so the same anchor moves it.
#[must_use]
pub fn anchor_origin(anchor: u8, x: f32, y: f32, w: f32, h: f32) -> (f32, f32) {
    match anchor {
        1 => (x - w * 0.5, y - h * 0.5),
        2 => (x, y - h),
        3 => (x - w, y),
        4 => (x - w, y - h),
        // Internal spelling used by Game::text_quads: the 150 0x3000 text
        // blocks centre horizontally on x but keep y as their top edge.
        0x83 => (x - w * 0.5, y),
        // 0 is top-left, and so is every code this game never writes (5, 6, 7 are
        // reserved by the editor).
        _ => (x, y),
    }
}

/// Turn a placed chunk into a [Run].
fn run_of(chunk: &Chunk, x: f32, y: f32, align_right: bool) -> Run {
    Run {
        text: chunk.text.clone(),
        x,
        y,
        font_px: chunk.style.font_px,
        colour: chunk.style.colour,
        outline: chunk.style.outline,
        align_right,
        width: 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoVars;
    impl Vars for NoVars {
        fn num(&self, _index: usize) -> i32 {
            0
        }
        fn text(&self, _index: usize) -> String {
            String::new()
        }
    }

    struct FakeVars {
        nums: Vec<i32>,
        texts: Vec<&'static str>,
    }
    impl Vars for FakeVars {
        fn num(&self, index: usize) -> i32 {
            self.nums.get(index).copied().unwrap_or(0)
        }
        fn text(&self, index: usize) -> String {
            self.texts.get(index).copied().unwrap_or("").to_string()
        }
    }

    /// Proves every string escape carries its own bank into [Vars::text_in].
    struct BankVars;
    impl Vars for BankVars {
        fn num(&self, _index: usize) -> i32 {
            0
        }
        fn text(&self, index: usize) -> String {
            format!("legacy{index}")
        }
        fn text_in(&self, bank: VarBank, index: usize) -> String {
            match bank {
                VarBank::Str => format!("str{index}"),
                VarBank::SelfVar => format!("self{index}"),
                VarBank::CommonSelf => format!("cself{index}"),
                _ => self.text(index),
            }
        }
    }

    /// Implements only the old [Vars::text] method, so the new bank-aware default is used.
    struct LegacyVars;
    impl Vars for LegacyVars {
        fn num(&self, _index: usize) -> i32 {
            0
        }
        fn text(&self, index: usize) -> String {
            format!("legacy{index}")
        }
    }

    struct NoCells;
    impl Cells for NoCells {
        fn cdb(&self, _ty: i32, _row: i32, _column: i32) -> Option<String> {
            None
        }
        fn udb(&self, _ty: i32, _row: i32, _column: i32) -> Option<String> {
            None
        }
    }

    /// One row of each database, keyed the way `\cdb[0:12:1]` writes it.
    struct FakeCells;
    impl Cells for FakeCells {
        fn cdb(&self, ty: i32, row: i32, column: i32) -> Option<String> {
            match (ty, row, column) {
                (0, 12, 0) => Some("Lv".to_string()),
                (0, 12, 1) => Some("3".to_string()),
                _ => None,
            }
        }
        fn udb(&self, ty: i32, row: i32, column: i32) -> Option<String> {
            match (ty, row, column) {
                (0, 4, 2) => Some("ゆう".to_string()),
                _ => None,
            }
        }
        fn sdb(&self, ty: i32, row: i32, column: i32) -> Option<String> {
            match (ty, row, column) {
                (1, 2, 3) => Some("SysVal".to_string()),
                _ => None,
            }
        }
    }

    struct NoColours;
    impl Colours for NoColours {
        fn colour(&self, _index: i32) -> Option<[u8; 3]> {
            None
        }
    }

    struct FakeColours;
    impl Colours for FakeColours {
        fn colour(&self, index: i32) -> Option<[u8; 3]> {
            match index {
                0 => Some([255, 255, 255]),
                1 => Some([255, 0, 0]),
                _ => None,
            }
        }
    }

    static NO_VARS: NoVars = NoVars;
    static NO_CELLS: NoCells = NoCells;
    static NO_COLOURS: NoColours = NoColours;

    /// A context with no variables, no database and no palette; 20 px default font.
    fn bare() -> Ctx<'static> {
        Ctx {
            vars: &NO_VARS,
            cells: &NO_CELLS,
            colours: &NO_COLOURS,
            default_font_px: 20.0,
            base_font_px: 20.0,
        }
    }

    fn approx(actual: f32, expected: f32) -> bool {
        (actual - expected).abs() < 0.01
    }

    #[test]
    fn measure_is_five_half_ems() {
        // Five half-width glyphs at 24 px. The retail engine measures 56.31 px because it
        // uses the real font; see measure_with_digit_advances_is_proportional.
        assert!(approx(measure("18:30", 24.0), 60.0));
    }

    #[test]
    fn measure_of_full_width_glyphs_is_one_em_each() {
        assert!(approx(measure("周三", 18.0), 36.0));
    }

    #[test]
    fn measure_skips_newlines() {
        assert!(approx(measure("AB\nCD", 20.0), 40.0));
    }

    #[test]
    fn measure_with_digit_advances_is_proportional() {
        // Lolita.ttf advances, measured with fontTools (upm 2048): 2=0.4990, 1=0.4595,
        // :=0.2993, 4=0.4888, 0=0.5996. The retail screenshot agrees to within a pixel;
        // the half-em rule in choice::advance_at does not.
        let advance = |ch: char, px: f32| {
            let em = match ch {
                '2' => 0.4990,
                '1' => 0.4595,
                ':' => 0.2993,
                '4' => 0.4888,
                '0' => 0.5996,
                _ => 0.5,
            };
            px * em
        };
        assert!(approx(measure_with("21:40", 24.0, &advance), 56.31));
    }

    #[test]
    fn anchor_top_left_is_the_origin() {
        let runs = layout("AB", 10.0, 12.0, 0, &bare());
        assert_eq!(runs.len(), 1);
        assert!(approx(runs[0].x, 10.0));
        assert!(approx(runs[0].y, 12.0));
    }

    #[test]
    fn anchor_top_right_ends_the_block_on_x() {
        // "AB" at the default 20 px is 20 px wide, so the block starts on 100 - 20.
        let runs = layout("AB", 100.0, 0.0, 3, &bare());
        assert!(approx(runs[0].x, 80.0));
        assert!(approx(runs[0].y, 0.0));
    }

    #[test]
    fn anchor_centre_centres_both_axes() {
        // 20 px wide, one 26 px line (20 x 1.3).
        let runs = layout("AB", 100.0, 100.0, 1, &bare());
        assert!(approx(runs[0].x, 90.0));
        assert!(approx(runs[0].y, 87.0));
    }

    #[test]
    fn anchor_bottom_left_lifts_the_block() {
        let runs = layout("AB", 100.0, 100.0, 2, &bare());
        assert!(approx(runs[0].x, 100.0));
        assert!(approx(runs[0].y, 74.0));
    }

    #[test]
    fn anchor_bottom_right_moves_both_edges() {
        let runs = layout("AB", 100.0, 100.0, 4, &bare());
        assert!(approx(runs[0].x, 80.0));
        assert!(approx(runs[0].y, 74.0));
    }

    #[test]
    fn unknown_anchor_falls_back_to_top_left() {
        let runs = layout("AB", 100.0, 100.0, 5, &bare());
        assert!(approx(runs[0].x, 100.0));
        assert!(approx(runs[0].y, 100.0));
    }

    #[test]
    fn run_width_matches_the_measured_advance() {
        let runs = layout("AB", 0.0, 0.0, 0, &bare());
        assert_eq!(runs.len(), 1);
        assert!(approx(runs[0].width, 20.0));
        assert!(approx(
            runs[0].width,
            measure(&runs[0].text, runs[0].font_px)
        ));
    }

    #[test]
    fn font_escape_splits_a_line_into_runs() {
        let runs = layout(r"\f[10]A\f[20]B", 0.0, 0.0, 0, &bare());
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].text, "A");
        assert!(approx(runs[0].font_px, 10.0));
        assert_eq!(runs[1].text, "B");
        assert!(approx(runs[1].font_px, 20.0));
        assert!(approx(runs[1].x, 5.0));
    }

    #[test]
    fn zero_font_size_means_the_default_not_the_raster_face() {
        // `\f[0]` is the editor's "default size" spelling. The save-slot data and time
        // rows use it and measure 20 px in the reference screenshot, so a distinct
        // base_font_px (the `A-` raster face) must not leak into this path.
        let ctx = Ctx {
            vars: &NO_VARS,
            cells: &NO_CELLS,
            colours: &NO_COLOURS,
            default_font_px: 20.0,
            base_font_px: 16.0,
        };
        let runs = layout(r"\f[0]A", 0.0, 0.0, 0, &ctx);
        assert!(approx(runs[0].font_px, 20.0));
    }

    #[test]
    fn antialias_off_selects_the_raster_face_and_plus_restores() {
        let ctx = Ctx {
            vars: &NO_VARS,
            cells: &NO_CELLS,
            colours: &NO_COLOURS,
            default_font_px: 20.0,
            base_font_px: 16.0,
        };
        let runs = layout(r"\A-AB\A+C", 0.0, 0.0, 0, &ctx);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].text, "AB");
        assert!(approx(runs[0].font_px, 16.0));
        assert_eq!(runs[1].text, "C");
        assert!(approx(runs[1].font_px, 20.0));
    }

    #[test]
    fn save_slot_name_markup_uses_the_tight_16px_face() {
        // The exact CE94 slot-name markup: \space[0] between two lines, \f[0] (20),
        // then \A- (raster 16). Both lines must measure 16 px and sit 16 px apart.
        let ctx = Ctx {
            vars: &NO_VARS,
            cells: &NO_CELLS,
            colours: &NO_COLOURS,
            default_font_px: 20.0,
            base_font_px: 16.0,
        };
        let runs = layout(
            concat!(r"<R>\space[0]\f[0]\-[1]\E\A- 1", "\n", "早泄 "),
            0.0,
            0.0,
            0,
            &ctx,
        );
        assert_eq!(runs.len(), 2);
        assert!(runs.iter().all(|run| approx(run.font_px, 16.0)));
        assert!(approx(runs[1].y - runs[0].y, 16.0));
    }

    #[test]
    fn mixed_font_sizes_on_one_line_share_the_tallest_baseline() {
        // The HUD status block is `\f[32]1\f[14]天`: retail draws the small run
        // `line_max_font - run_font` lower (FUN_00494480), not at the line top.
        let runs = layout(r"\f[32]1\f[14]天", 0.0, 0.0, 0, &bare());
        assert_eq!(runs.len(), 2);
        assert!(approx(runs[0].font_px, 32.0));
        assert!(approx(runs[1].font_px, 14.0));
        assert!(approx(runs[0].y, 0.0));
        assert!(approx(runs[1].y, 18.0));
    }

    #[test]
    fn colour_escape_is_an_index_not_rgb() {
        let runs = layout(r"\c[2]X", 0.0, 0.0, 0, &bare());
        assert_eq!(runs[0].colour, Some(2));
        // ... and resolving it needs the palette, which has no entry for 2.
        assert_eq!(rgb(&bare(), Some(2)), None);
    }

    #[test]
    fn rgb_resolves_through_the_palette() {
        let colours = FakeColours;
        let ctx = Ctx {
            vars: &NO_VARS,
            cells: &NO_CELLS,
            colours: &colours,
            default_font_px: 20.0,
            base_font_px: 20.0,
        };
        assert_eq!(rgb(&ctx, Some(1)), Some([255, 0, 0]));
        assert_eq!(rgb(&ctx, None), None);
    }

    #[test]
    fn outline_escape_flags_the_run() {
        let runs = layout(r"\EA\NB", 0.0, 0.0, 0, &bare());
        assert_eq!(runs.len(), 2);
        assert!(runs[0].outline);
        assert!(!runs[1].outline);
    }

    #[test]
    fn numeric_variable_is_expanded_in_decimal() {
        let mut nums = vec![0_i32; 8];
        nums[3] = 42;
        let vars = FakeVars {
            nums,
            texts: Vec::new(),
        };
        let ctx = Ctx {
            vars: &vars,
            cells: &NO_CELLS,
            colours: &NO_COLOURS,
            default_font_px: 20.0,
            base_font_px: 20.0,
        };
        let runs = layout(r"\v[3]", 0.0, 0.0, 0, &ctx);
        assert_eq!(runs[0].text, "42");
    }

    #[test]
    fn self_variable_is_expanded() {
        let mut texts = vec![""; 10];
        texts[9] = "周六";
        let vars = FakeVars {
            nums: Vec::new(),
            texts,
        };
        let ctx = Ctx {
            vars: &vars,
            cells: &NO_CELLS,
            colours: &NO_COLOURS,
            default_font_px: 20.0,
            base_font_px: 20.0,
        };
        let runs = layout(r"\cself[9]", 0.0, 0.0, 0, &ctx);
        assert_eq!(runs[0].text, "周六");
    }

    #[test]
    fn string_escapes_keep_their_bank_for_text_in() {
        let vars = BankVars;
        let ctx = Ctx {
            vars: &vars,
            cells: &NO_CELLS,
            colours: &NO_COLOURS,
            default_font_px: 20.0,
            base_font_px: 20.0,
        };
        let runs = layout(r"\s[5]\self[5]\cself[5]", 0.0, 0.0, 0, &ctx);
        assert_eq!(runs[0].text, "str5self5cself5");
    }

    #[test]
    fn text_in_defaults_to_the_legacy_text_method() {
        let vars = LegacyVars;
        let ctx = Ctx {
            vars: &vars,
            cells: &NO_CELLS,
            colours: &NO_COLOURS,
            default_font_px: 20.0,
            base_font_px: 20.0,
        };
        let runs = layout(r"\s[5]\cself[5]", 0.0, 0.0, 0, &ctx);
        assert_eq!(runs[0].text, "legacy5legacy5");
    }

    #[test]
    fn computed_font_size_reads_a_self_variable() {
        // The shape every HUD label uses: \f[\cself[19]], with the size living in a
        // self variable.
        let mut texts = vec![""; 20];
        texts[19] = "24";
        let vars = FakeVars {
            nums: Vec::new(),
            texts,
        };
        let ctx = Ctx {
            vars: &vars,
            cells: &NO_CELLS,
            colours: &NO_COLOURS,
            default_font_px: 20.0,
            base_font_px: 20.0,
        };
        let runs = layout(r"\f[\cself[19]]21:40", 0.0, 0.0, 0, &ctx);
        assert_eq!(runs.len(), 1);
        assert!(approx(runs[0].font_px, 24.0));
        assert!(approx(runs[0].x, 0.0));
    }

    #[test]
    fn database_cells_are_expanded() {
        let cells = FakeCells;
        let ctx = Ctx {
            vars: &NO_VARS,
            cells: &cells,
            colours: &NO_COLOURS,
            default_font_px: 20.0,
            base_font_px: 20.0,
        };
        let runs = layout(r"\cdb[0:12:0]\cdb[0:12:1]", 0.0, 0.0, 0, &ctx);
        assert_eq!(runs[0].text, "Lv3");
        let runs = layout(r"\udb[0:4:2]", 0.0, 0.0, 0, &ctx);
        assert_eq!(runs[0].text, "ゆう");
        let runs = layout(r"\sdb[1:2:3]", 0.0, 0.0, 0, &ctx);
        assert_eq!(runs[0].text, "SysVal");
    }

    #[test]
    fn sdb_cell_calls_sdb_rather_than_cdb() {
        struct MockCells;
        impl Cells for MockCells {
            fn cdb(&self, _ty: i32, _row: i32, _column: i32) -> Option<String> {
                Some("from_cdb".to_string())
            }
            fn udb(&self, _ty: i32, _row: i32, _column: i32) -> Option<String> {
                None
            }
            fn sdb(&self, ty: i32, row: i32, column: i32) -> Option<String> {
                if (ty, row, column) == (1, 2, 3) {
                    Some("from_sdb".to_string())
                } else {
                    None
                }
            }
        }
        let cells = MockCells;
        let ctx = Ctx {
            vars: &NO_VARS,
            cells: &cells,
            colours: &NO_COLOURS,
            default_font_px: 20.0,
            base_font_px: 20.0,
        };
        let runs = layout(r"\sdb[1:2:3]", 0.0, 0.0, 0, &ctx);
        assert_eq!(runs[0].text, "from_sdb");
    }

    #[test]
    fn missing_database_cell_is_empty() {
        let runs = layout(r"\cdb[0:1:1]X", 0.0, 0.0, 0, &bare());
        assert_eq!(runs[0].text, "X");
    }

    #[test]
    fn right_align_hugs_the_block_right_edge() {
        // "AB" (20 px) then a 10 px "C" pushed to the block's right edge: the block is
        // 25 px wide, so C starts on 20, not on 20-and-a-bit past it.
        let runs = layout(r"\f[20]AB<R>\f[10]C", 0.0, 0.0, 0, &bare());
        assert_eq!(runs.len(), 2);
        assert!(approx(runs[0].x, 0.0));
        assert!(!runs[0].align_right);
        assert!(approx(runs[1].x, 20.0));
        assert!(runs[1].align_right);
    }

    #[test]
    fn newline_advances_by_one_pitch() {
        let runs = layout(concat!(r"\f[20]A", "\n", "B"), 0.0, 0.0, 0, &bare());
        assert_eq!(runs.len(), 2);
        assert!(approx(runs[0].y, 0.0));
        assert!(approx(runs[1].y, 26.0));
    }

    #[test]
    fn trailing_newline_does_not_add_a_line() {
        let runs = layout("AB\n", 0.0, 0.0, 0, &bare());
        assert_eq!(runs.len(), 1);
    }

    #[test]
    fn block_size_is_the_widest_line_by_the_pitch() {
        let (w, h) = block_size("AB\nABCDE", &bare());
        assert!(approx(w, 50.0));
        assert!(approx(h, 52.0));
    }

    #[test]
    fn literal_backslash_is_preserved() {
        let runs = layout(r"A\\B", 0.0, 0.0, 0, &bare());
        assert_eq!(runs[0].text, r"A\B");
    }

    #[test]
    fn absolute_position_escape_moves_the_next_run() {
        let runs = layout(r"\ax[100]\ay[50]A", 0.0, 0.0, 0, &bare());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "A");
        assert!(approx(runs[0].x, 100.0));
        assert!(approx(runs[0].y, 50.0));
    }

    #[test]
    fn balloon_absolute_y_does_not_leave_a_blank_row_pitch() {
        // CE270 writes `\ax[...]\n\ay[0]body`. The ax run is empty, so it must
        // not move the following body; ay resets the body to the picture's text
        // origin and the blank line before it must not add another pitch. The
        // third body row must still start at the normal second pitch from that
        // origin instead of falling below the 576 px screen.
        let runs = layout(
            concat!(r"\ax[1112]", "\n", r"\ay[0]A", "\n", "B", "\n", "C"),
            238.0,
            512.0,
            0,
            &bare(),
        );
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[0].text, "A");
        assert_eq!(runs[1].text, "B");
        assert_eq!(runs[2].text, "C");
        assert!(approx(runs[0].x, 238.0));
        assert!(approx(runs[0].y, 512.0));
        assert!(approx(runs[1].x, 238.0));
        assert!(approx(runs[1].y, 538.0));
        assert!(approx(runs[2].x, 238.0));
        assert!(approx(runs[2].y, 564.0));
    }

    #[test]
    fn an_image_only_text_picture_produces_no_glyphs() {
        let raw = r"\c[9]\img[Picture\box01.png]\img[Picture\box02.png]";
        assert!(has_inline_image(raw));
        assert!(is_inline_image_only(raw));
        let runs = layout(raw, 0.0, 0.0, 0, &bare());
        assert!(
            runs.is_empty(),
            "the sprite pass owns this picture: {runs:?}"
        );
    }

    #[test]
    fn a_picture_that_mixes_text_and_images_keeps_its_words() {
        let raw = r"\c[9]\img[Picture\box01.png] 42";
        assert!(has_inline_image(raw));
        assert!(!is_inline_image_only(raw));
        let runs = layout(raw, 0.0, 0.0, 0, &bare());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, " 42");
    }

    #[test]
    fn escaped_backslash_does_not_make_an_image_strip() {
        let raw = r"\\img[Picture\box01.png]";
        assert!(!has_inline_image(raw));
        assert!(!is_inline_image_only(raw));
    }

    /// Reference implementation of `fingerprint` that always tokenizes.
    fn fingerprint_tokenized_ref(raw: &str, ctx: &Ctx<'_>) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        ctx.default_font_px.to_bits().hash(&mut hasher);
        ctx.base_font_px.to_bits().hash(&mut hasher);
        let tokens = tokenize(raw);
        let dynamic = tokens
            .iter()
            .any(|token| matches!(token, TextToken::Var(_) | TextToken::Code { .. }));
        if !dynamic {
            raw.hash(&mut hasher);
            for token in &tokens {
                if let TextToken::Color(index) = token {
                    rgb(ctx, Some(*index as i32)).hash(&mut hasher);
                }
            }
            return hasher.finish();
        }
        let zero = |_ch: char, _px: f32| 0.0_f32;
        let runs = layout_with(raw, 0.0, 0.0, 0, ctx, &zero);
        runs.len().hash(&mut hasher);
        for run in &runs {
            run.text.hash(&mut hasher);
            run.font_px.to_bits().hash(&mut hasher);
            run.colour.hash(&mut hasher);
            run.outline.hash(&mut hasher);
            run.align_right.hash(&mut hasher);
            rgb(ctx, run.colour).hash(&mut hasher);
        }
        hasher.finish()
    }

    #[test]
    fn fingerprint_fast_path_matches_tokenized_and_invalidates_on_palette_and_vars() {
        let colours = FakeColours;
        let mut nums = vec![0_i32; 8];
        nums[3] = 42;
        let mut texts = vec![""; 20];
        texts[19] = "24";
        let vars = FakeVars { nums, texts };
        let ctx = Ctx {
            vars: &vars,
            cells: &NO_CELLS,
            colours: &colours,
            default_font_px: 20.0,
            base_font_px: 16.0,
        };

        let samples = [
            "",
            "21:40",
            "周六",
            "<R>Label\nSecond",
            r"\f[18]73\f[14]日",
            r"\EA\NB",
            r"\A-AB\A+C",
            concat!(r"<R>\space[0]\f[0]\-[1]\E\A- 1", "\n", "测试 "),
            r"\ax[100]\ay[50]A",
            r"\f+[-4]A",
            r"A\\B",
            r"\\v[3]",
            "trailing\\",
            r"\f[01]non_canonical",
            r"\f[-1]negative_u32",
            r"\f[18",
            r"\c[1]Red",
            r"\v[3]",
            r"\f[\cself[19]]21:40",
            r"\\\v[3]",
        ];
        for raw in samples {
            assert_eq!(
                fingerprint(raw, &ctx),
                fingerprint_tokenized_ref(raw, &ctx),
                "fingerprint mismatch for {raw:?}"
            );
        }

        // Static non-colour markup takes the fast path; colour and variable escapes do not.
        assert!(is_static_no_color(r"\f[18]73\f[14]日"));
        assert!(is_static_no_color(concat!(
            r"<R>\space[0]\f[0]\-[1]\E\A- 1",
            "\n",
            "测试 "
        )));
        assert!(!is_static_no_color(r"\c[1]Red"));
        assert!(!is_static_no_color(r"\v[3]"));
        assert!(!is_static_no_color(r"\f[\cself[19]]21:40"));
        assert!(!is_static_no_color(r"\f[01]A"));

        // Palette changes must still invalidate `\c[n]` labels.
        struct AltColours;
        impl Colours for AltColours {
            fn colour(&self, index: i32) -> Option<[u8; 3]> {
                match index {
                    1 => Some([0, 255, 0]),
                    _ => None,
                }
            }
        }
        let alt_colours = AltColours;
        let ctx_alt_palette = Ctx {
            vars: &vars,
            cells: &NO_CELLS,
            colours: &alt_colours,
            default_font_px: 20.0,
            base_font_px: 16.0,
        };
        assert_ne!(
            fingerprint(r"\c[1]Red", &ctx),
            fingerprint(r"\c[1]Red", &ctx_alt_palette)
        );

        // Variable changes must still invalidate `\v[n]` labels.
        let mut nums2 = vec![0_i32; 8];
        nums2[3] = 99;
        let vars2 = FakeVars {
            nums: nums2,
            texts: vec![""; 20],
        };
        let ctx_alt_vars = Ctx {
            vars: &vars2,
            cells: &NO_CELLS,
            colours: &colours,
            default_font_px: 20.0,
            base_font_px: 16.0,
        };
        assert_ne!(
            fingerprint(r"\v[3]", &ctx),
            fingerprint(r"\v[3]", &ctx_alt_vars)
        );
    }
}
