//! Little-endian cursor with WOLF's string primitives.
//!
//! WOLF is an x86/DxLib program, so every integer is little-endian and nothing
//! is padded. `t_str` is a `u32` byte length (which **includes** the trailing
//! NUL) followed by the payload.

use crate::error::{Error, Result};

/// A cursor over a borrowed byte slice.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// Wrap a buffer, starting at offset 0.
    #[must_use]
    pub const fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Current offset.
    #[must_use]
    pub const fn pos(&self) -> usize {
        self.pos
    }

    /// Move to an absolute offset. Subsequent reads fail cleanly if it is past
    /// the end, so this is safe to expose.
    pub fn set_pos(&mut self, pos: usize) {
        self.pos = pos;
    }

    /// Total length of the underlying buffer.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub const fn len(&self) -> usize {
        self.buf.len()
    }

    /// Bytes left after the cursor.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    /// Whether the cursor sits at or past the end.
    #[must_use]
    pub const fn at_end(&self) -> bool {
        self.pos >= self.buf.len()
    }

    /// The whole underlying buffer.
    #[must_use]
    pub const fn buffer(&self) -> &'a [u8] {
        self.buf
    }

    /// Borrow `n` bytes and advance.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let Some(end) = self.pos.checked_add(n) else {
            return Err(Error::eof(self.pos, n, self.remaining()));
        };
        if end > self.buf.len() {
            return Err(Error::eof(self.pos, n, self.remaining()));
        }
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    /// Borrow the next `n` bytes without advancing.
    pub fn peek(&self, n: usize) -> Result<&'a [u8]> {
        let Some(end) = self.pos.checked_add(n) else {
            return Err(Error::eof(self.pos, n, self.remaining()));
        };
        if end > self.buf.len() {
            return Err(Error::eof(self.pos, n, self.remaining()));
        }
        Ok(&self.buf[self.pos..end])
    }

    /// Advance without looking at the bytes.
    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }

    /// Read one byte without advancing.
    pub fn peek_u8(&self) -> Result<u8> {
        Ok(self.peek(1)?[0])
    }

    /// Read one unsigned byte.
    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    /// Read a little-endian `u16`.
    pub fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    /// Read a little-endian `u32`.
    pub fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Read a little-endian `i32`.
    pub fn i32(&mut self) -> Result<i32> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Read a little-endian `u64`.
    pub fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    /// Read `n` little-endian `u32`s.
    pub fn u32_array(&mut self, n: usize) -> Result<Vec<u32>> {
        // Guard the allocation against a corrupt length field.
        if n > self.remaining() / 4 {
            return Err(Error::eof(self.pos, n.saturating_mul(4), self.remaining()));
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.u32()?);
        }
        Ok(out)
    }

    /// Read `n` little-endian `i32`s.
    pub fn i32_array(&mut self, n: usize) -> Result<Vec<i32>> {
        if n > self.remaining() / 4 {
            return Err(Error::eof(self.pos, n.saturating_mul(4), self.remaining()));
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.i32()?);
        }
        Ok(out)
    }

    /// Read a length-prefixed `u32` array (WOLF's `t_u4_array`).
    pub fn t_u32_array(&mut self) -> Result<Vec<u32>> {
        let n = self.u32()? as usize;
        self.u32_array(n)
    }

    /// Read a length-prefixed `i32` array (WOLF's `t_s4_array`).
    ///
    /// The count is signed in the file format; a negative count is treated as
    /// empty rather than as an error, matching WolfTL's tolerant behaviour.
    pub fn t_i32_array(&mut self) -> Result<Vec<i32>> {
        let n = self.i32()?;
        if n <= 0 {
            return Ok(Vec::new());
        }
        self.i32_array(n as usize)
    }

    /// Read a `t_str`: raw payload bytes with the NUL terminator removed.
    ///
    /// A length of 0 is a valid empty string (the editor also writes length 1
    /// containing a single NUL for empty slots; both collapse to `&`).
    pub fn t_str_bytes(&mut self) -> Result<&'a [u8]> {
        Ok(self.t_str_with_span()?.0)
    }

    /// Read a `t_str` and return the payload together with its length-word
    /// offset and whole on-disk chunk length (`4 + declared_length`).
    pub fn t_str_with_span(&mut self) -> Result<(&'a [u8], usize, usize)> {
        let start = self.pos;
        let n = self.u32()? as usize;
        if n > self.remaining() {
            return Err(Error::field(
                "t_str length",
                start,
                format!("declared {n} byte(s) but only {} remain", self.remaining()),
            ));
        }
        let raw = self.take(n)?;
        // WOLF stores a NUL-terminated string; truncate at the first NUL.
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        Ok((&raw[..end], start, 4 + n))
    }

    /// Read a `t_str` as a `String`.
    ///
    /// Three encodings appear in WOLF data: the 2.10 generation (sibling game)
    /// stores UTF-8; the 2.00 generation (this game) stores CP932; and this
    /// game's Chinese fan translation overwrote many display strings with GBK
    /// while leaving system/template text in CP932. Decode by trying UTF-8
    /// strictly first, then scoring CP932 against GBK.
    pub fn t_str(&mut self) -> Result<String> {
        let raw = self.t_str_bytes()?;
        Ok(decode_wolf_str(raw))
    }

    /// Read a `t_str_array`.
    pub fn t_str_array(&mut self) -> Result<Vec<String>> {
        let n = self.u32()? as usize;
        if n > self.remaining() / 4 {
            return Err(Error::eof(self.pos, n.saturating_mul(4), self.remaining()));
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.t_str()?);
        }
        Ok(out)
    }

    /// Read exactly the fixed `want` bytes or fail with a magic error.
    pub fn expect(&mut self, want: &[u8], what: &'static str) -> Result<()> {
        let pos = self.pos;
        let got = self.take(want.len())?;
        if got != want {
            return Err(Error::magic(what, pos, got, want));
        }
        Ok(())
    }

    /// Read one byte and require it to equal `want`.
    pub fn expect_u8(&mut self, want: u8, what: &'static str) -> Result<()> {
        let pos = self.pos;
        let got = self.u8()?;
        if got != want {
            return Err(Error::magic(what, pos, &[got], &[want]));
        }
        Ok(())
    }

    /// Fail if the cursor is not exactly at the end of the buffer.
    pub fn expect_end(&mut self) -> Result<()> {
        if self.at_end() {
            Ok(())
        } else {
            Err(Error::trailing(self.pos, self.remaining()))
        }
    }
}

/// Decode a WOLF string payload, which may be UTF-8, CP932 (Shift-JIS) or GBK.
///
/// All three candidates are scored rather than trusting UTF-8 blindly: a handful
/// of GBK byte pairs (for example the fan translation's C7 BF D7 B3 = "强壮")
/// are also *valid* UTF-8, spelling unrelated code points ("ǿ׳"). UTF-8 gets a
/// bonus per multibyte sequence so genuine UTF-8 (Chinese, Japanese, emoji, an
/// older engine's fallback text) still wins, while a GBK reading that scores much
/// higher takes the collision back. CP932 and GBK remain scored against each
/// other as before: GBK display text decodes to plausible hanzi under GBK but to
/// halfwidth katakana under CP932, while untranslated Japanese does the reverse.
#[must_use]
pub fn decode_wolf_str(raw: &[u8]) -> String {
    let (best, best_total) = cp932_gbk_reading(raw);
    if let Ok(text) = std::str::from_utf8(raw) {
        let utf8_total = score_utf8_chars(text) + score_utf8_bytes(raw);
        if utf8_total + 2 >= best_total {
            return text.to_owned();
        }
    }
    best
}

/// Character plausibility for a *valid* UTF-8 payload. Unlike [score_chars], a
/// real Greek/Cyrillic/accented letter is not evidence of a misread GBK pair, so
/// it earns a small positive score instead of a penalty. CJK and kana still
/// weigh more, and Hebrew is penalised because the retail collision `C7 BF D7 B3`
/// spells U+01FF U+05F3 under UTF-8.
fn score_utf8_chars(text: &str) -> i32 {
    let mut score = 0;
    for ch in text.chars() {
        let c = u32::from(ch);
        if ch == '\u{FFFD}' {
            score -= 30;
        } else if (0x3040..=0x30FF).contains(&c) {
            score += 3;
        } else if (0x4E00..=0x9FFF).contains(&c) {
            score += 2;
        } else if (0x0590..=0x05FF).contains(&c) {
            score -= 10;
        } else if c >= 0x80 {
            score += 1;
        }
    }
    score
}

/// Pick the best CP932-or-GBK reading of a byte payload, plus its score.
///
/// This is the pre-existing heuristic, unchanged: a clean reading beats a
/// replacement-bearing one, and otherwise the two are scored with a two-point
/// margin that favours CP932 on near-ties (the common case for Japanese UI
/// labels). UTF-8 is handled by the caller.
fn cp932_gbk_reading(raw: &[u8]) -> (String, i32) {
    let cp = crate::dxarchive::decode_cp932(raw);
    let (gb, gb_bad) = crate::gbk::decode(raw);
    let cp_bad = cp.contains('\u{FFFD}');
    let cp_total = score_cp932_bytes(raw) + score_chars(&cp);
    let gb_total = score_gbk_bytes(raw) + score_chars(&gb);
    if gb_bad {
        if let Some((repaired, repaired_total, _)) = repaired_gbk_reading(raw, &cp, cp_total) {
            return (repaired, repaired_total);
        }
    }
    if gb_bad && !cp_bad {
        return (cp, cp_total);
    }
    if cp_bad && !gb_bad {
        return (gb, gb_total);
    }
    // Fan-translation boundary: a genuine CP932 string whose kana/kanji bytes
    // happen to pair up into valid GBK rare characters can out-score the correct
    // reading. Recognise it by shape, not raw length: the CP932 reading must be
    // pure Japanese (ASCII / kana / kanji / fullwidth, no Greek or tofu), must
    // contain real halfwidth katakana (legit in this game), must contain at least
    // one full CP932 kanji pair, and the GBK reading must also lean on 0x81..=0x9F
    // kanji leads (GBK extension, i.e. rare chars). Genuine GB2312 display text is
    // built from the common B0..=0xF7 leads and stays GBK.
    //
    // One extra veto keeps the Chinese side honest. The fan translation writes
    // `…` as `A1 AD` and `？` as `A3 BF`, and CP932 reads those leads as the
    // halfwidth punctuation ｡ ｢ ｣ instead - so a Chinese line that merely
    // contains an ellipsis or a question mark can land in this branch and come
    // out as halfwidth-kana noise. Real Japanese UI text never uses those four
    // marks, so a CP932 reading that contains one is a mistranslation. The range
    // stops at U+FF64 on purpose: U+FF65 (･) is the halfwidth middle dot, which
    // the shipped `顔画像 [ﾊﾞﾄﾙ･ｽﾃｰﾀｽ用]` label really does contain, and that
    // label is an op250 address - reading it as GBK would point the database
    // lookup at the wrong column.
    if !cp_bad
        && !gb_bad
        && cp_looks_japanese(&cp)
        && has_halfwidth_kana(&cp)
        && !has_halfwidth_punct(&cp)
        && cp932_kanji_pairs(raw) >= 1
        && gbk_kanji_lead_pairs(raw) >= 1
    {
        return (cp, cp_total);
    }

    if gb_total > cp_total + 2 {
        (gb, gb_total)
    } else {
        (cp, cp_total)
    }
}

/// Which high-specificity byte defect was removed from a corrupted GBK payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WolfTextRepair {
    /// One 0xA1 was removed from an odd run of fullwidth-space bytes.
    OddA1Run,
    /// One trailing GBK lead byte was removed after a truncated character.
    TrailingGbkLead,
}

/// Repairs the two known display-layer GBK corruptions without weakening the
/// normal CP932/GBK tie-break.
///
/// The returned text is UTF-8 and is safe to write back during packaging.
/// Adoption is deliberately narrow: the source must fail strict GBK decoding,
/// the original CP932 reading must contain U+FF61 (`｡`), and the repaired GBK
/// reading must beat CP932 by more than the usual two-point margin.
#[must_use]
pub fn repair_wolf_str(raw: &[u8]) -> Option<(String, WolfTextRepair)> {
    let (_, gb_bad) = crate::gbk::decode(raw);
    if !gb_bad {
        return None;
    }
    let cp = crate::dxarchive::decode_cp932(raw);
    let cp_total = score_cp932_bytes(raw) + score_chars(&cp);
    repaired_gbk_reading(raw, &cp, cp_total).map(|(text, _, kind)| (text, kind))
}

fn repaired_gbk_reading(
    raw: &[u8],
    cp: &str,
    cp_total: i32,
) -> Option<(String, i32, WolfTextRepair)> {
    // U+FF61 is the CP932 reading of GBK's A1 lead. The shipped Japanese engine
    // labels do not contain it, while all targeted mojibake does.
    if !cp.contains('\u{FF61}') {
        return None;
    }

    let mut candidates = Vec::with_capacity(2);
    if let Some(fixed) = strip_odd_a1_before_ascii(raw) {
        candidates.push((fixed, WolfTextRepair::OddA1Run));
    }
    if let Some(fixed) = strip_trailing_orphan_gbk_lead(raw) {
        candidates.push((fixed, WolfTextRepair::TrailingGbkLead));
    }

    let mut best = None;
    for (fixed, kind) in candidates {
        let (text, bad) = crate::gbk::decode(&fixed);
        if bad
            || text.contains('\u{FFFD}')
            || text
                .chars()
                .any(|ch| ch < ' ' && !matches!(ch, '\n' | '\r' | '\t'))
        {
            continue;
        }
        let total = score_gbk_bytes(&fixed) + score_chars(&text);
        if total <= cp_total + 2 {
            continue;
        }
        if best
            .as_ref()
            .is_none_or(|(_, best_total, _)| total > *best_total)
        {
            best = Some((text, total, kind));
        }
    }
    best
}

/// Removes the final stray 0xA1 from an odd run before an ASCII byte.
///
/// Runs are found only at GBK character boundaries, so an 0xA1 that is the
/// trail byte of a legitimate character is never touched.
fn strip_odd_a1_before_ascii(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    let mut changed = false;
    while i < raw.len() {
        let byte = raw[i];
        if byte == 0xA1 {
            let start = i;
            while i < raw.len() && raw[i] == 0xA1 {
                i += 1;
            }
            let run = i - start;
            if run >= 3 && run % 2 == 1 && i < raw.len() && raw[i] < 0x80 {
                out.extend_from_slice(&raw[start..i - 1]);
                changed = true;
            } else {
                out.extend_from_slice(&raw[start..i]);
                // An odd A1 run before a GBK trail byte ends with a valid
                // lead; consume that trail so later pairs stay aligned.
                if run % 2 == 1 && i < raw.len() && is_gbk_trail(raw[i]) {
                    out.push(raw[i]);
                    i += 1;
                }
            }
            continue;
        }
        if byte >= 0x81 && i + 1 < raw.len() && is_gbk_trail(raw[i + 1]) {
            out.extend_from_slice(&raw[i..i + 2]);
            i += 2;
        } else {
            out.push(byte);
            i += 1;
        }
    }
    changed.then_some(out)
}

/// Removes one trailing GBK lead byte left by a truncated final character.
fn strip_trailing_orphan_gbk_lead(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() < 4 {
        return None;
    }
    let last = *raw.last()?;
    if !(0x81..=0xFE).contains(&last) {
        return None;
    }
    Some(raw[..raw.len() - 1].to_vec())
}

/// GBK trail bytes are 0x40..=0x7E or 0x80..=0xFE.
fn is_gbk_trail(byte: u8) -> bool {
    (0x40..=0x7E).contains(&byte) || (0x80..=0xFE).contains(&byte)
}

/// Count CP932 kanji/kana double-byte pairs: lead 0x81..=0x9F or 0xE0..=0xEA
/// with a valid CP932 trail. Genuine Japanese text has these; GBK Chinese uses
/// the B0..=0xF7 leads instead, so a positive count is a CP932 fingerprint.
fn cp932_kanji_pairs(raw: &[u8]) -> usize {
    let mut count = 0;
    let mut i = 0;
    while i + 1 < raw.len() {
        let (b, t) = (raw[i], raw[i + 1]);
        if b < 0x80 {
            i += 1;
            continue;
        }
        let cp_lead = (0x81..=0x9F).contains(&b) || (0xE0..=0xEA).contains(&b);
        let cp_trail = (0x40..=0x7E).contains(&t) || (0x80..=0xFC).contains(&t);
        if cp_lead && cp_trail {
            count += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    count
}

/// Count GBK double-byte pairs whose lead is 0x81..=0x9F (GBK extension band).
fn gbk_kanji_lead_pairs(raw: &[u8]) -> usize {
    let mut count = 0;
    let mut i = 0;
    while i + 1 < raw.len() {
        let (b, t) = (raw[i], raw[i + 1]);
        if b < 0x80 {
            i += 1;
            continue;
        }
        if (0x81..=0x9F).contains(&b) && ((0x40..=0x7E).contains(&t) || (0x80..=0xFE).contains(&t))
        {
            count += 1;
        }
        i += 2;
    }
    count
}

/// True when `text` is entirely plausible Japanese: printable ASCII, kana,
/// kanji, fullwidth punctuation. Greek/Cyrillic or U+FFFD means a misread GBK
/// byte pair, so a genuine Japanese string never contains them.
fn cp_looks_japanese(text: &str) -> bool {
    text.chars().all(|ch| {
        let c = u32::from(ch);
        ch.is_ascii()
            || (0x3000..=0x30FF).contains(&c)
            || (0x4E00..=0x9FFF).contains(&c)
            || (0xFF01..=0xFF60).contains(&c)
            || (0xFF61..=0xFF9F).contains(&c)
            || (0x2190..=0x27BF).contains(&c) // arrows, box drawing, symbols
            || (0x2460..=0x24FF).contains(&c)
            || (0x2000..=0x206F).contains(&c)
    })
}

/// True when `text` contains a halfwidth katakana glyph (U+FF61..=U+FF9F).
fn has_halfwidth_kana(text: &str) -> bool {
    text.chars()
        .any(|ch| (0xFF61..=0xFF9F).contains(&u32::from(ch)))
}

/// True when `text` contains a halfwidth ideographic punctuation mark
/// (U+FF61..=U+FF64: ｡ ｢ ｣ ､).
///
/// CP932 maps the GBK fullwidth punctuation leads `A1..A4` onto these four
/// marks, so their presence in a CP932 reading means the payload was really
/// GBK text that is being read as Japanese.
fn has_halfwidth_punct(text: &str) -> bool {
    text.chars()
        .any(|ch| (0xFF61..=0xFF64).contains(&u32::from(ch)))
}

/// Score valid UTF-8 multibyte sequences: +3 each. Only called after
/// std::str::from_utf8 accepted the whole payload, so lengths are trustworthy.
fn score_utf8_bytes(raw: &[u8]) -> i32 {
    let mut score = 0;
    let mut i = 0;
    while i < raw.len() {
        let b = raw[i];
        if b < 0x80 {
            i += 1;
            continue;
        }
        let len = match b {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 1,
        };
        if len > 1 && i + len <= raw.len() {
            score += 3;
            i += len;
        } else {
            i += 1;
        }
    }
    score
}

/// Score how much a byte payload looks like GB2312/GBK hanzi: lead 0xB0..=0xF7
/// with trail 0xA1..=0xFE is the common-hanzi band.
fn score_gbk_bytes(raw: &[u8]) -> i32 {
    let mut score = 0;
    let mut i = 0;
    while i + 1 < raw.len() {
        let (b, t) = (raw[i], raw[i + 1]);
        if b < 0x80 {
            i += 1;
            continue;
        }
        if (0xB0..=0xF7).contains(&b) && (0xA1..=0xFE).contains(&t) {
            score += 3;
        } else if (0x81..=0xAF).contains(&b) {
            score += 1;
        }
        i += 2;
    }
    score
}

/// Score how much a byte payload looks like CP932: kanji/kana two-byte pairs
/// use lead 0x81..=0x9F or 0xE0..=0xEA; bytes 0xA1..=0xDF read as single-byte
/// halfwidth katakana, which is what GBK hanzi turn into under CP932.
fn score_cp932_bytes(raw: &[u8]) -> i32 {
    let mut score = 0;
    let mut i = 0;
    while i + 1 < raw.len() {
        let (b, t) = (raw[i], raw[i + 1]);
        if b < 0x80 {
            i += 1;
            continue;
        }
        if ((0x81..=0x9F).contains(&b) || (0xE0..=0xEA).contains(&b))
            && ((0x40..=0x7E).contains(&t) || (0x80..=0xFC).contains(&t))
        {
            score += 3;
        } else if (0xA1..=0xDF).contains(&b) {
            score -= 2;
        } else {
            score -= 1;
        }
        i += 2;
    }
    score
}

/// Character-level plausibility: CJK ideographs and fullwidth kana are real
/// text; Greek/Cyrillic letters are the signature of GBK bytes read as CP932.
fn score_chars(text: &str) -> i32 {
    let mut score = 0;
    for ch in text.chars() {
        let c = u32::from(ch);
        if ch == '\u{FFFD}' {
            score -= 30;
        } else if (0x3040..=0x30FF).contains(&c) {
            score += 3;
        } else if (0x4E00..=0x9FFF).contains(&c) {
            score += 2;
        } else if (0x0370..=0x04FF).contains(&c) {
            score -= 4;
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_odd_a1_before_ascii_preserves_gbk_punctuation_boundaries() {
        let raw = b"\xa1\xa3\xa1\xad\xd1\xc6\xc1\xe5\xa1\xa1\xa1\xa1\xa1\xa1\xa1 20000\x83\xd2";
        let fixed = strip_odd_a1_before_ascii(raw).expect("odd A1 run should be repaired");
        assert_eq!(
            fixed,
            b"\xa1\xa3\xa1\xad\xd1\xc6\xc1\xe5\xa1\xa1\xa1\xa1\xa1\xa1 20000\x83\xd2"
        );
        let (text, bad) = crate::gbk::decode(&fixed);
        assert!(!bad, "repaired payload must be strict GBK");
        assert!(text.starts_with("。…哑铃"), "got {text:?}");
        assert!(text.contains("20000円"), "got {text:?}");
    }

    #[test]
    fn u32_array_saturates_eof_byte_count_on_overflow() {
        let mut reader = Reader::new(&[]);
        assert_eq!(
            reader.u32_array(usize::MAX),
            Err(Error::Eof {
                pos: 0,
                want: usize::MAX,
                have: 0,
            })
        );
        assert_eq!(
            reader.i32_array(usize::MAX),
            Err(Error::Eof {
                pos: 0,
                want: usize::MAX,
                have: 0,
            })
        );
    }

    #[test]
    fn a_cursor_past_the_end_reports_empty_and_never_panics() {
        let mut reader = Reader::new(b"abc");
        reader.set_pos(reader.len() + 10);
        assert_eq!(reader.remaining(), 0);
        assert!(reader.at_end());
        assert!(reader.take(0).is_err());
        assert!(reader.take(1).is_err());
        assert!(reader.peek(0).is_err());
        assert!(reader.peek(1).is_err());
        assert!(reader.u8().is_err());
        assert!(reader.skip(1).is_err());
        assert_eq!(reader.u32_array(0).unwrap(), Vec::<u32>::new());
    }

    #[test]
    fn take_and_peek_reject_length_overflow() {
        let mut reader = Reader::new(b"abc");
        assert!(matches!(reader.take(usize::MAX), Err(Error::Eof { .. })));
        assert!(matches!(reader.peek(usize::MAX), Err(Error::Eof { .. })));
        assert_eq!(reader.pos(), 0, "a failed take must not advance");

        reader.set_pos(usize::MAX);
        assert!(reader.take(1).is_err());
        assert!(reader.peek(1).is_err());
        assert_eq!(reader.remaining(), 0);
        assert!(reader.at_end());
    }
}
