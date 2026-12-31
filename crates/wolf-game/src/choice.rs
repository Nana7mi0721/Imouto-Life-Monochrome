//! The runtime choice panel: WOLF draws opcode `102`'s options itself.
//!
//! A WOLF script never draws its own menu frame for a choice prompt. `102` hands the
//! option strings to the engine, and the engine moves the cursor, paints the window
//! skin and returns a 0-based index. Keeping that split is what makes a script written
//! for the engine work here unchanged: the measured title event draws only its
//! background (one `150` command) and then parks on a `102` with three options, so
//! without a runtime panel the port shows a title screen with no menu at all.
//!
//! Geometry is measured, not guessed. The engine's own panel code is
//! `FUN_004c3d20` (size), `FUN_004c3fa0` (anchor), `FUN_004c40f0` (frame and cursor)
//! and `FUN_004c35c0` (row picking); the numbers below come from those functions and
//! from two retail 1024x576 screenshots (docs/re/SCREENSHOT_METRICS.md). The frame is
//! `SystemFile/WindowBase.png`, the grey skin the game's SysDatabase
//! "ウィンドウ画像 / ×選択肢ウィンドウ画像" row names (see [`crate::window`]), and the
//! selected row sits in `SystemFile/CursorBase.png`, the engine's 12x12 cursor box.

use std::borrow::Cow;

use crate::assets::Assets;
use crate::atlas::{Atlas, AtlasPacker, PagedSpriteQuad, SpriteQuad, TextQuad};
use crate::picture::{SCREEN_H, SCREEN_W};
use crate::window::{self, WindowPiece};

/// Game.dat u8[12]: the choice window's line spacing, 14 in this game.
pub const CHOICE_LINE_SPACING: f32 = 14.0;
/// The game's base font size, Game.dat u8[0].
///
/// The original scales a line-spacing setting by min(base, 32) / 32 before adding it
/// to the row's own font size (docs/re/TEXT_METRICS.md section 1), so 14 px of choice
/// spacing becomes trunc(14 * 16 / 32) = 7 px of extra row pitch at the shipped base
/// size - which is exactly the 27 px row pitch the retail panels measure.
pub const BASE_FONT_PX: f32 = 16.0;
/// Inset of the option text from the panel's left edge, in logical pixels.
///
/// FUN_004c3fa0:25-28 puts the text origin at 2 + (base << 2) / 10 inside the window
/// (8 px at base 16), and both retail screenshots measure 8 px from the window's border
/// to the first glyph's ink. The same inset is used on the right, so the panel is the
/// widest option plus twice this value.
pub const TEXT_INSET: f32 = 8.0;
/// Minimum touch width of an ordinary choice panel, in logical pixels.
pub const MIN_PANEL_WIDTH: f32 = 240.0;
/// Extra horizontal advance factor for wide glyphs in bold (weight 700) choice rows.
///
/// System CJK fonts on mobile/OHOS can render bold glyphs slightly wider than 1.0 em;
/// without this allowance `glyphon`'s `WordOrGlyph` layout wraps the trailing character
/// onto a second line where the next row clips it.
const BOLD_WIDE_WIDTH_FACTOR: f32 = 1.12;
/// Distance from the panel's top edge to the first option row.
///
/// The retail panels put the first row's ink 9 px below the border and the glyph's own
/// top bearing is 3 px, so the row starts 6 px down. The panel is then exactly
/// ROW_TOP + rows * pitch tall: 114 px for the four-option prompt and 141 px for the
/// five-option one, both within half a pixel of the screenshots.
pub const ROW_TOP: f32 = 6.0;
/// Fallback pixel size for option text, used by tools and tests that have no VM.
///
/// The live size is Sys8, which common event 48 writes as 20 and which WOLF shares
/// between messages, choices and text pictures (work/yado.txt lines 56-79); the game
/// passes it in through [layout_at_sized] via [crate::game::Game::font_px]. This
/// constant must stay equal to that default, and it is the single source of truth for
/// sizing when no VM exists: the frame is measured with the same advance the glyphs are
/// painted with, so the two can never drift again. They used to: the panel budgeted
/// 16 px per character while the text pass drew 22 px glyphs, so the nine-character
/// opening option 微风吹拂而过的麦田 needed 198 px inside a 144 px content box and
/// wrapped, and its second line was overdrawn by the row below.
pub const TEXT_PX: f32 = 20.0;
/// Asset name of the choice cursor: the small nine-slice box the engine draws behind
/// the selected row (FUN_004c40f0 draws it from the picture table's cursor entries).
pub const CURSOR_SKIN: &str = "SystemFile/CursorBase.png";
/// Frame thickness of the cursor skin, in texels (12x12 skin, one third).
pub const CURSOR_CORNER: u32 = 4;

/// Minimum row pitch in logical pixels when touch mode is active.
pub const TOUCH_LINE_PITCH: f32 = 36.0;
/// Minimum vertical gap between the choice panel and a bottom message window.
pub const BOTTOM_AVOID_MARGIN: f32 = 8.0;

/// Vertical advance of one option row, in pixels.
///
/// The shipped engine computes line pitch as the row's own font size plus
/// trunc(spacing * min(base, 32) / 32); for the choice window that is Sys8 + 7 px, which
/// is the 27 px the retail panels measure at Sys8 = 20.
#[must_use]
pub fn line_pitch(font_px: f32) -> f32 {
    let extra = (CHOICE_LINE_SPACING * BASE_FONT_PX.min(32.0) / 32.0).trunc();
    font_px + extra
}

/// Vertical advance of one option row, raised to [`TOUCH_LINE_PITCH`] when `touch` is true.
#[must_use]
pub fn line_pitch_for(font_px: f32, touch: bool) -> f32 {
    if touch {
        line_pitch(font_px).max(TOUCH_LINE_PITCH)
    } else {
        line_pitch(font_px)
    }
}

/// Where the panel and its option lines sit on the logical screen.
#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceLayout {
    /// Panel rectangle, `[x, y, w, h]` in logical pixels.
    pub rect: [f32; 4],
    /// One rectangle per option, top to bottom.
    pub lines: Vec<[f32; 4]>,
    /// Rectangle of the highlighted option (the cursor row).
    pub cursor: [f32; 4],
    /// Font size the panel was measured at (Sys8). The text pass draws the rows at this
    /// size, so it must travel with the layout instead of falling back to the caller's
    /// default: a setting that changes Sys8 would otherwise measure and paint differently.
    pub font_px: f32,
}

/// Whether a glyph is full width, i.e. one em wide at any size.
///
/// These are the CJK, kana, hangul, full-width form and CJK-symbol planes plus the
/// supplementary ideographic planes. Everything else is treated as half width, which is
/// right for Latin, digits and the ASCII punctuation WOLF menus use.
fn is_wide(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x3FFFD
    )
}

/// Advance width of one character at [`TEXT_PX`], in pixels.
/// Advance of one character at a given font size, in pixels.
///
/// Full-width glyphs (CJK, kana, hangul, full-width forms) take one em; everything
/// else takes half an em. The message window draws at Sys8 rather than [`TEXT_PX`],
/// so the advance has to be a function of the font size, not a constant.
pub fn advance_at(ch: char, font_px: f32) -> f32 {
    if is_wide(ch) {
        font_px
    } else {
        font_px * 0.5
    }
}

/// Width the text pass will need to draw `text` on one line, in pixels.
#[must_use]
pub fn text_width(text: &str) -> f32 {
    text_width_at(text, TEXT_PX)
}

/// Width `text` needs when the text pass draws it at `font_px`, in pixels.
pub fn text_width_at(text: &str, font_px: f32) -> f32 {
    text.chars().map(|ch| advance_at(ch, font_px)).sum()
}

/// Conservative single-line width for bold choice rows (wide glyphs scaled by
/// [`BOLD_WIDE_WIDTH_FACTOR`]; half-width ASCII keeps exact `0.5 * font_px`).
fn choice_text_width_at(text: &str, font_px: f32) -> f32 {
    text.chars()
        .map(|ch| {
            let base = advance_at(ch, font_px);
            if is_wide(ch) {
                base * BOLD_WIDE_WIDTH_FACTOR
            } else {
                base
            }
        })
        .sum()
}

/// Panel size in logical pixels, rounded so every row lands on a whole pixel.
///
/// The width is the widest option measured at the size the text pass actually draws
/// (with bold expansion for wide glyphs), plus the frame padding, clamped to
/// [`SCREEN_W`]. A flat per-character estimate is what broke CJK: a full-width glyph
/// is one em, not half of one.
fn size(options: &[String], font_px: f32) -> (f32, f32) {
    size_for(options, font_px, false)
}

fn size_for(options: &[String], font_px: f32, touch: bool) -> (f32, f32) {
    // Measure the label that is actually drawn, not the raw option key: the title
    // menu passes `menu1`/`menu2`/`menu3` but paints the localised labels, so sizing
    // the raw keys clipped them. `option_label` is the identity for every other prompt.
    let widest = options
        .iter()
        .map(|option| choice_text_width_at(option_label(option).as_ref(), font_px))
        .fold(0.0_f32, f32::max);
    let mut width = widest + TEXT_INSET * 2.0 + 4.0;
    // Short confirmations ("是"/"否") were only 30-40 px wide in the retail
    // geometry, which is a hard target on a phone. Keep the script's own long
    // labels untouched but give every ordinary prompt a comfortable touch width.
    if !is_title_image_menu(options) {
        width = width.max(MIN_PANEL_WIDTH);
    }
    width = width.min(SCREEN_W as f32);
    let rows = options.len().max(1) as f32;
    (
        width.round(),
        (ROW_TOP + rows * line_pitch_for(font_px, touch)).round(),
    )
}

/// Builds rows and cursor rectangle for a panel whose top-left corner is `(x, y)`.
fn build(options: &[String], cursor: usize, x: f32, y: f32, font_px: f32) -> ChoiceLayout {
    build_for(options, cursor, x, y, font_px, false)
}

fn build_for(
    options: &[String],
    cursor: usize,
    x: f32,
    y: f32,
    font_px: f32,
    touch: bool,
) -> ChoiceLayout {
    let (width, height) = size_for(options, font_px, touch);
    let rect = [x, y, width, height];
    let pitch = line_pitch_for(font_px, touch);
    let mut lines = Vec::with_capacity(options.len());
    for (index, _) in options.iter().enumerate() {
        lines.push([
            rect[0] + TEXT_INSET,
            rect[1] + ROW_TOP + index as f32 * pitch,
            rect[2] - TEXT_INSET * 2.0,
            pitch,
        ]);
    }
    // The cursor is not the text row: it is the engine's own box, drawn 6 px inside the
    // window frame. Sized to enclose the font ink cleanly with 2 px margins top and bottom
    // ((pitch + 1.0).max(font_px + 4.0) = 28 px at pitch 27), completely enclosing
    // text options without clipping descenders or ascenders.
    let row = lines
        .get(cursor)
        .copied()
        .or_else(|| lines.first().copied());
    let cursor_h = (pitch + 1.0).max(font_px + 4.0);
    let cursor_rect = match row {
        Some(row) => [
            rect[0] + ROW_TOP,
            row[1] - 2.0,
            rect[2] - ROW_TOP * 2.0,
            cursor_h,
        ],
        None => [rect[0], rect[1], rect[2], pitch],
    };
    ChoiceLayout {
        rect,
        lines,
        cursor: cursor_rect,
        font_px,
    }
}

/// Lays out a choice panel for `options` with `cursor` highlighted, centred on the
/// logical screen.
///
/// This is the layout for a host with no engine anchor (tests, offline tools). The
/// game itself goes through [`layout_at`] with the script's own system variables,
/// because the original engine never centres a choice window on its own.
#[must_use]
pub fn layout(options: &[String], cursor: usize) -> ChoiceLayout {
    let (width, height) = size(options, TEXT_PX);
    let x = ((SCREEN_W as f32) - width) / 2.0;
    let y = ((SCREEN_H as f32) - height) / 2.0;
    build(options, cursor, x.round(), y.round(), TEXT_PX)
}

/// Lays out an ordinary choice panel at the logical screen centre.
///
/// WOLF scripts pass an anchor in system variables 3 (X) and 4 (Y), but the
/// port uses the centre for every non-title prompt: it is the predictable,
/// thumb-reachable position on a phone and keeps the panel's horizontal axis on
/// the window's axis even when a save restores the anchor as zero. The title menu
/// keeps its own fixed image-button layout. `x`/`y` remain part of the signature
/// so callers and the engine trace keep the script's anchor for diagnostics.
#[must_use]
pub fn layout_at(options: &[String], cursor: usize, x: i32, y: i32) -> Option<ChoiceLayout> {
    layout_at_sized(options, cursor, x, y, TEXT_PX)
}

/// layout_at with the engine's live font size (Sys8) instead of the fallback.
#[must_use]
pub fn layout_at_sized(
    options: &[String],
    cursor: usize,
    x: i32,
    y: i32,
    font_px: f32,
) -> Option<ChoiceLayout> {
    layout_at_sized_touch(options, cursor, x, y, font_px, false, None)
}

/// `layout_at_sized` with optional touch-mode row pitch and bottom-window avoidance.
#[must_use]
pub fn layout_at_sized_touch(
    options: &[String],
    cursor: usize,
    x: i32,
    y: i32,
    font_px: f32,
    touch: bool,
    bottom_limit_y: Option<f32>,
) -> Option<ChoiceLayout> {
    if options.is_empty() {
        return None;
    }
    // The original title menu is real image buttons painted by event 43; the port must
    // not paint an inferred text panel over them, but it still needs the fixed hit rows.
    if is_title_image_menu(options) {
        return Some(title_image_layout(cursor, options.len()));
    }
    let (width, height) = size_for(options, font_px, touch);
    let _ = (x, y);
    let cx = ((SCREEN_W as f32) - width) / 2.0;
    let mut cy = ((SCREEN_H as f32) - height) / 2.0;
    if let Some(limit) = bottom_limit_y {
        let max_y = (limit - BOTTOM_AVOID_MARGIN - height).max(8.0);
        cy = cy.min(max_y);
    }
    Some(build_for(
        options,
        cursor,
        cx.round(),
        cy.round(),
        font_px,
        touch,
    ))
}

/// Whether `options` are the internal keys the shipped title event hands to opcode
/// `102` (`menu1`/`menu2`/`menu3`, or `menu1`/`menu2` when the quit row is hidden).
///
/// The original title menu is not a text window at all: three hand-drawn image buttons
/// (`Picture/menu1_a.png` .. `menu3_a.png`) are painted at fixed screen rows by the
/// conditional title event 43; `_a` is the dark selected button, `_b` the lighter
/// unselected one, and system variable 20 picks which `_a` overlay is drawn.
/// Recognising these keys lets the port skip the inferred text panel and let the
/// script's own images be the menu (see [`title_image_layout`] for the hit rows).
#[must_use]
pub fn is_title_image_menu(options: &[String]) -> bool {
    matches!(options.len(), 2 | 3)
        && options
            .iter()
            .enumerate()
            .all(|(index, option)| option == ["menu1", "menu2", "menu3"][index])
}

/// Fixed screen rows of the original title image-button menu.
///
/// CE43 draws `menu1_*`/`menu2_*`/`menu3_*` at x=10, y=400/450/500, each 240x52. These
/// rectangles are used only for the mouse hit test; the visible menu is the script's own
/// pictures, so nothing is painted from this layout.
fn title_image_layout(cursor: usize, rows: usize) -> ChoiceLayout {
    const X: f32 = 10.0;
    const Y: f32 = 400.0;
    const W: f32 = 240.0;
    const H: f32 = 52.0;
    const GAP: f32 = 50.0;
    let mut lines = Vec::with_capacity(rows);
    for index in 0..rows {
        lines.push([X, Y + index as f32 * GAP, W, H]);
    }
    let cursor_rect = lines.get(cursor).copied().unwrap_or(lines[0]);
    ChoiceLayout {
        rect: [X, Y, W, H + rows.saturating_sub(1) as f32 * GAP],
        lines,
        cursor: cursor_rect,
        // This path is only a mouse hit test; nothing is painted from it.
        font_px: TEXT_PX,
    }
}

/// The nine window pieces that paint `layout`'s frame.
#[must_use]
pub fn skin_pieces(layout: &ChoiceLayout, skin_w: u32, skin_h: u32) -> Vec<WindowPiece> {
    window::nine_slice(layout.rect, skin_w, skin_h)
}

/// Human-facing label for a choice option.
///
/// The shipped title event names its three options `menu1`/`menu2`/`menu3`; those are
/// internal keys, and its branch bodies state their meaning (common event 42 pc29/35/43:
/// "はじめから" / "つづきから" / "おわる"). Showing the raw keys on the title menu looked
/// broken, so map just those three keys to localised labels here. Every other prompt keeps
/// its own text untouched, and the underlying option strings (used for branching and for
/// tests) are never rewritten. A lone U+FFFD from the known CE257 tea-price data defect is
/// replaced by a space here, because the font cannot draw it; see [`option_label`].
fn option_label(option: &str) -> Cow<'_, str> {
    match option {
        "menu1" => Cow::Borrowed("开始游戏"),
        "menu2" => Cow::Borrowed("读取存档"),
        "menu3" => Cow::Borrowed("退出游戏"),
        other if other.contains('\u{FFFD}') => {
            // CE257 (the tea-stall prompt) has an odd 0xA1 run in the translated
            // data: strict GBK rejects it and the decoder deliberately keeps one
            // U+FFFD rather than guessing (see m3_string_decode). The glyph pass
            // cannot draw that codepoint, so it showed as a tofu box at the price.
            // Strip it only at the display layer; choice keys and branch values
            // stay byte-for-byte untouched.
            Cow::Owned(other.replace('\u{FFFD}', ""))
        }
        other => Cow::Borrowed(other),
    }
}

/// Builds the panel draw list: window pieces, then the cursor box, then the rows.
///
/// The engine marks the selected row by drawing its cursor skin over it
/// (FUN_004c40f0), not by prefixing a glyph: the retail panels show a framed box behind
/// the current option and the option text aligned with every other row.
fn draw(
    atlas: &mut Atlas,
    assets: &mut Assets,
    options: &[String],
    cursor: usize,
    layout: &ChoiceLayout,
) -> (Vec<SpriteQuad>, Vec<TextQuad>) {
    draw_for(atlas, assets, options, cursor, layout, false)
}

fn draw_for(
    atlas: &mut Atlas,
    assets: &mut Assets,
    options: &[String],
    cursor: usize,
    layout: &ChoiceLayout,
    touch: bool,
) -> (Vec<SpriteQuad>, Vec<TextQuad>) {
    let (sprites, texts) = draw_for_paged(atlas, assets, options, cursor, layout, touch);
    (sprites.into_iter().map(|entry| entry.quad).collect(), texts)
}

fn draw_for_paged<P: AtlasPacker>(
    atlas: &mut P,
    assets: &mut Assets,
    options: &[String],
    cursor: usize,
    layout: &ChoiceLayout,
    touch: bool,
) -> (Vec<PagedSpriteQuad>, Vec<TextQuad>) {
    let mut sprites = Vec::new();
    if let Some(skin) = atlas.add_asset_slot(assets, window::SKIN) {
        for piece in skin_pieces(layout, skin.rect.w, skin.rect.h) {
            sprites.push(PagedSpriteQuad {
                page: skin.page,
                page_size: skin.page_size,
                quad: SpriteQuad {
                    number: window::PANEL_PICTURE,
                    rect: piece.rect,
                    uv: skin
                        .rect
                        .sub_uv(skin.page_size[0], skin.page_size[1], piece.src),
                    alpha: 1.0,
                    tint: [1.0, 1.0, 1.0],
                    blend: 0,
                },
            });
        }
    }
    // The cursor box: the same nine-slice routine as the window, over the cursor's own
    // 12x12 skin, one row tall and 6 px in from each side.
    if cursor < options.len() {
        if let Some(skin) = atlas.add_asset_slot(assets, CURSOR_SKIN) {
            for piece in
                window::nine_slice_cornered(layout.cursor, skin.rect.w, skin.rect.h, CURSOR_CORNER)
            {
                sprites.push(PagedSpriteQuad {
                    page: skin.page,
                    page_size: skin.page_size,
                    quad: SpriteQuad {
                        number: window::PANEL_PICTURE,
                        rect: piece.rect,
                        uv: skin
                            .rect
                            .sub_uv(skin.page_size[0], skin.page_size[1], piece.src),
                        alpha: 1.0,
                        tint: [1.0, 1.0, 1.0],
                        blend: 0,
                    },
                });
            }
        }
    }
    let mut texts = Vec::with_capacity(options.len());
    for (index, option) in options.iter().enumerate() {
        let mut rect = layout.lines[index];
        if touch {
            rect[1] += ((rect[3] - layout.font_px) / 2.0).max(0.0);
        }
        // Grant the right inset margin inside the 3 px window frame as extra wrap
        // slack so bold glyphs never drop their last character onto a second line.
        let panel_inner_right =
            (layout.rect[0] + layout.rect[2] - window::CORNER as f32).min(SCREEN_W as f32);
        let extra = (TEXT_INSET - window::CORNER as f32).max(0.0);
        let right = (rect[0] + rect[2] + extra).min(panel_inner_right);
        rect[2] = (right - rect[0]).max(rect[2]);
        texts.push(TextQuad {
            number: window::PANEL_PICTURE,
            text: option_label(option).into_owned(),
            rect,
            alpha: 1.0,
            // The panel was measured at Sys8; paint the row at that same size.
            font_px: layout.font_px,
            colour: [255, 255, 255],
            outline: false,
            weight: 700,
        });
    }
    (sprites, texts)
}

/// Builds the centred panel: window pieces first, then one text row per option.
pub fn overlay(
    atlas: &mut Atlas,
    assets: &mut Assets,
    options: &[String],
    cursor: usize,
) -> (Vec<SpriteQuad>, Vec<TextQuad>) {
    if options.is_empty() || is_title_image_menu(options) {
        return (Vec::new(), Vec::new());
    }
    let panel = layout(options, cursor);
    draw(atlas, assets, options, cursor, &panel)
}

/// Builds the engine-anchored draw list, `None` when the window would be invisible.
///
/// Telling the caller that nothing was painted is better than silently dropping a
/// prompt a player still has to answer.
pub fn overlay_at(
    atlas: &mut Atlas,
    assets: &mut Assets,
    options: &[String],
    cursor: usize,
    x: i32,
    y: i32,
) -> Option<(Vec<SpriteQuad>, Vec<TextQuad>)> {
    if is_title_image_menu(options) {
        return Some((Vec::new(), Vec::new()));
    }
    let panel = layout_at(options, cursor, x, y)?;
    Some(draw(atlas, assets, options, cursor, &panel))
}

/// overlay_at with the engine's live font size (Sys8).
pub fn overlay_at_sized(
    atlas: &mut Atlas,
    assets: &mut Assets,
    options: &[String],
    cursor: usize,
    x: i32,
    y: i32,
    font_px: f32,
) -> Option<(Vec<SpriteQuad>, Vec<TextQuad>)> {
    overlay_at_sized_touch(atlas, assets, options, cursor, x, y, font_px, false, None)
}

/// `overlay_at_sized` with optional touch-mode row pitch and bottom-window avoidance.
#[allow(clippy::too_many_arguments)]
pub fn overlay_at_sized_touch(
    atlas: &mut Atlas,
    assets: &mut Assets,
    options: &[String],
    cursor: usize,
    x: i32,
    y: i32,
    font_px: f32,
    touch: bool,
    bottom_limit_y: Option<f32>,
) -> Option<(Vec<SpriteQuad>, Vec<TextQuad>)> {
    let (sprites, texts) = overlay_at_sized_touch_paged(
        atlas,
        assets,
        options,
        cursor,
        x,
        y,
        font_px,
        touch,
        bottom_limit_y,
    )?;
    Some((sprites.into_iter().map(|entry| entry.quad).collect(), texts))
}

/// [`overlay_at_sized_touch`] returning page-tagged quads for multi-page atlases.
#[allow(clippy::too_many_arguments)]
pub fn overlay_at_sized_touch_paged<P: AtlasPacker>(
    atlas: &mut P,
    assets: &mut Assets,
    options: &[String],
    cursor: usize,
    x: i32,
    y: i32,
    font_px: f32,
    touch: bool,
    bottom_limit_y: Option<f32>,
) -> Option<(Vec<PagedSpriteQuad>, Vec<TextQuad>)> {
    if is_title_image_menu(options) {
        return Some((Vec::new(), Vec::new()));
    }
    let panel = layout_at_sized_touch(options, cursor, x, y, font_px, touch, bottom_limit_y)?;
    Some(draw_for_paged(
        atlas, assets, options, cursor, &panel, touch,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(count: usize) -> Vec<String> {
        (0..count).map(|index| format!("option {index}")).collect()
    }

    #[test]
    fn a_three_option_panel_is_centred_and_stacked() {
        let layout = layout(&options(3), 0);
        assert!((layout.rect[0] + layout.rect[2] / 2.0 - 512.0).abs() <= 1.0);
        assert!((layout.rect[1] + layout.rect[3] / 2.0 - 288.0).abs() <= 1.0);
        assert_eq!(layout.lines.len(), 3);
        assert!(layout.lines[1][1] > layout.lines[0][1]);
        // The cursor box sits on the first row, 6 px inside the frame, with 2 px margin
        // and 28 px tall at pitch 27 to enclose text ink without clipping.
        assert_eq!(layout.cursor[1], layout.lines[0][1] - 2.0);
        assert_eq!(layout.cursor[0], layout.rect[0] + ROW_TOP);
        assert_eq!(layout.cursor[3], 28.0);
    }

    #[test]
    fn a_two_row_title_menu_keeps_the_fixed_image_hit_rows() {
        let title = vec!["menu1".to_owned(), "menu2".to_owned()];
        assert!(is_title_image_menu(&title));
        let layout = layout_at_sized(&title, 1, 512, 1000, TEXT_PX).expect("fixed title hit rows");
        assert_eq!(layout.lines.len(), 2);
        assert_eq!(
            layout.lines,
            [[10.0, 400.0, 240.0, 52.0], [10.0, 450.0, 240.0, 52.0]]
        );
        assert_eq!(layout.rect, [10.0, 400.0, 240.0, 102.0]);
        assert_eq!(layout.cursor, layout.lines[1]);
    }

    #[test]
    fn a_zero_anchor_falls_back_to_the_centred_default() {
        // A save written while a prompt was open can restore Sys3/Sys4 as zero. That
        // used to be accepted as a real position and painted the menu over the top-left
        // HUD (report 1.1); every ordinary prompt now uses this same centred anchor.
        let panel = layout_at_sized(&options(3), 0, 0, 0, 20.0).expect("centred panel");
        assert!((panel.rect[0] + panel.rect[2] / 2.0 - 512.0).abs() <= 1.0);
        assert!((panel.rect[1] + panel.rect[3] / 2.0 - 288.0).abs() <= 1.0);
    }

    #[test]
    fn the_cursor_follows_the_selected_row() {
        let panel = layout(&options(3), 2);
        assert_eq!(panel.cursor[1], panel.lines[2][1] - 2.0);
        // Out-of-range cursors clamp to a real row instead of panicking.
        assert_eq!(layout(&options(3), 99).cursor[1], panel.lines[0][1] - 2.0);
    }

    #[test]
    fn the_panel_geometry_is_the_measured_102_panel() {
        // A four-option prompt of seven full-width characters: the retail 102 panel
        // is 160 px wide, but the Android layout raises every ordinary panel to the
        // 240 px touch minimum. Rows stay 27 px apart and text 8 px inside the frame.
        let rows = vec!["已经这个时间了".to_owned(); 4];
        let panel =
            layout_at_sized(&rows, 0, 400, 200, 20.0).expect("an on-screen anchor yields a panel");
        assert_eq!(panel.rect[2], MIN_PANEL_WIDTH, "panel width");
        assert_eq!(panel.rect[3], ROW_TOP + 4.0 * 27.0, "four rows are 114 px");
        assert_eq!(panel.lines[0][0], panel.rect[0] + TEXT_INSET, "text inset");
        assert_eq!(
            panel.lines[0][2],
            panel.rect[2] - TEXT_INSET * 2.0,
            "row width"
        );
        for index in 1..4 {
            let pitch = panel.lines[index][1] - panel.lines[index - 1][1];
            assert!((pitch - 27.0).abs() < 0.01, "row {index} pitch is {pitch}");
        }
    }

    #[test]
    fn a_cjk_option_is_wide_enough_for_the_text_it_draws() {
        // Regression for the clipped opening prompt: a nine-character CJK option is 9 em
        // wide at the size the glyphs are drawn, and the row has to fit the cursor column
        // plus that text or the renderer wraps it into the row below.
        let option = "微风吹拂而过的麦田".to_owned();
        let panel = layout(std::slice::from_ref(&option), 0);
        let content = panel.lines[0][2];
        assert_eq!(text_width(&option), 9.0 * TEXT_PX);
        assert!(
            content >= text_width(&option),
            "row {content} must fit {} px of text",
            text_width(&option)
        );
        assert!(panel.rect[0] >= 0.0 && panel.rect[0] + panel.rect[2] <= SCREEN_W as f32);
    }

    #[test]
    fn a_long_option_widens_the_panel() {
        let narrow = layout(&["a".to_owned()], 0);
        let wide = layout(&["a".repeat(40)], 0);
        // Short labels stop at the touch minimum; only a label wider than the panel
        // (widest + 8 px inset on each side + 4 px of wrap margin) grows it further.
        assert_eq!(narrow.rect[2], MIN_PANEL_WIDTH);
        assert!(wide.rect[2] > narrow.rect[2]);
        assert_eq!(
            wide.rect[2],
            text_width(&"a".repeat(40)) + TEXT_INSET * 2.0 + 4.0
        );
    }

    #[test]
    fn every_ordinary_anchor_is_centred_on_both_axes() {
        let options = options(3);
        for (x, y) in [(0, 0), (-1000, -1000), (400, 200), (512, 300)] {
            let panel = layout_at_sized(&options, 0, x, y, 20.0).expect("centred panel");
            assert!(
                (panel.rect[0] + panel.rect[2] / 2.0 - 512.0).abs() <= 1.0,
                "anchor ({x},{y}) horizontal centre"
            );
            assert!(
                (panel.rect[1] + panel.rect[3] / 2.0 - 288.0).abs() <= 1.0,
                "anchor ({x},{y}) vertical centre"
            );
        }
    }

    #[test]
    fn an_empty_prompt_draws_nothing() {
        let mut atlas = Atlas::new();
        let mut assets = Assets::new("no-such-root");
        let (sprites, texts) = overlay(&mut atlas, &mut assets, &[], 0);
        assert!(sprites.is_empty() && texts.is_empty());
    }

    #[test]
    fn the_overlay_draws_the_plain_labels_and_no_marker_glyph() {
        let mut atlas = Atlas::new();
        let mut assets = Assets::new("no-such-root");
        // Without the skin assets on disk only the rows come back: the panel degrades
        // to text instead of failing the frame, and the engine's cursor is a skin, so a
        // missing cursor skin costs the box but never the option text.
        let (sprites, texts) = overlay(&mut atlas, &mut assets, &options(2), 1);
        assert!(sprites.is_empty(), "no skin available in a bare root");
        assert_eq!(texts.len(), 2);
        assert_eq!(texts[0].text, "option 0");
        assert_eq!(texts[1].text, "option 1");
    }

    #[test]
    fn the_known_ce257_replacement_character_never_reaches_the_glyph_pass() {
        // CE257's red-tea price contains one lone 0xA1 and the decoder deliberately
        // surfaces it as U+FFFD (m3_string_decode pins that). The font has no glyph
        // for U+FFFD, so the retail tea prompt showed a tofu box between the name and
        // the price. The display label must drop it without touching the key.
        let mut atlas = Atlas::new();
        let mut assets = Assets::new("no-such-root");
        let raw = "红茶　　　\u{FFFD} 2000円".to_owned();
        let (_, texts) = overlay(&mut atlas, &mut assets, std::slice::from_ref(&raw), 0);
        assert_eq!(texts.len(), 1);
        assert!(!texts[0].text.contains('\u{FFFD}'));
        assert_eq!(texts[0].text, "红茶　　　 2000円");
        // The option handed back to the VM must stay exactly as the script wrote it.
        assert_eq!(raw, "红茶　　　\u{FFFD} 2000円");
    }

    #[test]
    fn rows_are_painted_at_the_size_the_panel_was_measured_at() {
        let mut atlas = Atlas::new();
        let mut assets = Assets::new("no-such-root");
        // A live Sys8 other than the default must reach the text pass; passing 0.0 here
        // made the host fall back to its own default while the panel was sized for Sys8.
        let (_, texts) = overlay_at_sized(&mut atlas, &mut assets, &options(2), 0, 400, 200, 33.0)
            .expect("an on-screen anchor yields a panel");
        assert!(texts.iter().all(|text| text.font_px == 33.0));
    }

    #[test]
    fn desktop_pitch_stays_27_touch_pitch_is_36() {
        assert_eq!(line_pitch_for(TEXT_PX, false), 27.0);
        assert_eq!(line_pitch_for(TEXT_PX, true), TOUCH_LINE_PITCH);

        let opts4 = options(4);
        let desktop4 = layout_at_sized_touch(&opts4, 0, 0, 0, TEXT_PX, false, None).unwrap();
        let touch4 = layout_at_sized_touch(&opts4, 0, 0, 0, TEXT_PX, true, None).unwrap();
        assert_eq!(desktop4.rect[3], ROW_TOP + 4.0 * 27.0);
        assert_eq!(touch4.rect[3], ROW_TOP + 4.0 * 36.0);
        assert_eq!(touch4.lines[1][1] - touch4.lines[0][1], 36.0);
        assert_eq!(touch4.lines[0][3], 36.0);
        assert_eq!(touch4.cursor[3], 37.0);

        let opts5 = options(5);
        let desktop5 = layout_at_sized_touch(&opts5, 0, 0, 0, TEXT_PX, false, None).unwrap();
        let touch5 = layout_at_sized_touch(&opts5, 0, 0, 0, TEXT_PX, true, None).unwrap();
        assert_eq!(desktop5.rect[3], ROW_TOP + 5.0 * 27.0);
        assert_eq!(touch5.rect[3], ROW_TOP + 5.0 * 36.0);

        let mut atlas = Atlas::new();
        let mut assets = Assets::new("no-such-root");
        let (_, texts) = overlay_at_sized_touch(
            &mut atlas,
            &mut assets,
            &opts4,
            0,
            0,
            0,
            TEXT_PX,
            true,
            None,
        )
        .expect("touch overlay");
        assert_eq!(texts[0].rect[1], touch4.lines[0][1] + (36.0 - 20.0) / 2.0);
    }

    #[test]
    fn touch_choice_clamps_above_bottom_message_window() {
        let opts5 = options(5);
        let panel = layout_at_sized_touch(&opts5, 0, 0, 0, TEXT_PX, true, Some(430.0))
            .expect("clamped 5-option touch panel");
        assert!(panel.rect[1] >= 8.0);
        assert!(panel.rect[1] + panel.rect[3] <= 430.0 - BOTTOM_AVOID_MARGIN);

        let opts8 = options(8);
        let tight = layout_at_sized_touch(&opts8, 0, 0, 0, TEXT_PX, true, Some(430.0))
            .expect("clamped 8-option touch panel");
        assert!(tight.rect[1] >= 8.0);
        assert!(tight.rect[1] + tight.rect[3] <= 422.0);

        let extreme = layout_at_sized_touch(&opts8, 0, 0, 0, TEXT_PX, true, Some(100.0))
            .expect("clamped extreme touch panel");
        assert_eq!(extreme.rect[1], 8.0);
    }

    #[test]
    fn title_image_menu_ignores_touch_pitch() {
        let title = vec!["menu1".to_owned(), "menu2".to_owned(), "menu3".to_owned()];
        let desktop = layout_at_sized_touch(&title, 1, 512, 1000, TEXT_PX, false, None).unwrap();
        let touch =
            layout_at_sized_touch(&title, 1, 512, 1000, TEXT_PX, true, Some(430.0)).unwrap();
        assert_eq!(desktop, touch);
        assert_eq!(
            touch.lines,
            [
                [10.0, 400.0, 240.0, 52.0],
                [10.0, 450.0, 240.0, 52.0],
                [10.0, 500.0, 240.0, 52.0],
            ]
        );
    }

    #[test]
    fn twelve_char_bold_cjk_choice_fits_without_wrapping_in_normal_and_touch() {
        let opts = vec![
            "看起来还有很长的路要走啊".to_owned(),
            "是山顶！".to_owned(),
            "继续前进".to_owned(),
            "先休息一下".to_owned(),
        ];
        assert_eq!(text_width(&opts[0]), 12.0 * TEXT_PX);
        let raw_panel_w = text_width(&opts[0]) + TEXT_INSET * 2.0 + 4.0;
        let bold_text_w = 12.0 * TEXT_PX * BOLD_WIDE_WIDTH_FACTOR;

        for (touch, expected_pitch) in [(false, 27.0), (true, TOUCH_LINE_PITCH)] {
            let panel = layout_at_sized_touch(&opts, 0, 0, 0, TEXT_PX, touch, None)
                .expect("four-choice panel");
            assert!(
                panel.rect[2] > raw_panel_w,
                "touch={touch}: panel width {} must exceed unpadded bold width {raw_panel_w}",
                panel.rect[2]
            );
            assert!(
                panel.lines[0][2] >= bold_text_w,
                "touch={touch}: row width {} must fit bold estimate {bold_text_w}",
                panel.lines[0][2]
            );
            assert_eq!(panel.rect[3], ROW_TOP + 4.0 * expected_pitch);
            assert_eq!(panel.lines[0][3], expected_pitch);
            assert_eq!(panel.lines[1][1] - panel.lines[0][1], expected_pitch);
            assert!(panel.rect[0] >= 0.0 && panel.rect[0] + panel.rect[2] <= SCREEN_W as f32);

            let mut atlas = Atlas::new();
            let mut assets = Assets::new("no-such-root");
            let (_, texts) = overlay_at_sized_touch(
                &mut atlas,
                &mut assets,
                &opts,
                0,
                0,
                0,
                TEXT_PX,
                touch,
                None,
            )
            .expect("four-choice overlay");
            assert_eq!(texts.len(), 4);
            assert_eq!(texts[0].text, "看起来还有很长的路要走啊");
            assert_eq!(texts[0].weight, 700);
            assert!(
                texts[0].rect[2] > bold_text_w,
                "touch={touch}: text quad width {} must clear bold estimate {bold_text_w}",
                texts[0].rect[2]
            );
            assert!(
                texts[0].rect[0] + texts[0].rect[2]
                    <= panel.rect[0] + panel.rect[2] - window::CORNER as f32,
                "touch={touch}: text quad must stay inside the window frame"
            );
            let expected_y = if touch {
                panel.lines[0][1] + (expected_pitch - TEXT_PX) / 2.0
            } else {
                panel.lines[0][1]
            };
            assert_eq!(texts[0].rect[1], expected_y);
            assert_eq!(texts[0].rect[3], expected_pitch);
        }
    }

    #[test]
    fn very_long_cjk_choice_clamps_to_screen_width() {
        let long = vec!["很".repeat(50)];
        for touch in [false, true] {
            let panel = layout_at_sized_touch(&long, 0, 0, 0, TEXT_PX, touch, None)
                .expect("clamped long CJK panel");
            assert_eq!(panel.rect[2], SCREEN_W as f32);
            assert_eq!(panel.rect[0], 0.0);
            assert_eq!(panel.lines[0][0], TEXT_INSET);
            assert_eq!(panel.lines[0][2], SCREEN_W as f32 - TEXT_INSET * 2.0);

            let mut atlas = Atlas::new();
            let mut assets = Assets::new("no-such-root");
            let (_, texts) = overlay_at_sized_touch(
                &mut atlas,
                &mut assets,
                &long,
                0,
                0,
                0,
                TEXT_PX,
                touch,
                None,
            )
            .expect("clamped long CJK overlay");
            assert_eq!(texts.len(), 1);
            assert!(
                texts[0].rect[0] + texts[0].rect[2] <= SCREEN_W as f32 - window::CORNER as f32,
                "touch={touch}: clamped text quad must stay inside screen border"
            );
        }
    }

    #[test]
    fn eleven_char_cjk_choice_expands_past_min_width_while_short_choices_stay_min() {
        let eleven = vec!["一二三四五六七八九十甲".to_owned()];
        let panel_11 = layout(&eleven, 0);
        assert!(
            panel_11.rect[2] > MIN_PANEL_WIDTH,
            "11-char bold CJK must widen past MIN_PANEL_WIDTH, got {}",
            panel_11.rect[2]
        );
        assert!(panel_11.lines[0][2] >= 11.0 * TEXT_PX * BOLD_WIDE_WIDTH_FACTOR);

        for short in ["a", "已经这个时间了", "微风吹拂而过的麦田"] {
            let panel = layout(&[short.to_owned()], 0);
            assert_eq!(
                panel.rect[2], MIN_PANEL_WIDTH,
                "short choice {short:?} should remain at MIN_PANEL_WIDTH"
            );
        }
    }
}
