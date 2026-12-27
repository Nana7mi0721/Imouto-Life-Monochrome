//! VariableDatabase — every variable type's field config and every row.
//!
//! Layout source: docs/vendor/WolfSave/VariableDatabase.h, Parse at line 281
//! and the nested VariableType::Parse / TypeData::Parse at lines 162 and 56.
//!
//! Two details there are easy to get wrong and both matter:
//!
//! * A row's numbers are read first, all of them, and only then its strings —
//!   not interleaved in field order. The reference implementation then sorts the
//!   fields by id, so the in-memory order differs from the on-disk order.
//! * The field list (m_typeConfig) is stored per type and tells you which ids are
//!   numeric (below 2000) and which are textual (2000 and above). The field
//!   names are not in the save at all; they live in
//!   Data/BasicData/CDataBase.project. This crate deliberately does not read
//!   that file — see docs/SAVE_SPEC.md section 9.
#![allow(clippy::module_name_repetitions)]

use wolf_format::bytes::Reader;
use wolf_format::error::{Error, Result};

use crate::{ensure_fits, mem_data, push_i32, push_mem_data, push_u32, push_u8};

/// One field of one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableField {
    /// The field id — the index into the type's config list.
    pub id: u32,
    /// The value.
    pub value: VariableValue,
}

/// A field value: either a number or a MemData<DWORD> string body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VariableValue {
    /// An int32 from a field whose config entry is below 2000.
    Number(i32),
    /// A string body from a field whose config entry is 2000 or above.
    String(Vec<u8>),
}

/// One row of a type.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VariableRow {
    /// The row index, m_idx in the source.
    pub index: u32,
    /// Every field, sorted by id exactly as the C++ sorts them.
    pub fields: Vec<VariableField>,
}

impl VariableRow {
    /// The numeric value of a field, if it is one.
    #[must_use]
    pub fn number(&self, id: u32) -> Option<i32> {
        self.fields
            .iter()
            .find(|f| f.id == id)
            .and_then(|f| match f.value {
                VariableValue::Number(n) => Some(n),
                VariableValue::String(_) => None,
            })
    }

    /// The string body of a field, if it is one.
    #[must_use]
    pub fn string(&self, id: u32) -> Option<&[u8]> {
        self.fields
            .iter()
            .find(|f| f.id == id)
            .and_then(|f| match &f.value {
                VariableValue::String(s) => Some(s.as_slice()),
                VariableValue::Number(_) => None,
            })
    }
}

/// One variable type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableType {
    /// m_unknown — the first word, which doubles as the field count when positive.
    pub unknown: i32,
    /// m_dis — only read when m_unknown is -2 or lower. 0 means this type has no
    /// separate field names, which is why it also decides how rows are labelled.
    pub dis: i32,
    /// m_fieldCount — only set when m_unknown is -1 or lower.
    pub field_count: u32,
    /// m_typeConfig — the per-field config words. Below 2000 means the field is
    /// numeric, 2000 and above means it is textual.
    pub config: Vec<u32>,
    /// m_typeDataCount — the number of rows.
    pub row_count: u32,
    /// The rows.
    pub rows: Vec<VariableRow>,
}

impl VariableType {
    /// How many of the fields are numeric.
    #[must_use]
    pub fn number_field_count(&self) -> usize {
        self.config.iter().filter(|def| **def < 2000).count()
    }

    /// How many of the fields are textual.
    #[must_use]
    pub fn string_field_count(&self) -> usize {
        self.config.iter().filter(|def| **def >= 2000).count()
    }
}

/// The variable database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableDatabase {
    /// m_unknown — one byte the reference implementation reads and skips. The
    /// source comments on it: "Is here 1 byte just skipped?" It is 0x6F here.
    pub unknown: u8,
    /// m_typeCount — 30 here.
    pub type_count: u32,
    /// The types.
    pub types: Vec<VariableType>,
}

/// Parse a bare VariableDatabase segment (the sixth chunk of a save file).
///
/// The save-file path goes through [SaveFile::parse](crate::SaveFile::parse);
/// this entry point exists so a segment can be tested and round-tripped on its
/// own, which is what `tests/rebuild.rs` does with the synthetic database.
pub fn parse_bytes(bytes: &[u8]) -> Result<VariableDatabase> {
    let mut r = Reader::new(bytes);
    let database = parse(&mut r)?;
    r.expect_end()?;
    Ok(database)
}

pub(crate) fn parse(r: &mut Reader<'_>) -> Result<VariableDatabase> {
    let unknown = r.u8()?;
    let type_count = r.u32()?;
    // A type costs at least 8 bytes: its first word and the row count.
    ensure_fits(r, type_count as usize, 8, "VariableDatabase types")?;
    let mut types = Vec::with_capacity(type_count as usize);
    let mut total_empty_rows: usize = 0;
    for _ in 0..type_count {
        types.push(VariableType::parse(r, &mut total_empty_rows)?);
    }
    Ok(VariableDatabase {
        unknown,
        type_count,
        types,
    })
}

impl VariableType {
    pub(crate) fn parse(r: &mut Reader<'_>, total_empty_rows: &mut usize) -> Result<VariableType> {
        let unknown = r.i32()?;
        let mut dis = 0;
        let mut field_count = 0;
        let mut count = unknown;
        if unknown <= -1 {
            if unknown <= -2 {
                dis = r.i32()?;
            }
            let pos = r.pos();
            field_count = r.u32()?;
            if field_count > i32::MAX as u32 {
                return Err(wolf_format::error::Error::field(
                    "VariableType field count",
                    pos,
                    format!("{field_count} fields does not fit in an int32"),
                ));
            }
            count = field_count as i32;
        }

        let mut config = Vec::new();
        if count > 0 {
            ensure_fits(r, count as usize, 4, "VariableType config")?;
            config = Vec::with_capacity(count as usize);
            for _ in 0..count {
                config.push(r.u32()?);
            }
        }

        let row_count = r.u32()?;
        // Both numeric fields and string length prefixes consume at least four
        // bytes per configured field. An empty config consumes nothing, so cap
        // that case explicitly instead of letting row_count drive allocation.
        const MAX_EMPTY_CONFIG_ROWS: u32 = 65_536;
        if config.is_empty() {
            let Some(next_total) = total_empty_rows.checked_add(row_count as usize) else {
                return Err(wolf_format::error::Error::field(
                    "VariableDatabase rows",
                    r.pos(),
                    format!("cumulative empty-config rows overflow (got {row_count})"),
                ));
            };
            if next_total > MAX_EMPTY_CONFIG_ROWS as usize {
                return Err(wolf_format::error::Error::field(
                    "VariableDatabase rows",
                    r.pos(),
                    format!(
                        "cumulative empty-config rows {next_total} exceeds limit {MAX_EMPTY_CONFIG_ROWS}"
                    ),
                ));
            }
            *total_empty_rows = next_total;
        } else {
            ensure_fits(
                r,
                row_count as usize,
                config.len().saturating_mul(4),
                "VariableType rows",
            )?;
        }
        let mut rows = Vec::with_capacity((row_count as usize).min(4_096));
        for index in 0..row_count {
            rows.push(VariableRow::parse(r, &config, index)?);
        }

        Ok(VariableType {
            unknown,
            dis,
            field_count,
            config,
            row_count,
            rows,
        })
    }
}

impl VariableRow {
    fn parse(r: &mut Reader<'_>, config: &[u32], index: u32) -> Result<VariableRow> {
        let mut fields = Vec::with_capacity(config.len());

        // First pass: every numeric field, in config order.
        for (id, def) in config.iter().enumerate() {
            if *def < 2000 {
                fields.push(VariableField {
                    id: id as u32,
                    value: VariableValue::Number(r.i32()?),
                });
            }
        }

        // Second pass: every textual field, in config order.
        for (id, def) in config.iter().enumerate() {
            if *def >= 2000 {
                fields.push(VariableField {
                    id: id as u32,
                    value: VariableValue::String(mem_data(r, 4)?),
                });
            }
        }

        // The C++ sorts by id, which merges the two passes back into field order.
        fields.sort_by_key(|field| field.id);

        Ok(VariableRow { index, fields })
    }
}

/// Convenience for callers that only want to know how a type is shaped.
impl std::fmt::Display for VariableType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "type(unknown={}, dis={}, fields={}, rows={}, {}+{})",
            self.unknown,
            self.dis,
            self.config.len(),
            self.row_count,
            self.number_field_count(),
            self.string_field_count()
        )
    }
}

// ---- VariableDatabase writer ------------------------------------------

impl VariableType {
    /// Encode one type exactly the way [VariableType::parse] reads it.
    ///
    /// `m_unknown` doubles as the field count when it is positive; when it is
    /// -1 or lower the real count lives in `m_fieldCount`, and `m_dis` is
    /// only present at -2 or lower. Every retail save here stores -2, which is
    /// why the four fields below all round-trip, but the other two shapes are
    /// written too so a hand-built database encodes like the game writes it.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let expected_config = match self.unknown {
            count if count > 0 => count as usize,
            count if count <= -1 => self.field_count as usize,
            _ => 0,
        };
        if self.config.len() != expected_config {
            return Err(Error::field(
                "VariableType config",
                0,
                format!(
                    "m_unknown {:#010X} implies {expected_config} field(s) but {} config word(s) were stored",
                    self.unknown,
                    self.config.len()
                ),
            ));
        }
        let mut out = Vec::with_capacity(8 + self.config.len() * 4 + self.rows.len() * 8);
        push_i32(&mut out, self.unknown);
        if self.unknown <= -1 {
            if self.unknown <= -2 {
                push_i32(&mut out, self.dis);
            }
            push_u32(&mut out, self.field_count);
        }
        for def in &self.config {
            push_u32(&mut out, *def);
        }
        push_u32(&mut out, self.row_count);
        if self.rows.len() != self.row_count as usize {
            return Err(Error::field(
                "VariableType rows",
                out.len(),
                format!(
                    "m_typeDataCount says {} row(s) but {} were stored",
                    self.row_count,
                    self.rows.len()
                ),
            ));
        }
        for (index, row) in self.rows.iter().enumerate() {
            if row.index as usize != index {
                return Err(Error::field(
                    "VariableType row index",
                    out.len(),
                    format!("row {index} claims to be row {}", row.index),
                ));
            }
            row.to_bytes(&mut out, &self.config)?;
        }
        Ok(out)
    }
}

impl VariableRow {
    /// One row: every numeric field in config order, then every textual one.
    ///
    /// [VariableRow::parse] sorts the two passes back together by id, so the
    /// in-memory order is field order while the on-disk order is kind order.
    /// This function therefore walks `config`, not `fields`.
    pub fn to_bytes(&self, out: &mut Vec<u8>, config: &[u32]) -> Result<()> {
        let sorted_refs: Option<Vec<&VariableField>> =
            if self.fields.windows(2).all(|pair| pair[0].id <= pair[1].id) {
                None
            } else {
                let mut refs: Vec<&VariableField> = self.fields.iter().collect();
                refs.sort_by_key(|field| field.id);
                Some(refs)
            };
        let field_at = |idx: usize| -> &VariableField {
            match &sorted_refs {
                None => &self.fields[idx],
                Some(refs) => refs[idx],
            }
        };
        let field_len = self.fields.len();

        let mut seen = vec![false; config.len()];
        let mut cursor = 0usize;
        for (id, def) in config.iter().enumerate() {
            if *def < 2000 {
                let target = id as u32;
                while cursor < field_len && field_at(cursor).id < target {
                    cursor += 1;
                }
                match (cursor < field_len && field_at(cursor).id == target)
                    .then(|| &field_at(cursor).value)
                {
                    Some(VariableValue::Number(value)) => push_i32(out, *value),
                    _ => {
                        return Err(Error::field(
                            "VariableRow number",
                            out.len(),
                            format!("row {} is missing numeric field {id}", self.index),
                        ))
                    }
                }
                seen[id] = true;
            }
        }
        let mut cursor = 0usize;
        for (id, def) in config.iter().enumerate() {
            if *def >= 2000 {
                let target = id as u32;
                while cursor < field_len && field_at(cursor).id < target {
                    cursor += 1;
                }
                match (cursor < field_len && field_at(cursor).id == target)
                    .then(|| &field_at(cursor).value)
                {
                    Some(VariableValue::String(body)) => push_mem_data(out, body, 4)?,
                    _ => {
                        return Err(Error::field(
                            "VariableRow string",
                            out.len(),
                            format!("row {} is missing textual field {id}", self.index),
                        ))
                    }
                }
                seen[id] = true;
            }
        }
        // A field id that the config does not know would be dropped silently by
        // the loop above; refuse instead, so a hand-edited row cannot write a
        // file that parses back with fewer fields than it started with.
        for field in &self.fields {
            let id = field.id as usize;
            if id >= config.len() || !seen[id] {
                return Err(Error::field(
                    "VariableRow field",
                    out.len(),
                    format!(
                        "row {} holds field id {id}, which is not a numeric or textual entry of this type's {} field config",
                        self.index,
                        config.len()
                    ),
                ));
            }
        }
        Ok(())
    }
}

impl VariableDatabase {
    /// Encode the whole segment exactly the way [vardb::parse] reads it.
    ///
    /// The nine retail saves re-encode to their original bytes (see
    /// `tests/rebuild.rs`), which is the proof this mirrors the game.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(5 + self.types.len() * 8);
        push_u8(&mut out, self.unknown);
        push_u32(&mut out, self.type_count);
        if self.types.len() != self.type_count as usize {
            return Err(Error::field(
                "VariableDatabase types",
                out.len(),
                format!(
                    "m_typeCount says {} type(s) but {} were stored",
                    self.type_count,
                    self.types.len()
                ),
            ));
        }
        for kind in &self.types {
            out.extend_from_slice(&kind.to_bytes()?);
        }
        Ok(out)
    }

    /// One type, or None when the index is past the end.
    #[must_use]
    pub fn type_of(&self, type_index: usize) -> Option<&VariableType> {
        self.types.get(type_index)
    }

    /// One row of one type.
    #[must_use]
    pub fn row(&self, type_index: usize, row_index: usize) -> Option<&VariableRow> {
        self.types.get(type_index)?.rows.get(row_index)
    }

    /// The numeric value of one cell, or None when it is out of range, the field
    /// is textual, or the field id is absent.
    #[must_use]
    pub fn number(&self, type_index: usize, row_index: usize, field_index: usize) -> Option<i32> {
        self.row(type_index, row_index)?
            .number(u32::try_from(field_index).ok()?)
    }

    /// The string body of one cell, with the same None rules as
    /// [VariableDatabase::number].
    #[must_use]
    pub fn string(&self, type_index: usize, row_index: usize, field_index: usize) -> Option<&[u8]> {
        self.row(type_index, row_index)?
            .string(u32::try_from(field_index).ok()?)
    }

    /// The string body of one cell decoded the way the game shows it.
    #[must_use]
    pub fn text(&self, type_index: usize, row_index: usize, field_index: usize) -> Option<String> {
        self.string(type_index, row_index, field_index)
            .map(crate::mem_string)
    }

    /// Whether the config entry for this field says "numeric".
    #[must_use]
    pub fn is_number_field(&self, type_index: usize, field_index: usize) -> Option<bool> {
        self.type_of(type_index)?
            .config
            .get(field_index)
            .map(|def| *def < 2000)
    }

    /// Write one numeric cell, adding the field when the id is absent.
    ///
    /// Returns false (and changes nothing) when the type, the row or the field
    /// id does not exist, or when the field is textual -- a wrong-kind write
    /// would be silently dropped by [VariableDatabase::to_bytes], so it is
    /// refused here instead.
    pub fn set_num(
        &mut self,
        type_index: usize,
        row_index: usize,
        field_index: usize,
        value: i32,
    ) -> bool {
        let Some(config_def) = self
            .types
            .get(type_index)
            .and_then(|kind| kind.config.get(field_index))
        else {
            return false;
        };
        if *config_def >= 2000 {
            return false;
        }
        let Some(kind) = self.types.get_mut(type_index) else {
            return false;
        };
        let Some(row) = kind.rows.get_mut(row_index) else {
            return false;
        };
        row.put_field(field_index as u32, VariableValue::Number(value));
        true
    }

    /// Write one textual cell, adding the field when the id is absent.
    ///
    /// The body is stored verbatim, NUL terminator included -- pass the bytes
    /// the game stores, not a bare string. Use [VariableDatabase::set_text] for
    /// the common case where the caller has a &str.
    pub fn set_string(
        &mut self,
        type_index: usize,
        row_index: usize,
        field_index: usize,
        body: &[u8],
    ) -> bool {
        let Some(config_def) = self
            .types
            .get(type_index)
            .and_then(|kind| kind.config.get(field_index))
        else {
            return false;
        };
        if *config_def < 2000 {
            return false;
        }
        let Some(kind) = self.types.get_mut(type_index) else {
            return false;
        };
        let Some(row) = kind.rows.get_mut(row_index) else {
            return false;
        };
        row.put_field(field_index as u32, VariableValue::String(body.to_vec()));
        true
    }

    /// Write one textual cell from a &str, appending the NUL the game stores.
    ///
    /// # Encoding
    ///
    /// A WOLF 2.00 save stores bytes, not Unicode. This game's saves mix two
    /// code pages: CP932 for untouched template text (`"ヒーローさん"` is
    /// `83 71 81 5B ...`) and GBK for everything the fan translation or the
    /// player supplied (`"早泄"` is `D4 E7 D0 B9`, `"没有数据"` is
    /// `C3 BB D3 D0 CA FD BE DD`). Text-only re-encoding cannot tell `"勇者"`
    /// (stored CP932) from the same two hanzi stored as GBK, so an **unchanged**
    /// cell keeps its original body: when `text` is what the existing body
    /// decodes to -- either through the real
    /// [decode_wolf_str](wolf_format::bytes::decode_wolf_str) or through the lossy
    /// UTF-8 read `wolf-game`'s database layer currently uses -- the bytes are
    /// left alone. That is what makes load -> save byte-identical for
    /// untouched cells.
    ///
    /// A genuinely new or changed non-ASCII string is encoded as **GBK**, the
    /// code page of this release's display text (see `docs/milestones/M3_STRING_DECODE.md`),
    /// with a UTF-8 fallback when GBK cannot round-trip the string (a character
    /// GBK does not map, or GBK bytes that [decode_wolf_str](wolf_format::bytes::decode_wolf_str)
    /// would read as valid UTF-8 and therefore mis-decode). ASCII is byte-identical
    /// in all three encodings. Use [VariableDatabase::set_string] for a caller that
    /// already holds the exact bytes.
    pub fn set_text(
        &mut self,
        type_index: usize,
        row_index: usize,
        field_index: usize,
        text: &str,
    ) -> bool {
        // Keep a legacy body while the caller still describes it. Both views the
        // engine can hold are accepted: the real decode (`decode_wolf_str`) and
        // the lossy UTF-8 view `wolf-game`'s database layer produces. Restricting
        // this to bodies that are not valid UTF-8 leaves a UTF-8 body written by
        // an older build of this engine re-encodable to the retail code page.
        let keep = self
            .string(type_index, row_index, field_index)
            .map(|body| {
                let raw = body.strip_suffix(&[0]).unwrap_or(body);
                !raw.is_empty()
                    && std::str::from_utf8(raw).is_err()
                    && (text == wolf_format::bytes::decode_wolf_str(raw)
                        || text == String::from_utf8_lossy(raw).trim_end_matches('\0'))
            })
            .unwrap_or(false);
        if keep {
            return true;
        }
        let body = encode_cell_text(text);
        self.set_string(type_index, row_index, field_index, &body)
    }
}

/// Encode a new textual cell body (NUL terminator included).
///
/// GBK is the fan translation's display encoding; UTF-8 is only used when GBK
/// cannot reproduce the text exactly. See [VariableDatabase::set_text].
fn encode_cell_text(text: &str) -> Vec<u8> {
    let mut body = if text.is_ascii() {
        text.as_bytes().to_vec()
    } else {
        let gbk = wolf_format::gbk::encode(text);
        let (decoded, bad) = wolf_format::gbk::decode(&gbk);
        // The encoder emits '?' for anything the table cannot represent, and a
        // few GBK pairs are also valid UTF-8, which decode_wolf_str would read as
        // the wrong text. Both cases take the UTF-8 fallback so that
        // load(write(x)) reproduces x.
        if !bad && decoded == text && wolf_format::bytes::decode_wolf_str(&gbk) == text {
            gbk
        } else {
            text.as_bytes().to_vec()
        }
    };
    body.push(0);
    body
}

impl VariableRow {
    /// Replace the field with this id, or insert it keeping the id order.
    fn put_field(&mut self, id: u32, value: VariableValue) {
        match self.fields.iter().position(|field| field.id == id) {
            Some(at) => self.fields[at].value = value,
            None => {
                let at = self
                    .fields
                    .iter()
                    .position(|field| field.id > id)
                    .unwrap_or(self.fields.len());
                self.fields.insert(at, VariableField { id, value });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database_with_type(unknown: i32, dis: Option<i32>, config: &[u32], rows: u32) -> Vec<u8> {
        let mut bytes = vec![0u8]; // database unknown byte
        bytes.extend_from_slice(&1u32.to_le_bytes()); // one type
        bytes.extend_from_slice(&unknown.to_le_bytes());
        if unknown <= -2 {
            bytes.extend_from_slice(&dis.unwrap_or(0).to_le_bytes());
        }
        if unknown <= -1 {
            bytes.extend_from_slice(&(config.len() as u32).to_le_bytes());
        }
        for field in config {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
        bytes.extend_from_slice(&rows.to_le_bytes());
        bytes
    }

    #[test]
    fn empty_config_rejects_absurd_row_count() {
        let bytes = database_with_type(-1, None, &[], u32::MAX);
        assert!(parse_bytes(&bytes).is_err());
    }

    #[test]
    fn string_only_config_rejects_absurd_row_count() {
        let bytes = database_with_type(-2, Some(0), &[2000], u32::MAX);
        assert!(parse_bytes(&bytes).is_err());
    }

    #[test]
    fn cumulative_empty_config_rows_across_types_are_bounded() {
        let mut bytes = Vec::with_capacity(805);
        bytes.push(0u8); // database unknown byte
        bytes.extend_from_slice(&100u32.to_le_bytes()); // type_count = 100
        for _ in 0..100 {
            bytes.extend_from_slice(&0i32.to_le_bytes()); // unknown = 0 (empty config)
            bytes.extend_from_slice(&65_536u32.to_le_bytes()); // row_count = 65_536
        }
        assert_eq!(bytes.len(), 805);
        assert!(matches!(
            parse_bytes(&bytes),
            Err(wolf_format::error::Error::Field {
                what: "VariableDatabase rows",
                ..
            })
        ));
    }

    fn bare_type(unknown: i32, field_count: u32, config: Vec<u32>) -> VariableType {
        VariableType {
            unknown,
            dis: 0,
            field_count,
            config,
            row_count: 0,
            rows: Vec::new(),
        }
    }

    #[test]
    fn config_length_must_match_the_unknown_sentinel() {
        let positive = bare_type(2, 0, vec![0, 2000]);
        assert!(positive.to_bytes().is_ok());
        // Positive m_unknown is the field count, so a short config would shift
        // m_typeDataCount and corrupt the rest of the segment.
        let mismatch = bare_type(3, 0, vec![0, 2000]);
        assert!(matches!(
            mismatch.to_bytes(),
            Err(wolf_format::error::Error::Field {
                what: "VariableType config",
                ..
            })
        ));

        let minus_one = bare_type(-1, 1, vec![2000]);
        assert!(minus_one.to_bytes().is_ok());
        let mismatch = bare_type(-1, 2, vec![2000]);
        assert!(mismatch.to_bytes().is_err());
        let mismatch = bare_type(-2, 1, Vec::new());
        assert!(mismatch.to_bytes().is_err());

        // m_unknown == 0 writes no config words, so a non-empty config would be
        // read back as m_typeDataCount.
        let mismatch = bare_type(0, 0, vec![2000]);
        assert!(mismatch.to_bytes().is_err());
    }

    #[test]
    fn row_to_bytes_matches_sorted_and_unsorted_fields_deterministically() {
        let config = vec![0, 2000, 1, 2001];
        let sorted = VariableRow {
            index: 0,
            fields: vec![
                VariableField {
                    id: 0,
                    value: VariableValue::Number(11),
                },
                VariableField {
                    id: 1,
                    value: VariableValue::String(b"hi\0".to_vec()),
                },
                VariableField {
                    id: 2,
                    value: VariableValue::Number(-5),
                },
                VariableField {
                    id: 3,
                    value: VariableValue::String(b"ok\0".to_vec()),
                },
            ],
        };
        let unsorted = VariableRow {
            index: 0,
            fields: vec![
                sorted.fields[3].clone(),
                sorted.fields[1].clone(),
                sorted.fields[2].clone(),
                sorted.fields[0].clone(),
            ],
        };

        let mut a = Vec::new();
        let mut b = Vec::new();
        sorted.to_bytes(&mut a, &config).expect("sorted encode");
        unsorted.to_bytes(&mut b, &config).expect("unsorted encode");
        assert_eq!(a, b);

        // Round-trip through parse to prove numbers-then-strings order.
        let mut r = Reader::new(&a);
        let parsed = VariableRow::parse(&mut r, &config, 0).expect("parse");
        assert_eq!(parsed, sorted);

        // Duplicate id preserves first-occurrence semantics.
        let mut dup = sorted.clone();
        dup.fields.insert(
            0,
            VariableField {
                id: 0,
                value: VariableValue::Number(99),
            },
        );
        let mut c = Vec::new();
        dup.to_bytes(&mut c, &config).expect("dup encode");
        assert_eq!(&c[0..4], &99i32.to_le_bytes());

        // Missing or wrong-kind field still errors.
        let mut wrong = sorted.clone();
        wrong.fields[1].value = VariableValue::Number(7);
        assert!(wrong.to_bytes(&mut Vec::new(), &config).is_err());
        let mut missing = sorted;
        missing.fields.pop();
        assert!(missing.to_bytes(&mut Vec::new(), &config).is_err());
    }
}
