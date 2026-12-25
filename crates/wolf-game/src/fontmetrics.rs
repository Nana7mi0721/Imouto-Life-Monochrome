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
#[derive(Clone, Debug)]
struct FaceMetrics {
    units_per_em: f32,
    ascii_advances: [Option<u16>; 128],
    /// Sorted by Unicode scalar value for binary search.
    non_ascii_advances: Box<[(u32, u16)]>,
}

impl FaceMetrics {
    /// Parses face 0 from a TTF/OTF/TTC byte slice without copying the backing buffer.
    #[must_use]
    fn load_slice(bytes: &[u8]) -> Option<Self> {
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

    /// The em advance of `ch`, or `None` when the face has no glyph for it.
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
}

/// Pre-extracted glyph advances measured from a primary TTF/OTF/TTC face plus optional
/// fallback faces queried in installation order when the primary face misses a glyph.
///
/// Each raw font buffer is parsed once in [`FontMetrics::load_slice`] /
/// [`FontMetrics::add_fallback_slice`] and dropped immediately so multi-megabyte CJK
/// fonts/TTCs do not remain resident in memory.
#[derive(Clone, Debug)]
pub struct FontMetrics {
    primary: FaceMetrics,
    fallbacks: Vec<FaceMetrics>,
}

impl FontMetrics {
    /// Parses a TTF/OTF/TTC byte slice without copying the backing buffer (suitable for
    /// memory-mapped system fonts). Returns `None` when it is not a usable font.
    #[must_use]
    pub fn load_slice(bytes: &[u8]) -> Option<Self> {
        Some(Self {
            primary: FaceMetrics::load_slice(bytes)?,
            fallbacks: Vec::new(),
        })
    }

    /// Parses an owned TTF/OTF/TTC blob and immediately drops the raw bytes. Returns
    /// `None` when it is not a usable font.
    #[must_use]
    pub fn load(bytes: Vec<u8>) -> Option<Self> {
        let metrics = Self::load_slice(&bytes);
        drop(bytes);
        metrics
    }

    /// Appends a fallback TTF/OTF/TTC face parsed from a borrowed byte slice (suitable for
    /// memory-mapped system fonts). Returns `false` when `bytes` is not a usable font.
    pub fn add_fallback_slice(&mut self, bytes: &[u8]) -> bool {
        let Some(face) = FaceMetrics::load_slice(bytes) else {
            return false;
        };
        self.fallbacks.push(face);
        true
    }

    /// Number of installed fallback faces.
    #[must_use]
    pub fn fallback_count(&self) -> usize {
        self.fallbacks.len()
    }

    /// The em advance of `ch` from the primary face, or the first fallback face that
    /// covers `ch` when the primary face misses it.
    fn em_advance(&self, ch: char) -> Option<f32> {
        if let Some(em) = self.primary.em_advance(ch) {
            return Some(em);
        }
        for fallback in &self.fallbacks {
            if let Some(em) = fallback.em_advance(ch) {
                return Some(em);
            }
        }
        None
    }

    /// Advance width of `ch` at `font_px`, falling back to the half-em rule for glyphs
    /// neither the primary face nor any fallback face covers (notably a newline, which
    /// never draws).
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
pub(crate) fn synthetic_ttf(units_per_em: u16, glyphs: &[(char, u16)]) -> Vec<u8> {
    let mut entries: Vec<(u16, u16, u16)> = glyphs
        .iter()
        .enumerate()
        .map(|(i, &(ch, adv))| {
            let cp = u16::try_from(u32::from(ch)).expect("synthetic_ttf supports BMP chars");
            assert!(cp < 0xFFFF, "0xFFFF is reserved for cmap format-4 sentinel");
            (cp, u16::try_from(i + 1).expect("glyph id fits u16"), adv)
        })
        .collect();
    entries.sort_by_key(|&(cp, _, _)| cp);

    let num_glyphs = u16::try_from(entries.len() + 1).expect("num_glyphs fits u16");
    let max_adv = entries
        .iter()
        .map(|&(_, _, adv)| adv)
        .max()
        .unwrap_or(units_per_em)
        .max(units_per_em / 2);

    // Build `cmap` (format 4, platform 3 encoding 1).
    let seg_count = entries.len() + 1;
    let seg_count_x2 = u16::try_from(seg_count * 2).expect("segCountX2 fits u16");
    let entry_selector = (seg_count as u32).ilog2() as u16;
    let search_range = 2u16 << entry_selector;
    let range_shift = seg_count_x2.saturating_sub(search_range);
    let subtable_len = u16::try_from(16 + seg_count * 8).expect("subtable length fits u16");

    let mut cmap = Vec::new();
    cmap.extend_from_slice(&0u16.to_be_bytes()); // version
    cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables
    cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID = Windows
    cmap.extend_from_slice(&1u16.to_be_bytes()); // encodingID = Unicode BMP
    cmap.extend_from_slice(&12u32.to_be_bytes()); // offset to subtable
    cmap.extend_from_slice(&4u16.to_be_bytes()); // format 4
    cmap.extend_from_slice(&subtable_len.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes()); // language
    cmap.extend_from_slice(&seg_count_x2.to_be_bytes());
    cmap.extend_from_slice(&search_range.to_be_bytes());
    cmap.extend_from_slice(&entry_selector.to_be_bytes());
    cmap.extend_from_slice(&range_shift.to_be_bytes());
    for &(cp, _, _) in &entries {
        cmap.extend_from_slice(&cp.to_be_bytes());
    }
    cmap.extend_from_slice(&0xFFFFu16.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    for &(cp, _, _) in &entries {
        cmap.extend_from_slice(&cp.to_be_bytes());
    }
    cmap.extend_from_slice(&0xFFFFu16.to_be_bytes());
    for &(cp, gid, _) in &entries {
        let delta = gid.wrapping_sub(cp) as i16;
        cmap.extend_from_slice(&delta.to_be_bytes());
    }
    cmap.extend_from_slice(&1i16.to_be_bytes()); // sentinel delta
    for _ in 0..seg_count {
        cmap.extend_from_slice(&0u16.to_be_bytes()); // idRangeOffset = 0
    }

    // Build `head` (54 bytes).
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[4..8].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&units_per_em.to_be_bytes());

    // Build `hhea` (36 bytes).
    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[10..12].copy_from_slice(&max_adv.to_be_bytes());
    hhea[18..20].copy_from_slice(&1i16.to_be_bytes());
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());

    // Build `hmtx` (4 bytes per glyph: glyph 0 = .notdef, then glyphs in glyph_id order).
    let mut adv_by_gid = vec![units_per_em / 2; usize::from(num_glyphs)];
    for &(_, gid, adv) in &entries {
        adv_by_gid[usize::from(gid)] = adv;
    }
    let mut hmtx = Vec::with_capacity(usize::from(num_glyphs) * 4);
    for adv in adv_by_gid {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
    }

    // Build `maxp` (32 bytes, version 1.0).
    let mut maxp = vec![0u8; 32];
    maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());

    let tables: [([u8; 4], Vec<u8>); 5] = [
        (*b"cmap", cmap),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"maxp", maxp),
    ];

    let num_tables = tables.len() as u16;
    let entry_sel = (tables.len() as u32).ilog2() as u16;
    let search_rng = 16u16 << entry_sel;
    let rng_shift = num_tables * 16 - search_rng;

    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&search_rng.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&rng_shift.to_be_bytes());

    let mut offset = 12usize + tables.len() * 16;
    for (tag, data) in &tables {
        let len = data.len() as u32;
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes()); // checksum (not checked by ttf-parser)
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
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
            .primary
            .non_ascii_advances
            .windows(2)
            .all(|pair| pair[0].0 < pair[1].0));
        if raw_len > 64 * 1024 {
            let resident_table_bytes =
                metrics.primary.non_ascii_advances.len() * std::mem::size_of::<(u32, u16)>();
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
            .primary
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

    #[test]
    fn fallback_font_resolves_missing_glyphs_without_overriding_primary() {
        let primary_bytes = synthetic_ttf(1000, &[('A', 600)]);
        let fallback1_bytes = synthetic_ttf(1000, &[('A', 900), ('妹', 850)]);
        let fallback2_bytes = synthetic_ttf(1000, &[('妹', 700), ('▶', 750)]);

        let mut metrics = FontMetrics::load_slice(&primary_bytes).expect("primary parses");
        assert_eq!(metrics.fallback_count(), 0);
        assert_eq!(metrics.advance('A', 20.0), 12.0);
        // Missing from primary: uses the half-em/full-em fallback estimate (1.0 em for CJK).
        assert_eq!(metrics.advance('妹', 20.0), choice::advance_at('妹', 20.0));
        assert_eq!(metrics.advance('妹', 20.0), 20.0);

        // Invalid fallback bytes are rejected without mutating installed faces.
        assert!(!metrics.add_fallback_slice(b"not a valid font"));
        assert_eq!(metrics.fallback_count(), 0);

        // Installing fallback 1 supplies real width for '妹' while primary still wins for 'A'.
        assert!(metrics.add_fallback_slice(&fallback1_bytes));
        assert_eq!(metrics.fallback_count(), 1);
        assert_eq!(metrics.advance('A', 20.0), 12.0);
        assert_eq!(metrics.advance('妹', 20.0), 17.0);
        assert_eq!(metrics.advance('▶', 20.0), choice::advance_at('▶', 20.0));

        // Installing fallback 2 resolves '▶' while fallback 1 still wins over fallback 2 for '妹'.
        assert!(metrics.add_fallback_slice(&fallback2_bytes));
        assert_eq!(metrics.fallback_count(), 2);
        assert_eq!(metrics.advance('A', 20.0), 12.0);
        assert_eq!(metrics.advance('妹', 20.0), 17.0);
        assert_eq!(metrics.advance('▶', 20.0), 15.0);

        // Uncovered code points still fall back to choice::advance_at.
        assert_eq!(
            metrics.advance('\u{10fffd}', 20.0),
            choice::advance_at('\u{10fffd}', 20.0)
        );
    }
}
