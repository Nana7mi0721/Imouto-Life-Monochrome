//! Exact byte spans for every string in common-event and map command streams.
//!
//! The regular parsers deliberately expose only decoded values. Packaging-time
//! text cleanup needs the original `t_str` location so it can replace one string
//! without rebuilding a whole container. This scanner follows the same layouts
//! as [`crate::commonevent`] and [`crate::mps`], records every command string,
//! and marks the four display opcodes the cleanup pipeline may touch.

use crate::bytes::Reader;
use crate::command::{RouteData, Slot};
use crate::error::{Error, Result};
use crate::generation::WolfGeneration;

/// Container that owns a command string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextContainer {
    /// `BasicData/CommonEvent.dat`.
    CommonEvent,
    /// One `MapData/*.mps` file.
    Map,
}

/// One command string and its exact on-disk location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandTextSpan {
    /// Source container kind.
    pub container: TextContainer,
    /// Common-event id, or map-event id.
    pub event_id: u32,
    /// Page index for a map event; `None` for a common event.
    pub page: Option<usize>,
    /// Command index within the owning command list.
    pub pc: usize,
    /// Command opcode.
    pub opcode: u32,
    /// String index within the command.
    pub string_index: usize,
    /// Byte offset of the `t_str` length word.
    pub len_offset: usize,
    /// Whole on-disk `t_str` chunk length (`4 + declared_length`).
    pub total_len: usize,
    /// Decoded value.
    pub text: String,
    /// True for `101` messages, `102`/`122` choice strings, and `150` text pictures.
    pub display: bool,
}

impl CommandTextSpan {
    /// Byte range occupied by this `t_str` in the source file.
    #[must_use]
    pub fn range(&self) -> std::ops::Range<usize> {
        self.len_offset..self.len_offset + self.total_len
    }
}

/// Scan every inline command string in a `CommonEvent.dat` image.
pub fn scan_common_event_strings(data: &[u8]) -> Result<Vec<CommandTextSpan>> {
    let mut r = Reader::new(data);
    r.expect(
        &crate::commonevent::CommonEventData::MAGIC,
        "CommonEvent.dat magic",
    )?;
    let version_header = r.u8()?;
    let generation = WolfGeneration::require_version_header(
        version_header,
        "CommonEvent.dat version_header",
        r.pos() - 1,
    )?;
    r.expect(
        &crate::commonevent::CommonEventData::MAGIC_TYPE,
        "CommonEvent.dat type suffix",
    )?;
    let _version = r.u8()?;
    let count = r.u32()? as usize;
    if count > r.remaining() / 8 {
        return Err(Error::field(
            "CommonEvent.dat event count",
            r.pos() - 4,
            format!("{count} events do not fit in {} bytes", r.remaining()),
        ));
    }

    let mut out = Vec::new();
    for _ in 0..count {
        scan_common_event(&mut r, &mut out)?;
    }
    let footer = r.u8()?;
    let want_footer = generation.commonevent_footer();
    if footer != want_footer {
        return Err(Error::magic(
            "CommonEvent.dat footer",
            r.pos() - 1,
            &[footer],
            &[want_footer],
        ));
    }
    skip_zero_padding(&mut r)?;
    Ok(out)
}

fn scan_common_event(r: &mut Reader<'_>, out: &mut Vec<CommandTextSpan>) -> Result<()> {
    use crate::commonevent::CommonEventData;

    r.expect_u8(CommonEventData::EVENT_START, "common event start marker")?;
    let event_id = r.u32()?;
    let _raw_condition = r.u8()?;
    let _condition_variable = r.u32()?;
    let _condition_value = r.u32()?;
    let _arg_num_count = r.u8()?;
    let _arg_str_count = r.u8()?;
    let _title = r.t_str()?;

    let line_count = r.u32()? as usize;
    if line_count > r.remaining() / 3 {
        return Err(Error::field(
            "common event line count",
            r.pos() - 4,
            format!(
                "event {event_id} declares {line_count} lines but only {} bytes remain",
                r.remaining()
            ),
        ));
    }
    for pc in 0..line_count {
        let (slot, spans) = Slot::read_with_spans(r)?;
        let text_picture = is_text_picture(&slot);
        for span in spans {
            out.push(command_span(
                TextContainer::CommonEvent,
                event_id,
                None,
                pc,
                span,
                text_picture,
            ));
        }
    }

    r.expect(&CommonEventData::UNKNOWN_4, "common event unknown4")?;
    let _memo = r.t_str()?;
    r.expect_u8(CommonEventData::SEP_1, "common event separator 1")?;
    skip_t_str_array(r)?;

    let arg_page_count = r.u32()? as usize;
    r.skip(arg_page_count)?;
    let string_page_count = r.u32()? as usize;
    for _ in 0..string_page_count {
        skip_t_str_array(r)?;
    }
    let value_page_count = r.u32()? as usize;
    for _ in 0..value_page_count {
        r.t_u32_array()?;
    }
    r.t_i32_array()?;

    r.expect_u8(CommonEventData::SEP_2, "common event separator 2")?;
    let _color = r.u32()?;
    for _ in 0..CommonEventData::SELF_VARIABLE_SLOTS {
        r.t_str_bytes()?;
    }
    r.expect_u8(CommonEventData::SEP_3, "common event separator 3")?;
    r.expect(&CommonEventData::UNKNOWN_4, "common event unknown5")?;
    r.expect_u8(CommonEventData::SEP_4, "common event separator 4")?;
    r.t_str_bytes()?;
    let _return_value_id = r.u32()?;
    r.expect_u8(CommonEventData::SEP_4, "common event separator 5")?;
    Ok(())
}

/// Scan every inline command string in one `.mps` image.
pub fn scan_map_strings(data: &[u8]) -> Result<Vec<CommandTextSpan>> {
    use crate::mps::Map;

    let mut r = Reader::new(data);
    r.expect(&Map::MAGIC, "map magic")?;
    let _version_header = r.u8()?;
    r.expect(&Map::MAGIC2, "map magic2")?;
    let unknown1 = r.u32()?;
    if unknown1 != Map::UNKNOWN1 {
        return Err(Error::field(
            "map unknown1",
            r.pos() - 4,
            format!("expected {}, got {unknown1}", Map::UNKNOWN1),
        ));
    }
    let version = r.u8()?;
    if !Map::VERSIONS.contains(&version) {
        return Err(Error::field(
            "map version",
            r.pos() - 1,
            format!("unsupported map version 0x{version:02X}"),
        ));
    }
    let _name = r.t_str()?;
    let _tileset_index = r.u32()?;
    let width = r.u32()?;
    let height = r.u32()?;
    let event_count = r.u32()? as usize;
    if event_count > r.remaining() / 8 {
        return Err(Error::field(
            "map event count",
            r.pos() - 4,
            format!("{event_count} events do not fit in {} bytes", r.remaining()),
        ));
    }

    let first_pixel = r.u32()?;
    if first_pixel != Map::EMPTY_TILE {
        if width == 0 || height == 0 {
            return Err(Error::field(
                "map size",
                r.pos().saturating_sub(16),
                format!("tile block present but map size is {width}x{height}"),
            ));
        }
        let pixels = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|words| words.checked_mul(crate::mps::LAYER_COUNT as u64))
            .ok_or_else(|| {
                Error::field(
                    "map size",
                    r.pos().saturating_sub(16),
                    "tile block word count overflows u64",
                )
            })?;
        let remaining_words = pixels.saturating_sub(1);
        if remaining_words > (r.remaining() / 4) as u64 {
            let want = usize::try_from(remaining_words)
                .ok()
                .and_then(|words| words.checked_mul(4))
                .unwrap_or(usize::MAX);
            return Err(Error::eof(r.pos(), want, r.remaining()));
        }
        let skip_bytes = usize::try_from(remaining_words)
            .ok()
            .and_then(|words| words.checked_mul(4))
            .ok_or_else(|| Error::field("map size", r.pos(), "tile block size overflows usize"))?;
        r.skip(skip_bytes)?;
    }

    let mut out = Vec::new();
    let mut found = 0usize;
    while !r.at_end() && r.peek_u8()? == Map::EVENT_MAGIC {
        scan_map_event(&mut r, &mut out)?;
        found += 1;
    }
    if found != event_count {
        return Err(Error::field(
            "map event count",
            r.pos(),
            format!("header declares {event_count} events, found {found}"),
        ));
    }
    let footer = r.u8()?;
    if footer != Map::FOOTER {
        return Err(Error::magic(
            "map footer",
            r.pos() - 1,
            &[footer],
            &[Map::FOOTER],
        ));
    }
    skip_zero_padding(&mut r)?;
    Ok(out)
}

fn scan_map_event(r: &mut Reader<'_>, out: &mut Vec<CommandTextSpan>) -> Result<()> {
    use crate::mps::Map;

    r.expect_u8(Map::EVENT_MAGIC, "map event magic")?;
    let magic2 = r.u32()?;
    if magic2 != Map::EVENT_MAGIC2 {
        return Err(Error::field(
            "map event magic2",
            r.pos() - 4,
            format!("expected {}, got {magic2}", Map::EVENT_MAGIC2),
        ));
    }
    let event_id = r.u32()?;
    let _name = r.t_str()?;
    let _x = r.u32()?;
    let _y = r.u32()?;
    let page_count = r.u32()? as usize;
    let separator = r.u32()?;
    if separator != Map::EVENT_SEPARATOR {
        return Err(Error::field(
            "map event separator",
            r.pos() - 4,
            format!("expected {}, got {separator}", Map::EVENT_SEPARATOR),
        ));
    }
    if page_count > r.remaining() / 8 {
        return Err(Error::field(
            "map event page count",
            r.pos() - 8,
            format!("{page_count} pages do not fit in {} bytes", r.remaining()),
        ));
    }
    for page in 0..page_count {
        scan_map_page(r, event_id, page, out)?;
    }
    r.expect_u8(Map::EVENT_FOOTER, "map event footer")?;
    Ok(())
}

fn scan_map_page(
    r: &mut Reader<'_>,
    event_id: u32,
    page: usize,
    out: &mut Vec<CommandTextSpan>,
) -> Result<()> {
    use crate::mps::Map;

    r.expect_u8(Map::PAGE_MAGIC, "map page magic")?;
    let _graphic_chip_id = r.u32()?;
    let _graphic = r.t_str()?;
    let _direction = r.u8()?;
    let _frame = r.u8()?;
    let _opacity = r.u8()?;
    let _display_type = r.u8()?;
    let _trigger = r.u8()?;
    r.skip(4)?;
    r.skip(4 * 4)?;
    r.skip(4 * 4)?;
    let _route = RouteData::read(r)?;

    let command_count = r.u32()? as usize;
    if command_count > r.remaining() / 3 {
        return Err(Error::field(
            "map page command count",
            r.pos() - 4,
            format!(
                "{command_count} commands do not fit in {} bytes",
                r.remaining()
            ),
        ));
    }
    for pc in 0..command_count {
        let (slot, spans) = Slot::read_with_spans(r)?;
        let text_picture = is_text_picture(&slot);
        for span in spans {
            out.push(command_span(
                TextContainer::Map,
                event_id,
                Some(page),
                pc,
                span,
                text_picture,
            ));
        }
    }

    let features = r.u32()?;
    let _shadow_graphic = r.u8()?;
    let _collision_width = r.u8()?;
    let _collision_height = r.u8()?;
    if features > 3 {
        r.skip(1)?;
    }
    let footer = r.u8()?;
    if footer != Map::PAGE_FOOTER {
        let tolerated = footer == Map::PAGE_FOOTER_TOLERATED
            && (r.at_end() || matches!(r.peek_u8()?, Map::EVENT_FOOTER | Map::PAGE_MAGIC));
        if !tolerated {
            return Err(Error::magic(
                "map page footer",
                r.pos() - 1,
                &[footer],
                &[Map::PAGE_FOOTER],
            ));
        }
    }
    Ok(())
}

fn command_span(
    container: TextContainer,
    event_id: u32,
    page: Option<usize>,
    pc: usize,
    span: crate::command::CommandStringSpan,
    text_picture: bool,
) -> CommandTextSpan {
    let display = match span.opcode {
        101 | 102 | 122 => true,
        150 => span.string_index == 0 && text_picture,
        _ => false,
    };
    CommandTextSpan {
        container,
        event_id,
        page,
        pc,
        opcode: span.opcode,
        string_index: span.string_index,
        len_offset: span.len_offset,
        total_len: span.total_len,
        text: span.text,
        display,
    }
}

/// `150`'s kind nibble is `(head >> 4) & 7`; kind 2 is a text picture.
fn is_text_picture(slot: &Slot) -> bool {
    let Slot::Command(command) = slot else {
        return false;
    };
    if command.opcode != 150 {
        return false;
    }
    let Some(head) = command.params.get(..4) else {
        return false;
    };
    let head = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    (head >> 4) & 0x07 == 2
}

fn skip_t_str_array(r: &mut Reader<'_>) -> Result<()> {
    let count = r.u32()? as usize;
    if count > r.remaining() / 4 {
        return Err(Error::field(
            "t_str_array count",
            r.pos() - 4,
            format!("{count} strings do not fit in {} bytes", r.remaining()),
        ));
    }
    for _ in 0..count {
        r.t_str_bytes()?;
    }
    Ok(())
}

fn skip_zero_padding(r: &mut Reader<'_>) -> Result<()> {
    while !r.at_end() {
        if r.u8()? != 0 {
            return Err(Error::trailing(r.pos() - 1, r.remaining() + 1));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mps::Map;

    fn minimal_map(width: u32, height: u32, first_pixel: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&Map::MAGIC);
        bytes.push(0x55);
        bytes.extend_from_slice(&Map::MAGIC2);
        bytes.extend_from_slice(&Map::UNKNOWN1.to_le_bytes());
        bytes.push(0x66);
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&first_pixel.to_le_bytes());
        bytes.push(Map::FOOTER);
        bytes
    }

    #[test]
    fn overflowing_map_dimensions_are_an_error_not_a_panic() {
        let bytes = minimal_map(u32::MAX, u32::MAX, 1);
        assert!(scan_map_strings(&bytes).is_err());
    }

    #[test]
    fn a_zero_dimension_map_cannot_carry_a_tile_block() {
        for (width, height) in [(0, 5), (5, 0), (0, 0)] {
            let bytes = minimal_map(width, height, 1);
            assert!(
                scan_map_strings(&bytes).is_err(),
                "{width}x{height} with a tile block must be rejected"
            );
        }
    }
}
