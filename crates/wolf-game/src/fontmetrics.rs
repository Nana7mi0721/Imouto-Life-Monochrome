//! Real font metrics for text layout.
//!
//! Text pictures are laid out before the renderer sees them, so their anchor has to know
//! how wide a glyph actually is. [crate::textpic] deliberately keeps a half-em fallback
//! that is testable without a font; this module supplies the real advances when the host
//! has loaded the game's TTF (Lolita.ttf). The renderer shapes the same font with
//! cosmic-text, so both sides then agree on the run width and right-aligned HUD text stops
//! drifting a few pixels.

use crate::choice;

/// Pre-extracted glyph advances measured from one TTF/OTF face.
///
/// The raw font buffer is parsed once in [`FontMetrics::load`] and dropped immediately
/// so multi-megabyte CJK fonts/TTCs do not remain resident in memory.
#[derive(Clone, Debug)]
pub struct FontMetrics {
    units_per_em: f32,
    ascii_advances: [Option<u16>; 128],
    /// Sorted by Unicode scalar value for binary search.
    non_ascii_advances: Box<[(u32, u16)]>,
}

impl FontMetrics {
    /// Parses a TTF/OTF byte slice without copying the backing buffer (suitable for
    /// memory-mapped system fonts). Returns `None` when it is not a usable font.
    #[must_use]
    pub fn load_slice(bytes: &[u8]) -> Option<Self> {
        let face = ttf_parser::Face::parse(bytes, 0).ok()?;
        let units_per_em = f32::from(face.units_per_em());
        if units_per_em <= 0.0 {
            return None;
        }

        let mut ascii_advances = [None; 128];
        for byte in 0u8..128 {
            let ch = char::from(byte);
            ascii_advances[usize::from(byte)] = face
                .glyph_index(ch)
                .and_then(|glyph| face.glyph_hor_advance(glyph));
        }

        let mut codepoints = Vec::new();
        if let Some(cmap) = face.tables().cmap {
            for subtable in cmap.subtables {
                if !subtable.is_unicode() {
                    continue;
                }
                subtable.codepoints(|cp| {
                    if cp >= 128 && char::from_u32(cp).is_some() {
                        codepoints.push(cp);
                    }
                });
            }
        }
        // Format-4 cmap iterators treat 0xFFFF as the terminator sentinel even when
        // `Face::glyph_index('\u{FFFF}')` resolves it, so probe it explicitly.
        codepoints.push(0xFFFF);
        codepoints.sort_unstable();
        codepoints.dedup();

        let non_ascii_advances: Box<[(u32, u16)]> = codepoints
            .into_iter()
            .filter_map(|cp| {
                let ch = char::from_u32(cp)?;
                let glyph = face.glyph_index(ch)?;
                let advance = face.glyph_hor_advance(glyph)?;
                Some((cp, advance))
            })
            .collect();

        Some(Self {
            units_per_em,
            ascii_advances,
            non_ascii_advances,
        })
    }

    /// Parses an owned TTF/OTF blob and immediately drops the raw bytes. Returns `None`
    /// when it is not a usable font.
    #[must_use]
    pub fn load(bytes: Vec<u8>) -> Option<Self> {
        let metrics = Self::load_slice(&bytes);
        drop(bytes);
        metrics
    }

    /// The em advance of `ch`, or `None` when the font has no glyph for it.
    fn em_advance(&self, ch: char) -> Option<f32> {
        let cp = u32::from(ch);
        let units = if cp < 128 {
            self.ascii_advances[cp as usize]?
        } else {
            let index = self
                .non_ascii_advances
                .binary_search_by_key(&cp, |&(entry_cp, _)| entry_cp)
                .ok()?;
            self.non_ascii_advances[index].1
        };
        Some(f32::from(units) / self.units_per_em)
    }

    /// Advance width of `ch` at `font_px`, falling back to the half-em rule for glyphs
    /// the font does not cover (notably a newline, which never draws).
    #[must_use]
    pub fn advance(&self, ch: char, font_px: f32) -> f32 {
        if ch == '\n' {
            return 0.0;
        }
        self.em_advance(ch)
            .map_or_else(|| choice::advance_at(ch, font_px), |em| em * font_px)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lolita() -> Option<FontMetrics> {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.pop();
        path.pop();
        path.push("work/full/Fonts/Lolita.ttf");
        FontMetrics::load(std::fs::read(path).ok()?)
    }

    fn any_test_font_bytes() -> Option<Vec<u8>> {
        let mut workspace = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        workspace.pop();
        workspace.pop();
        let candidates = [
            workspace.join("work/full/Fonts/Lolita.ttf"),
            workspace.join("work/Data/07やさしさゴシックボールド.ttf"),
            workspace.join("work/Data/◆GenJyuuGothicX-P-Bold.ttf"),
            std::path::PathBuf::from(r"C:\Windows\Fonts\arial.ttf"),
            std::path::PathBuf::from(r"C:\Windows\Fonts\segoeui.ttf"),
            std::path::PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
            std::path::PathBuf::from("/System/Library/Fonts/Helvetica.ttc"),
        ];
        candidates
            .into_iter()
            .find_map(|path| std::fs::read(path).ok())
    }

    #[test]
    fn lolita_digits_measure_like_the_retail_hud() {
        let Some(metrics) = lolita() else {
            eprintln!("skipping: work/full/Fonts/Lolita.ttf is not present");
            return;
        };
        let width: f32 = "21:40".chars().map(|ch| metrics.advance(ch, 24.0)).sum();
        assert!((width - 56.31).abs() < 0.1, "21:40 at 24px = {width}");
        assert!(metrics.advance('0', 24.0) > metrics.advance('1', 24.0));
    }

    #[test]
    fn missing_glyphs_keep_the_half_em_fallback() {
        let Some(metrics) = lolita() else {
            eprintln!("skipping: work/full/Fonts/Lolita.ttf is not present");
            return;
        };
        // U+10FFFD is a private-use shape no normal text font covers.
        assert_eq!(
            metrics.advance('\u{10fffd}', 20.0),
            choice::advance_at('\u{10fffd}', 20.0)
        );
    }

    #[test]
    fn newline_never_advances() {
        let Some(metrics) = lolita() else {
            eprintln!("skipping: work/full/Fonts/Lolita.ttf is not present");
            return;
        };
        assert_eq!(metrics.advance('\n', 20.0), 0.0);
    }

    #[test]
    fn invalid_font_bytes_return_none() {
        assert!(FontMetrics::load(Vec::new()).is_none());
        assert!(FontMetrics::load(b"not a font".to_vec()).is_none());
    }

    #[test]
    fn advance_table_matches_ttf_parser_and_drops_raw_bytes() {
        let Some(bytes) = any_test_font_bytes() else {
            eprintln!("skipping: no local font available");
            return;
        };
        let raw_len = bytes.len();
        let metrics = FontMetrics::load(bytes.clone()).expect("valid font loads");
        let face = ttf_parser::Face::parse(&bytes, 0).expect("reference face parses");
        let units_per_em = f32::from(face.units_per_em());
        assert!(units_per_em > 0.0);

        assert!(metrics
            .non_ascii_advances
            .windows(2)
            .all(|pair| pair[0].0 < pair[1].0));
        if raw_len > 64 * 1024 {
            let resident_table_bytes =
                metrics.non_ascii_advances.len() * std::mem::size_of::<(u32, u16)>();
            assert!(
                resident_table_bytes < raw_len,
                "compact advance table ({resident_table_bytes} B) should be smaller than raw font ({raw_len} B)"
            );
        }

        const FONT_PX: f32 = 24.0;
        let expected_for = |ch: char| -> f32 {
            if ch == '\n' {
                return 0.0;
            }
            face.glyph_index(ch)
                .and_then(|glyph| face.glyph_hor_advance(glyph))
                .map_or_else(
                    || choice::advance_at(ch, FONT_PX),
                    |units| (f32::from(units) / units_per_em) * FONT_PX,
                )
        };

        for cp in 0u32..=0xFFFF {
            let Some(ch) = char::from_u32(cp) else {
                continue;
            };
            assert_eq!(
                metrics.advance(ch, FONT_PX),
                expected_for(ch),
                "advance mismatch at U+{cp:04X}"
            );
        }
        for &(cp, _) in metrics
            .non_ascii_advances
            .iter()
            .filter(|&&(cp, _)| cp > 0xFFFF)
        {
            let ch = char::from_u32(cp).expect("stored codepoint is a valid Unicode scalar");
            assert_eq!(
                metrics.advance(ch, FONT_PX),
                expected_for(ch),
                "advance mismatch at U+{cp:04X}"
            );
        }
        assert_eq!(
            metrics.advance('\u{10fffd}', FONT_PX),
            expected_for('\u{10fffd}')
        );
    }
}
