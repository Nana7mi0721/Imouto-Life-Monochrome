//! Cross-check the packaging span scanner against the public parsers.

use std::path::{Path, PathBuf};

use wolf_format::command::Slot;
use wolf_format::commonevent::CommonEventData;
use wolf_format::display_text::{scan_common_event_strings, scan_map_strings};
use wolf_format::mps::Map;

fn data_root() -> PathBuf {
    let raw = std::env::var("WOLF_DATA_ROOT").unwrap_or_else(|_| "work/Data".to_owned());
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        return path;
    }
    let mut base = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    base.pop();
    base.pop();
    base.join(path)
}

fn have_data(root: &Path) -> bool {
    root.join("BasicData").join("CommonEvent.dat").exists()
}

#[test]
fn common_event_spans_match_the_parser() {
    let root = data_root();
    if !have_data(&root) {
        eprintln!("skipping: no data under {}", root.display());
        return;
    }
    let bytes =
        std::fs::read(root.join("BasicData/CommonEvent.dat")).expect("read CommonEvent.dat");
    let parsed = CommonEventData::parse(&bytes).expect("parse CommonEvent.dat");
    let spans = scan_common_event_strings(&bytes).expect("scan CommonEvent.dat");

    let expected: usize = parsed
        .events
        .iter()
        .flat_map(|event| &event.commands)
        .map(|slot| match slot {
            Slot::Command(command) => command.strings.len(),
            Slot::Blank => 0,
        })
        .sum();
    assert_eq!(spans.len(), expected);

    let mut cursor = 0usize;
    for event in &parsed.events {
        for (pc, slot) in event.commands.iter().enumerate() {
            let Slot::Command(command) = slot else {
                continue;
            };
            for (string_index, text) in command.strings.iter().enumerate() {
                let span = &spans[cursor];
                assert_eq!(
                    span.container,
                    wolf_format::display_text::TextContainer::CommonEvent
                );
                assert_eq!(span.event_id, event.id);
                assert_eq!(span.page, None);
                assert_eq!(span.pc, pc);
                assert_eq!(span.opcode, command.opcode);
                assert_eq!(span.string_index, string_index);
                assert_eq!(&span.text, text);
                assert_eq!(
                    span.display,
                    matches!(command.opcode, 101 | 102 | 122)
                        || (command.opcode == 150 && text_picture(command) && string_index == 0)
                );
                cursor += 1;
            }
        }
    }
    assert_eq!(cursor, spans.len());

    for (event_id, pc, string_index, len_offset) in [
        (247, 373, 0, 1_347_366),
        (250, 287, 0, 1_488_339),
        (250, 439, 2, 1_491_911),
        (257, 58, 3, 1_554_756),
        (259, 2542, 0, 1_675_157),
        (280, 11, 0, 1_933_979),
        (280, 15, 0, 1_934_153),
        (301, 241, 0, 2_150_757),
        (303, 531, 0, 2_182_034),
    ] {
        let span = spans
            .iter()
            .find(|span| {
                span.event_id == event_id && span.pc == pc && span.string_index == string_index
            })
            .expect("target span exists");
        assert_eq!(span.len_offset, len_offset);
        assert!(span.display, "target opcode must be display text");
    }
}

fn text_picture(command: &wolf_format::command::Command) -> bool {
    let Some(head) = command.params.get(..4) else {
        return false;
    };
    let head = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    (head >> 4) & 0x07 == 2
}

#[test]
fn map_spans_match_the_parser() {
    let root = data_root();
    if !have_data(&root) {
        eprintln!("skipping: no data under {}", root.display());
        return;
    }
    let mut maps: Vec<PathBuf> = std::fs::read_dir(root.join("MapData"))
        .expect("read MapData")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("mps"))
        })
        .collect();
    maps.sort();

    let mut total = 0usize;
    for path in maps {
        let bytes = std::fs::read(&path).expect("read .mps");
        let map = Map::parse(&bytes).expect("parse .mps");
        let spans = scan_map_strings(&bytes).expect("scan .mps");
        let expected: usize = map
            .events
            .iter()
            .flat_map(|event| &event.pages)
            .flat_map(|page| &page.commands)
            .map(|slot| match slot {
                Slot::Command(command) => command.strings.len(),
                Slot::Blank => 0,
            })
            .sum();
        assert_eq!(
            spans.len(),
            expected,
            "span count mismatch for {}",
            path.display()
        );
        total += spans.len();
    }
    println!("map command strings scanned: {total}");
}

#[test]
fn high_specificity_repair_hits_only_the_audited_display_strings() {
    let root = data_root();
    if !have_data(&root) {
        return;
    }
    let common =
        std::fs::read(root.join("BasicData/CommonEvent.dat")).expect("read CommonEvent.dat");
    let common_spans = scan_common_event_strings(&common).expect("scan CommonEvent.dat");
    let mut repaired = Vec::new();
    let mut op250_repaired = 0usize;
    for span in &common_spans {
        let raw = payload(&common, span);
        if wolf_format::bytes::repair_wolf_str(raw).is_some() {
            if span.opcode == 250 {
                op250_repaired += 1;
            }
            if span.display {
                repaired.push((span.event_id, span.pc, span.string_index, span.opcode));
            }
        }
    }
    assert_eq!(op250_repaired, 0);
    assert_eq!(
        repaired,
        vec![
            (247, 373, 0, 101),
            (250, 287, 0, 102),
            (250, 439, 2, 102),
            (257, 58, 3, 102),
            (259, 2542, 0, 101),
        ]
    );

    let mut maps: Vec<PathBuf> = std::fs::read_dir(root.join("MapData"))
        .expect("read MapData")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mps"))
        })
        .collect();
    maps.sort();
    for path in maps {
        let bytes = std::fs::read(&path).expect("read .mps");
        let spans = scan_map_strings(&bytes).expect("scan .mps");
        assert!(
            spans
                .iter()
                .filter(|span| span.display)
                .all(|span| wolf_format::bytes::repair_wolf_str(payload(&bytes, span)).is_none()),
            "unexpected map repair in {}",
            path.display()
        );
    }
}

fn payload<'a>(data: &'a [u8], span: &wolf_format::display_text::CommandTextSpan) -> &'a [u8] {
    let length = u32::from_le_bytes(
        data[span.len_offset..span.len_offset + 4]
            .try_into()
            .expect("length word"),
    ) as usize;
    let raw = &data[span.len_offset + 4..span.len_offset + 4 + length];
    let end = raw.iter().position(|&byte| byte == 0).unwrap_or(raw.len());
    &raw[..end]
}
