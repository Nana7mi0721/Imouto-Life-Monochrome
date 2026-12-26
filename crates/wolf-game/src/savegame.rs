//! Loading a WOLF save file into the live game state.
//!
//! The save layout facts this module relies on were measured against the nine retail
//! saves shipped with this game (see docs/SAVE_SPEC.md §10):
//!
//! * \`SavePart3.row_words\` row 0 is the 800 normal variables (\`2000000+n\`).
//! * \`SavePart2.vars3_21[0]\` is the playtime in frames.
//! * \`SavePart2.vars3_21[9]/[10]\` are Sys3/Sys4, the choice-window anchor.
//! * \`SavePart5.events\` is the PICTURE table: \`var1\` is the picture number and every
//!   field needed to redraw the slot is present. That is what makes a loaded save look
//!   like the frame the player saved on instead of an empty screen.
//!
//! The one part that is not a plain copy is the text of a text picture: \`md1\` stores
//! it as a byte stream where \`01 <len> <len-1 bytes>\` is a style escape. Only the
//! escapes this game's save files actually contain are decoded (see [decode_picture_text]).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use wolf_format::mps::Map;
use wolf_format::tileset::TileSet;
use wolf_save::part1::SavePart1_1_1;
use wolf_save::part5::{SavePart5, SavePart5_1};
use wolf_save::{SaveFile, SavePart1, SavePart1_1};

use crate::game::Game;
use crate::picture::{Picture, PictureKind, Screen};

/// What a load restored, for the CLI to print and tests to assert.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedSave {
    /// Whether the file's stored checksum matched the decrypted body.
    ///
    /// A mismatch is reported to the host as a warning but never blocks the load:
    /// the parser is deliberately tolerant so a damaged save can still be
    /// inspected or recovered.
    pub checksum_valid: bool,
    /// Pictures rebuilt from \`SavePart5\`.
    pub pictures: usize,
    /// Normal variables copied out of \`SavePart3\` row 0.
    pub normal_vars: usize,
    /// Normal string variables copied out of \`SavePart3.mds1\`.
    pub normal_strings: usize,
    /// Playtime in frames, from \`SavePart2.vars3_21[0]\`.
    pub playtime_frames: u32,
    /// Choice-window anchor from \`SavePart2.vars3_21[9]/[10]\`.
    pub choice_anchor: (i32, i32),
}

/// Reads and decrypts one save file.
pub fn read_save(path: &Path) -> Result<SaveFile, String> {
    let bytes =
        std::fs::read(path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    SaveFile::parse(&bytes).map_err(|err| format!("cannot parse {}: {err}", path.display()))
}

/// Writes `bytes` to `path` atomically, keeping the previous valid save as
/// the sibling `.prev` file when `keep_previous` is set.
///
/// The target must name a file inside a non-empty parent directory, which is
/// created when missing. The payload goes through a unique sibling `.tmp`
/// file that is flushed with `sync_all` and renamed over `path`, so an
/// interrupted write never leaves a torn slot or a stray temp file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8], keep_previous: bool) -> std::io::Result<()> {
    validate_target(path)?;
    if keep_previous {
        // A damaged or missing slot is not a useful backup, so an existing
        // `.prev` survives until a valid save replaces the slot again.
        let _ = backup_existing_save(path);
    }
    replace_file_atomically(path, bytes)
}

/// Encrypts and writes one save file, creating `Save/` when needed.
pub fn write_save(path: &Path, save: &SaveFile) -> Result<(), String> {
    let bytes = save
        .to_bytes()
        .map_err(|err| format!("cannot encode {}: {err}", path.display()))?;
    write_atomic(path, &bytes, true)
        .map_err(|err| format!("cannot write {}: {err}", path.display()))
}

/// The rolling backup next to a save slot.
#[must_use]
pub fn previous_save_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map_or_else(
        || std::ffi::OsString::from("save"),
        std::ffi::OsStr::to_os_string,
    );
    name.push(".prev");
    path.with_file_name(name)
}

/// Copies a valid existing slot to its `.prev` sibling.
///
/// The caller keeps writing the new save when this fails: losing the backup is
/// less harmful than losing the save the player explicitly requested.
fn backup_existing_save(path: &Path) -> std::io::Result<()> {
    let Ok(bytes) = std::fs::read(path) else {
        return Ok(());
    };
    if !matches!(SaveFile::parse(&bytes), Ok(save) if save.checksum_ok()) {
        return Ok(());
    }
    replace_file_atomically(&previous_save_path(path), &bytes)
}

/// True when the sibling `.prev` exists, parses as a WOLF save, and passes checksum.
#[must_use]
pub fn has_valid_previous_save(path: &Path) -> bool {
    let backup = previous_save_path(path);
    std::fs::read(&backup)
        .map(|bytes| matches!(SaveFile::parse(&bytes), Ok(save) if save.checksum_ok()))
        .unwrap_or(false)
}

/// Restores the `.prev` sibling over `path` after validating its checksum.
///
/// The damaged slot is not copied into `.prev`, so repeated recovery attempts
/// keep working even when the new write fails.
pub fn recover_previous_save(path: &Path) -> Result<(), String> {
    let backup = previous_save_path(path);
    let bytes = std::fs::read(&backup)
        .map_err(|err| format!("cannot read backup {}: {err}", backup.display()))?;
    if !matches!(SaveFile::parse(&bytes), Ok(save) if save.checksum_ok()) {
        return Err(format!(
            "backup {} is invalid or failed checksum verification",
            backup.display()
        ));
    }
    write_atomic(path, &bytes, false)
        .map_err(|err| format!("cannot restore {}: {err}", path.display()))
}

/// Validates the destination and makes sure its parent directory exists.
fn validate_target(path: &Path) -> std::io::Result<()> {
    if path.file_name().is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path has no file name",
        ));
    }
    let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path has no parent directory",
        ));
    };
    std::fs::create_dir_all(parent)
}

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A unique sibling `.tmp` path in the destination's own directory.
fn unique_temp_path(path: &Path) -> std::io::Result<PathBuf> {
    let Some(file_name) = path.file_name() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path has no file name",
        ));
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut name = std::ffi::OsString::from(".");
    name.push(file_name);
    name.push(format!(".{}.{nanos}.{sequence}.tmp", std::process::id()));
    Ok(path.with_file_name(name))
}

/// Writes `bytes` to a fresh temp sibling, flushes it, then renames it over `path`.
fn replace_file_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = unique_temp_path(path)?;
    let result = (|| -> std::io::Result<()> {
        {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        std::fs::rename(&temp, path)
    })();
    if let Err(err) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    #[cfg(unix)]
    sync_parent_dir(path);
    Ok(())
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) {
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if let Ok(handle) = std::fs::File::open(dir) {
        // Best-effort directory entry durability after rename; filesystems
        // that reject directory fsync (EINVAL, EROFS, EPERM, Unsupported)
        // must not turn a completed save into an error.
        let _ = handle.sync_all();
    }
}

/// A `220` request that needs the whole `Game`, not just its picture layer.
///
/// The interpreter borrows `Game` field by field while it runs, so a full save
/// load is queued here and applied by [`crate::game::Game::frame`] immediately
/// after the VM step that asked for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveRequest {
    /// Load the given file into the live game.
    Load(std::path::PathBuf),
    /// Write the live game state to the given file.
    Save(std::path::PathBuf),
}

/// Parses \`path\` and applies it to \`game\`.
pub fn load_into(game: &mut Game, path: &Path) -> Result<LoadedSave, String> {
    let bytes =
        std::fs::read(path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let save =
        SaveFile::parse(&bytes).map_err(|err| format!("cannot parse {}: {err}", path.display()))?;
    let loaded = apply(game, &save);
    if !loaded.checksum_valid {
        let message = format!(
            "SaveChecksum: {} has a mismatched checksum (stored {}, computed {}); loaded anyway",
            path.display(),
            save.stored_checksum,
            save.computed_checksum
        );
        *game.diagnostics.entry(message).or_insert(0) += 1;
    }
    Ok(loaded)
}

/// Applies an already parsed save. Kept separate so tests can build a \`SaveFile\` in memory.
pub fn apply(game: &mut Game, save: &SaveFile) -> LoadedSave {
    game.ce258_running = false;
    game.auto_saved_frames = 0;
    // A load starts a different conversation; the M5-F transcript belongs to the scene
    // the player was in, not to the variables the save replaces. Transient prompts,
    // tint and transition belong to the previous scene too.
    game.clear_message_history();
    game.clear_transient_prompts();
    game.clear_text_cache();
    game.clear_map_requests();
    // Runtime database mutations from the previous session must not survive into a
    // slot that never carried them; the saved database below is the complete overlay.
    game.reset_runtime_databases();

    let mut loaded = LoadedSave {
        checksum_valid: save.checksum_ok(),
        ..LoadedSave::default()
    };

    // Keep the save we loaded from as the template for the next save_to: it carries the
    // full runtime variable database (vardb, ~84 KB in SaveData01) plus the current map
    // snapshot / object tables. Without this, save_to would rebuild from System.sav and
    // drop the whole vardb overlay, drifting every runtime-250 database cell on reload.
    game.base_save = Some(save.clone());

    // Normal variables: Part3 row 0 is the block for 2000000+n. Use the row-span API
    // (SavePart3::normal_var) rather than the flattened row_words run: row_words packs
    // every row back to back, so walking it would spill the first words of rows 1..N
    // into variable indices past row 0's length. The engine's Variables bank stores
    // normal variables at index 0, not at the 2_000_000 magic base.
    let mut index = 0;
    while let Some(value) = save.part3.normal_var(index) {
        game.vm.vars.set(index, value);
        index += 1;
    }
    loaded.normal_vars = index;

    // Normal string variables live in SavePart3.mds1: the retail saves carry ten of
    // them (the first is the hero's display name after character creation, the last
    // the save-thumbnail path). They were never loaded, so a saved name reverted to
    // whatever the live variable happened to hold.
    for (index, body) in save.part3.mds1.iter().enumerate() {
        let text = decode_save_text(strip_nul(body));
        game.vm.vars.set_str(index, &text);
    }
    loaded.normal_strings = save.part3.mds1.len();

    // Common-event self variables are owned by the event, not by a coroutine. Every
    // shipped save stores 100 numeric slots and 5 string slots for all 350 events.
    game.vm.vars.common_self.clear();
    let events = save
        .part3
        .list_counts
        .len()
        .max(save.part3.slot_counts.len());
    for event in 0..events {
        let event = event as u32;
        let mut bank = wolf_vm::vars::EventSelfVars::new();
        for slot in 0..wolf_vm::vars::EVENT_SELF_SLOTS {
            if let Some(value) = save.part3.self_var(event, slot) {
                bank.set(slot, value);
            }
        }
        for slot in 0..wolf_vm::vars::EVENT_SELF_STRINGS {
            if let Some(body) = save.part3.self_string_bytes(event, slot) {
                let text = decode_save_text(strip_nul(body));
                bank.set_str(slot, &text);
            }
        }
        game.vm.vars.common_self.insert(event, bank);
    }
    // Running engine/menu coroutines predate the load; give them the restored banks
    // too, so their eventual end cannot write stale values back over the save.
    game.vm.restore_common_self();

    // The variable database travels inside the save. Character creation writes the
    // player name into CDataBase type 0 row 12, and the HUD reads it back through
    // opcode 250, so a load must overlay it before the first frame is drawn.
    game.databases.apply_saved_database(&save.vardb);

    // Choice-window anchor. Sys3/Sys4 are absolute screen pixels (docs/OPCODE_102.md §4.2).
    let sys3 = save.part2.vars3_21.get(9).copied().unwrap_or(512) as i32;
    let sys4 = save.part2.vars3_21.get(10).copied().unwrap_or(240) as i32;
    game.vm.vars.set_sys(3, sys3);
    game.vm.vars.set_sys(4, sys4);
    loaded.choice_anchor = (sys3, sys4);

    // Playtime is the first word of SavePart2's variable tail.
    loaded.playtime_frames = save.part2.vars3_21.first().copied().unwrap_or(0);
    game.set_playtime_frames(loaded.playtime_frames);
    // The retail seed lives in SavePart3 word 1, but this port deliberately
    // derives a local seed from playtime instead so repeated S/L can reroll.
    // This keeps one save deterministic in the default path; a live session
    // (`WOLF_LIVE_RNG`) mixes fresh entropy and draws differently each load.
    game.vm
        .rng
        .set_cursor_with_live(loaded.playtime_frames as usize, game.live_rng_enabled());

    // The running BGM is part of the save. Restore it before the picture layer so the
    // first frame after a load already has the right track (and so a script that only
    // tweaks the volume keeps playing instead of restarting silence).
    game.current_bgm = save.part2.bgm.as_ref().and_then(|bgm| {
        let path = decode_save_text(strip_nul(&bgm.path1));
        if path.is_empty() {
            None
        } else {
            Some((path, bgm.vars75_77[0] as i32))
        }
    });
    if let Some((file, volume)) = game.current_bgm.clone() {
        game.dispatch_sound_command(wolf_vm::SoundCmd {
            channel: wolf_vm::SoundChannel::Bgm,
            action: wolf_vm::SoundAction::Play,
            file,
            volume,
            frames: 0,
            pitch: 100,
        });
    } else {
        game.dispatch_sound_command(wolf_vm::SoundCmd {
            channel: wolf_vm::SoundChannel::Bgm,
            action: wolf_vm::SoundAction::Stop,
            file: String::new(),
            volume: 0,
            frames: 0,
            pitch: 100,
        });
    }
    // BGS is scene-local ambience (rain, wind, room tone) and the save carries no
    // ambience block, so the previous scene's loop has to be stopped explicitly or it
    // keeps playing under the loaded scene.
    game.dispatch_sound_command(wolf_vm::SoundCmd {
        channel: wolf_vm::SoundChannel::Bgs,
        action: wolf_vm::SoundAction::Stop,
        file: String::new(),
        volume: 0,
        frames: 0,
        pitch: 100,
    });

    // Rebuild the picture layer. The save stores every live slot, including hidden ones
    // and whole-screen layers with negative numbers, so a wholesale replacement is right.
    game.screen.clear();
    for record in &save.part5.events {
        if let Some(picture) = picture_from_record(record) {
            game.screen.insert(picture);
        }
    }
    loaded.pictures = game.screen.len();

    // Sync raid HUD edge tracking against the restored variables so every load
    // path (`Game::load_save`, opcode `220`, and direct `apply`) starts from
    // the loaded session's baseline instead of firing a stale falling edge.
    crate::raid_cleanup::reset_raid_hud_state(game);

    loaded
}

/// Rebuilds one picture from its \`SavePart5_1\` record, or \`None\` for an empty slot.
#[must_use]
pub fn picture_from_record(record: &SavePart5_1) -> Option<Picture> {
    let number = record.var1 as i32;
    let name = {
        // File / window names are ASCII paths in every shipped save, but the Chinese
        // fan translation stores display strings in GBK, so decode defensively with
        // the same CP932/GBK detector every other data string uses.
        decode_save_text(strip_nul(&record.md1))
    };
    let mut picture = Picture::new(number);

    // var5 is the text flag and var6 the window flag in every record of all nine saves.
    if record.var5 == 1 {
        picture.kind = PictureKind::Text;
        picture.text = decode_picture_text(&record.md1);
        // Keep the stream the text came from. Retail saves contain escape spellings
        // the canonical encoder does not emit (`01 02 20`, two spellings of a font
        // size), so an untouched picture must be written back verbatim; see
        // picture_to_record.
        picture.retained_text = Some((picture.text.clone(), record.md1.clone()));
    } else {
        // A FileString / WindowString picture takes its name from a string variable;
        // when that variable is empty the record carries an empty name. Keep the
        // record anyway: it is an invisible slot, but dropping it would change the
        // live picture count on a save/load round trip. The renderer skips an empty
        // file, and a window with an empty name falls back to the engine skin.
        picture.kind = if record.var6 == 1 {
            PictureKind::WindowFile
        } else {
            PictureKind::File
        };
        picture.file = name;
    }

    let v = &record.vars7_18;
    picture.x = v[0] as i32;
    picture.y = v[1] as i32;
    picture.opacity = v[5] as i32;
    picture.blend = v[6] as i32;
    // [8] is how long the last fade-in took, not a fade still in progress. A loaded
    // picture must appear at full strength on the first frame (retail Save/save1.jpg
    // shows the policy panel at 100%, while its record still carries fade = 10).
    picture.fade = 0;
    // [9]/[10] are the horizontal/vertical scale in percent. They are equal for a
    // uniform draw, but the HUD action-bar fill stores (62, 100): the width follows
    // the percentage while the height stays full. A zero scale is a real hidden
    // picture (the fill is stored as 0 when empty), not a missing field.
    picture.scale = v[9] as i32;
    picture.scale_y = v[10] as i32;
    let w = v[2] as i32;
    let h = v[3] as i32;
    if record.var6 == 1 {
        if w > 1 && h > 1 {
            picture.window = Some((w, h));
        }
    } else if record.var5 != 1 {
        // For a file picture the same two words are the sprite-sheet grid: a standing
        // character is one PNG holding a whole wardrobe (6 x 2 for stand_imouto_paja2),
        // and [4] is the one-based cell to show. Retail save 92's 7 x 1 eye strip with
        // pattern 7 is what proves the count starts at one.
        let columns = u32::try_from(w).unwrap_or(1).max(1);
        let rows = u32::try_from(h).unwrap_or(1).max(1);
        picture.split = (columns, rows);
        picture.pattern_index = v[4].max(1);
    }
    picture.anchor = record.var4 as u8;

    // Keep the whole record as well as the decoded fields. `Picture` cannot represent
    // var2/var3, vals1, vars19_36, the trailing tables and the unused scale words, so an
    // untouched picture has to be written back from the original record; see
    // picture_to_record.
    picture.retained_record = Some(record.clone());

    Some(picture)
}

/// Builds the save record for one live picture.
///
/// This is the inverse of [`picture_from_record`]. It only has to cover the fields the
/// save format actually stores: the picture number, kind flags, name/text, position,
/// sprite-sheet grid, scale, opacity, blend, anchor and the last fade length.
///
/// A picture that came from a save and has not been repainted is written back from the
/// record it was decoded from (see [`Picture::retained_record`]). The canonical encoder
/// below only knows the geometry the renderer uses, while a retail record also carries
/// script state - `var2`/`var3`, `vals1`, `vars19_36`, the per-kind trailing tables,
/// `vars55_60`, `vars61_63`, the unused `vars7_18[7]`, the last fade length in
/// `vars7_18[8]`, the second scale word `vars7_18[10]` and the reserved word `[11]`.
/// Those cannot be reconstructed, so an unchanged picture hands the original record
/// back verbatim. Reuse is decided by comparing canonical records, so as soon as any
/// field the encoder owns changes, the canonical record differs and the encoder below
/// is used instead: an edited picture never inherits stale numeric state.
#[must_use]
pub fn picture_to_record(picture: &Picture) -> SavePart5_1 {
    if let Some(retained) = &picture.retained_record {
        let canonical = canonical_record(picture);
        // The baseline is what the canonical encoder would have written for the picture
        // this record decoded to. Recomputing it (rather than storing it beside the
        // record) keeps `Picture` compact and guarantees both sides use one encoder.
        if let Some(loaded) = picture_from_record(retained) {
            if canonical_record(&loaded) == canonical {
                return retained.clone();
            }
        }
        return canonical;
    }
    canonical_record(picture)
}

/// The record the canonical encoder produces from the live fields alone.
fn canonical_record(picture: &Picture) -> SavePart5_1 {
    let mut record = SavePart5_1 {
        var1: picture.number as u32,
        var4: u16::from(picture.anchor),
        var5: u8::from(picture.kind.is_text()),
        var6: u8::from(picture.kind.is_window()),
        ..SavePart5_1::default()
    };
    record.md1 = if picture.kind.is_text() {
        // A picture loaded from a save keeps its original byte stream while the text is
        // untouched. The encoder below only covers the canonical spellings; the shipped
        // saves also use `01 02 20` control escapes and a second font-size form, and a
        // load -> save must not rewrite them.
        match &picture.retained_text {
            Some((text, raw)) if *text == picture.text => raw.clone(),
            _ => encode_picture_text(&picture.text),
        }
    } else {
        let mut bytes = picture.file.as_bytes().to_vec();
        bytes.push(0);
        bytes
    };

    let v = &mut record.vars7_18;
    v[0] = picture.x as u32;
    v[1] = picture.y as u32;
    let (columns, rows) = match picture.window {
        Some((width, height)) => (width, height),
        None => (
            i32::try_from(picture.split.0).unwrap_or(1),
            i32::try_from(picture.split.1).unwrap_or(1),
        ),
    };
    v[2] = columns.max(0) as u32;
    v[3] = rows.max(0) as u32;
    v[4] = picture.pattern_index;
    v[5] = picture.opacity as u32;
    v[6] = picture.blend as u32;
    v[7] = u32::MAX;
    v[8] = picture.fade;
    // Keep the sign: retail SaveData08 stores window pictures 1996/1998 with a
    // horizontal scale of -100 (a sentinel the renderer clamps, but the save must
    // reproduce byte-for-byte on a load -> save round trip). Clamping to 0 here used
    // to silently rewrite -100 as 0.
    v[9] = picture.scale as u32;
    v[10] = picture.scale_y as u32;
    v[11] = 0;
    record
}

/// Builds a whole `SavePart5` from the live picture layer, in draw order.
#[must_use]
pub fn part5_from_screen(screen: &Screen) -> SavePart5 {
    let events: Vec<SavePart5_1> = screen.iter().map(picture_to_record).collect();
    SavePart5 {
        var1: u16::try_from(events.len()).unwrap_or(0x7fff),
        events,
    }
}

/// Encodes a text picture back into the `md1` style stream.
///
/// The inverse of [`decode_picture_text`] for the escapes the retail saves use:
/// `\E` (outline), `\f[n]` (font size) and `\c[n]` (palette index). Other escapes are
/// left literal, which is harmless: the save is a snapshot of already-expanded text.
/// Plain text goes through [`encode_save_text`], so it lands in a legacy encoding the
/// decoder reads back as the same text.
#[must_use]
pub fn encode_picture_text(text: &str) -> Vec<u8> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut pending = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\\' {
            if let Some((consumed, bytes)) = encode_escape(&chars[index..]) {
                if !pending.is_empty() {
                    out.extend_from_slice(&encode_save_text(&pending));
                    pending.clear();
                }
                out.extend_from_slice(&bytes);
                index += consumed;
                continue;
            }
        }
        pending.push(chars[index]);
        index += 1;
    }
    if !pending.is_empty() {
        out.extend_from_slice(&encode_save_text(&pending));
    }
    out.push(0);
    out
}

/// Decodes one save text field (normal string, self string, BGM path, picture text).
///
/// A save mixes code pages: the original template text is CP932 while the Chinese fan
/// translation and anything the player typed is GBK (and a newer build may have written
/// UTF-8). [`wolf_format::bytes::decode_wolf_str`] is the same detector the `.dat`
/// loaders use, so a loaded value always matches what
/// [`encode_save_text`] must reproduce on the next save.
#[must_use]
pub(crate) fn decode_save_text(raw: &[u8]) -> String {
    wolf_format::bytes::decode_wolf_str(raw)
}

/// Encodes text that is written back into a save field.
///
/// GBK is the fan translation's display code page, so it is tried first. The candidate
/// is only accepted when it decodes back to the exact same string through both
/// [`wolf_format::gbk::decode`] and [`decode_save_text`]: the GBK encoder turns
/// unmappable characters into `?`, and a few GBK pairs are also valid UTF-8, which the
/// detector would read as the wrong text. Everything else falls back to UTF-8, which
/// the decoder tries strictly first. Unedited CP932/GBK bytes are never re-encoded at
/// all -- the callers keep the original body while the text still matches (see
/// `Game::save_to` and [`encode_picture_text`]).
#[must_use]
pub(crate) fn encode_save_text(text: &str) -> Vec<u8> {
    if text.is_ascii() {
        return text.as_bytes().to_vec();
    }
    let gbk = wolf_format::gbk::encode(text);
    let (decoded, bad) = wolf_format::gbk::decode(&gbk);
    if !bad && decoded == text && decode_save_text(&gbk) == text {
        return gbk;
    }
    text.as_bytes().to_vec()
}

fn encode_escape(chars: &[char]) -> Option<(usize, Vec<u8>)> {
    if chars.get(1) == Some(&'E') {
        return Some((2, vec![1, 2, 5]));
    }
    let kind = *chars.get(1)?;
    if (kind == 'f' || kind == 'c') && chars.get(2) == Some(&'[') {
        let mut end = 3;
        let mut value: i32 = 0;
        while let Some(digit) = chars.get(end).and_then(|ch| ch.to_digit(10)) {
            value = value.saturating_mul(10).saturating_add(digit as i32);
            end += 1;
        }
        if end == 3 || chars.get(end) != Some(&']') {
            return None;
        }
        let code = if kind == 'c' && value == 0 {
            0x0f
        } else {
            value.saturating_add(14)
        };
        if !(1..=255).contains(&code) {
            return None;
        }
        let bytes = if kind == 'f' {
            vec![1, 5, 3, 0x0e, code as u8, 1]
        } else {
            vec![1, 6, 2, 0x0e, 0x0e, code as u8, 1]
        };
        return Some((end + 1, bytes));
    }
    None
}

/// Decodes the picture-string byte stream stored in \`SavePart5_1::md1\`.
///
/// The stream is legacy display text (CP932 template text or GBK fan-translation
/// text, detected the same way as every other data string) interleaved with
/// \`0x01 <total_len> <payload>\` escapes.
/// The four escapes that occur in the retail saves decode as:
///
/// * \`01 02 05\` - \`\E\` (outline on).
/// * \`01 04 12 1d 36\` - a combined font/spacing escape; only the font part is kept.
/// * \`01 05 03 0e 26 01\` - font, where byte 3 is \`size + 14\` (\`0x26 = 38 -> 24 px\`).
/// * \`01 06 02 0e 0e 17 01\` - colour; byte 4 is \`index + 14\` (\`0x17 = 23 -> \c[9]\`).
#[must_use]
pub fn decode_picture_text(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == 0 {
            break;
        }
        if byte != 1 {
            // Gather the whole text run up to the next 0x01 escape / 0x00 terminator
            // and decode it like every other save string. Neither a GBK nor a CP932
            // trailing byte can be 0x00 or 0x01, so the delimiters are unambiguous.
            let start = i;
            while i < bytes.len() && bytes[i] != 0 && bytes[i] != 1 {
                i += 1;
            }
            let text = decode_save_text(&bytes[start..i]);
            out.push_str(&text);
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let total = bytes[i + 1] as usize;
        if total < 2 || i + 1 + total > bytes.len() {
            i += 2;
            continue;
        }
        let payload = &bytes[i + 2..i + 1 + total];
        match total {
            2 => {
                if payload.first() == Some(&5) {
                    out.push_str("\\E");
                }
            }
            4 => {
                if let Some(code) = payload.first() {
                    let size = *code as i32 - 10;
                    if (1..=96).contains(&size) {
                        out.push_str(&format!("\\f[{size}]"));
                    }
                }
            }
            5 => {
                if let Some(code) = payload.get(2) {
                    let size = *code as i32 - 14;
                    if (1..=96).contains(&size) {
                        out.push_str(&format!("\\f[{size}]"));
                    }
                }
            }
            6 if payload.first() == Some(&2) => {
                if let Some(code) = payload.get(3) {
                    let index = if *code == 0x0f { 0 } else { *code as i32 - 14 };
                    if (0..=30).contains(&index) {
                        out.push_str(&format!("\\c[{index}]"));
                    }
                }
            }
            _ => {}
        }
        i += 1 + total;
    }
    out
}

pub(crate) fn strip_nul(bytes: &[u8]) -> &[u8] {
    match bytes.last() {
        Some(0) => &bytes[..bytes.len() - 1],
        _ => bytes,
    }
}

/// Builds the `SavePart1` map snapshot for a session that has no retail map template.
///
/// The template `Save/System.sav` carries no map, so a save written before the player
/// loads an existing file used to store zero objects and `resume_loaded_map` rejected it
/// with "the save carries no map event objects". This fills the snapshot from the map
/// currently installed by [`crate::game::Game::install_map`]: the three tile layers, the
/// tileset's chip image and automatic tile names, and one object per map event.
///
/// `var1` (event id) is the load-bearing field for this port's resume path:
/// `resume_loaded_map` matches the object ids against the map and `start_pages_loaded`
/// re-selects pages from the restored variables. The object does **not** store the
/// current page: retail saves carry `var2 = event.x * 2`, `var3 = event.y * 2`, an empty
/// page table and only the event's page-0 direction/opacity. Measured against
/// SaveData01/SaveData02: all 35 objects match the map's 35 events and coordinates
/// (2x tiles), `map_tiles` matches all 6,912 words, and `vars2_new` is the tileset's
/// passability word list (2,360 entries), not a switch table.
#[must_use]
pub fn part1_from_map(map: &Map, tileset: Option<&TileSet>, file_version: u16) -> SavePart1 {
    let auto_count = match file_version {
        value if value >= 0x8A => 31,
        value if value >= 0x73 => 15,
        _ => 7,
    };
    let mut auto_tiles: Vec<Vec<u8>> = tileset
        .map(|set| {
            set.raw_autotile_bytes
                .iter()
                .map(|raw| {
                    let mut bytes = raw.clone();
                    bytes.push(0);
                    bytes
                })
                .collect()
        })
        .unwrap_or_default();
    auto_tiles.resize(auto_count, vec![0]);
    auto_tiles.truncate(auto_count);

    let chip_image = tileset.map_or_else(Vec::new, |set| {
        let mut bytes = set.base_image.as_bytes().to_vec();
        if !bytes.ends_with(&[0]) {
            bytes.push(0);
        }
        bytes
    });

    let map_tiles = if map.has_tile_data {
        map.layers
            .iter()
            .flat_map(|layer| layer.iter().copied())
            .collect()
    } else {
        Vec::new()
    };

    let vars2_new = tileset.map_or_else(Vec::new, |set| {
        set.passability.iter().map(|word| word.raw).collect()
    });

    let objects = map
        .events
        .iter()
        .map(|event| {
            let first_page = event.pages.first();
            let chip_id = first_page.map_or(u32::MAX, |page| page.graphic_chip_id);
            let mut graphic =
                first_page.map_or_else(Vec::new, |page| page.graphic.as_bytes().to_vec());
            if !graphic.ends_with(&[0]) {
                graphic.push(0);
            }
            SavePart1_1 {
                var1: event.id,
                // Retail stores the position in half-tile units.
                var2: event.x.saturating_mul(2),
                var3: event.y.saturating_mul(2),
                var4: 0,
                var5: 0,
                var6: chip_id,
                md1: graphic,
                var7: u16::from(first_page.map_or(255, |page| page.opacity)),
                var8: 0,
                var9: u16::from(first_page.map_or(0, |page| page.direction)),
                var10: 1,
                var11: 0,
                var12: 1,
                sp1: empty_page_table(),
                sp2: empty_page_table(),
                var13: 0,
                var14: 3,
                var15: 3,
                var16: 3,
                var17: 0,
                var18: 0,
                var19: 0,
                var20: 0,
                var21: 0,
                vars1: Vec::new(),
                var23: 1,
                var24: 1,
                var25: 0,
                var26: 0,
                var27: 0,
                var28: 0,
                var29: 1,
                var30: 0,
                var31: 0,
                var32: 0,
                mds1: Vec::new(),
                var34: 0,
                var35: 0,
                var36: 0,
                var37: 0,
                var38: 0,
                var39: 0,
            }
        })
        .collect();

    SavePart1 {
        var1: 1,
        var2: 0,
        var3: 0,
        map_width: map.width,
        map_height: map.height,
        map_tiles,
        chip_image,
        auto_tiles,
        vars2_new,
        vars2_old: Vec::new(),
        objects,
        tail_vars: vec![0, 0, 0, 0, 100, 100, 0, 0, 0, 0, 100],
        vars3: Vec::new(),
    }
}

fn empty_page_table() -> SavePart1_1_1 {
    SavePart1_1_1 {
        head: [3, 3, 3, 0, 3, 2],
        count: 0,
        items: Vec::new(),
    }
}

#[cfg(test)]
pub(crate) fn synthetic_save_for_tests() -> SaveFile {
    use wolf_save::part2::SavePart2;
    use wolf_save::{CRYPT_START, END_BYTE, HEADER_LEN, START_BYTE};

    let mut plain = vec![0u8; HEADER_LEN];
    plain[6] = 0x55;
    plain.push(START_BYTE);
    plain.extend_from_slice(&1u16.to_le_bytes());
    plain.push(0);
    plain.extend_from_slice(&0u16.to_le_bytes());

    // SavePart1 (file_version = 0): var1..3 (12) + chip (4) + 7 auto_tiles (28) + counts (12).
    plain.extend_from_slice(&[0u8; 56]);
    let part2 = SavePart2 {
        var1: 0,
        var2: 0,
        vars3_21: [0; 19],
        vars22_24: [0; 3],
        var25: 0,
        vars26_28: [0; 3],
        vars29_37: [0; 9],
        var38: 0,
        var39: 0,
        vars40_41: [0; 2],
        vars42_45: [0; 4],
        vars46_48: [0; 3],
        var49: 0,
        var50: 0,
        var51: 0,
        vars52_53: [0; 2],
        block100: None,
        vars64_69: [0; 6],
        var70: 0,
        md1_md2: None,
        var71: 0,
        vars72_74: [0; 3],
        bgm: None,
        block109: None,
        var82: 0,
        mds7_9: None,
        var83: 0,
        var84: 0,
        var85: 0,
        var86: 0,
        var87: 0,
        vars88_89: [0; 2],
        var90: 0,
        var91: 0,
        vars92_95: [0; 4],
        var96: 0,
        var97: 0,
        block137: None,
        block8a: None,
    }
    .to_bytes(0)
    .expect("part2");
    plain.extend_from_slice(&part2);
    // SavePart3 (file_version = 0): var1 + var2..var5 (20 zero bytes) + var6=1 + 1 empty slot (0u8).
    plain.extend_from_slice(&[0u8; 20]);
    plain.extend_from_slice(&1u32.to_le_bytes());
    plain.push(0);
    // SavePart4 (file_version = 0): lead SavePart1_1 (72) + objects (4) + var2/3 (2) + vars2 (4).
    plain.extend_from_slice(&[0u8; 82]);
    // SavePart5 (file_version = 0): 0 events (u16 = 0).
    plain.extend_from_slice(&[0u8; 2]);
    // VariableDatabase: unknown=0x6F, type_count=0.
    plain.extend_from_slice(&[0x6F, 0, 0, 0, 0]);
    // SavePart7: var1=0.
    plain.push(0);
    plain.push(END_BYTE);
    plain[2] = plain[CRYPT_START..]
        .iter()
        .fold(0u8, |acc, byte| acc.wrapping_add(*byte));

    let encrypted = wolf_save::encrypt(&plain).expect("encrypt");
    let save = SaveFile::parse(&encrypted).expect("synthetic save parses");
    assert!(save.checksum_ok());
    save
}

/// A synthetic version-0x8A save carrying a BGM track, for tests that need the
/// part-2 BGM block encoded on disk.
#[cfg(test)]
pub(crate) fn synthetic_save_with_bgm_for_tests(track: &str, volume: u32) -> SaveFile {
    use wolf_save::part2::SavePart2Bgm;

    let mut save = synthetic_save_for_tests();
    save.file_version = 0x8A;
    save.part1.auto_tiles.resize(31, vec![0]);
    save.part1.tail_vars = vec![0, 0, 0, 0, 100, 100, 0, 0, 0, 0, 100];
    let mut path1 = wolf_format::gbk::encode(track);
    path1.push(0);
    save.part2.bgm = Some(SavePart2Bgm {
        path1,
        vars75_77: [volume, 0, 1],
        path2: Vec::new(),
        vars78_80: [0; 3],
    });
    let bytes = save.to_bytes_rebuilt().expect("encode synthetic 0x8A save");
    let parsed = SaveFile::parse(&bytes).expect("reparse synthetic 0x8A save");
    assert!(parsed.checksum_ok(), "synthetic 0x8A save must checksum");
    assert_eq!(parsed.file_version, 0x8A);
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retail_save() -> Option<SaveFile> {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.pop();
        path.pop();
        path.push("work");
        path.push("Data");
        path.push("Save");
        path.push("SaveData01.sav");
        read_save(&path).ok()
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "wolf-save-prev-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn hex(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut chars = text.chars();
        while let (Some(high), Some(low)) = (chars.next(), chars.next()) {
            let high = high.to_digit(16).expect("hex digit");
            let low = low.to_digit(16).expect("hex digit");
            out.push((high * 16 + low) as u8);
        }
        out
    }

    /// `[ｽﾃｰﾀｽ]レベル` in CP932 and `没有数据` in GBK: the two legacy code pages a
    /// save mixes (see wolf-format/tests/wolf_str_decode.rs).
    const CP932_SAMPLE: &str = "5bbdc3b0c0bd5d838c8378838b";
    const GBK_SAMPLE: &str = "c3bbd3d0cafdbedd";

    #[test]
    fn save_text_fields_round_trip_through_the_legacy_encoder() {
        let cp932 = hex(CP932_SAMPLE);
        let gbk = hex(GBK_SAMPLE);
        assert_eq!(decode_save_text(&cp932), "[ｽﾃｰﾀｽ]レベル");
        assert_eq!(decode_save_text(&gbk), "没有数据");
        for text in [
            "[ｽﾃｰﾀｽ]レベル",
            "没有数据",
            "测试名",
            "ヒーローさん",
            "BGM/asa_otozure.ogg",
            "mixed 汉字 and kana かな",
        ] {
            let encoded = encode_save_text(text);
            assert_eq!(
                decode_save_text(&encoded),
                text,
                "encoded bytes for {text:?} must decode back to the same text"
            );
        }
        assert_eq!(encode_save_text("plain ascii"), b"plain ascii".to_vec());
    }

    #[test]
    fn a_cp932_or_gbk_text_picture_survives_decode_and_re_encode() {
        let mut cp932_stream = vec![0x01, 0x05, 0x03, 0x0e, 0x26, 0x01];
        cp932_stream.extend_from_slice(&hex(CP932_SAMPLE));
        cp932_stream.push(0);
        assert_eq!(decode_picture_text(&cp932_stream), "\\f[24][ｽﾃｰﾀｽ]レベル");

        let mut gbk_stream = vec![0x01, 0x05, 0x03, 0x0e, 0x26, 0x01];
        gbk_stream.extend_from_slice(&hex(GBK_SAMPLE));
        gbk_stream.push(0);
        assert_eq!(decode_picture_text(&gbk_stream), "\\f[24]没有数据");

        for text in ["\\f[24][ｽﾃｰﾀｽ]レベル", "\\f[24]没有数据", "\\E\\c[9]测试名"]
        {
            let encoded = encode_picture_text(text);
            assert_eq!(
                decode_picture_text(&encoded),
                text,
                "a decoded text picture must re-encode to the same text"
            );
        }
    }

    #[test]
    fn an_overflowing_escape_value_is_rejected_not_a_panic() {
        let huge: Vec<char> = "\\f[99999999999999999999]".chars().collect();
        assert!(encode_escape(&huge).is_none());
        let max: Vec<char> = "\\c[2147483647]".chars().collect();
        assert!(encode_escape(&max).is_none());
        // The text encoder leaves the unusable escape literal instead of panicking.
        let encoded = encode_picture_text("\\f[2147483647]x");
        assert_eq!(decode_picture_text(&encoded), "\\f[2147483647]x");
    }

    #[test]
    fn writing_a_slot_keeps_the_previous_valid_save() {
        let Some(save) = retail_save() else {
            return;
        };
        let dir = scratch_dir("roll");
        let path = dir.join("SaveData01.sav");
        write_save(&path, &save).expect("first save");
        assert!(!previous_save_path(&path).exists());
        write_save(&path, &save).expect("second save");
        assert!(has_valid_previous_save(&path));
        assert!(read_save(&previous_save_path(&path)).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_synthetic_slot_round_trips_and_keeps_its_previous_bytes() {
        let save = synthetic_save_for_tests();
        let dir = scratch_dir("synthetic-roll");
        let path = dir.join("SaveData01.sav");
        write_save(&path, &save).expect("first save");
        assert!(!previous_save_path(&path).exists());
        let first = std::fs::read(&path).expect("first bytes");
        write_save(&path, &save).expect("second save");
        assert!(has_valid_previous_save(&path));
        assert_eq!(
            std::fs::read(previous_save_path(&path)).expect("prev"),
            first
        );
        let temps: Vec<_> = std::fs::read_dir(&dir)
            .expect("list dir")
            .flatten()
            .map(|entry| entry.path())
            .filter(|entry| {
                entry
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(".tmp"))
            })
            .collect();
        assert!(temps.is_empty(), "no temp files left: {temps:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_without_a_parent_directory_is_rejected() {
        let save = synthetic_save_for_tests();
        let err = write_save(Path::new("bare-save.sav"), &save)
            .expect_err("a bare file name has no parent directory");
        assert!(err.contains("cannot write"), "unexpected error: {err}");
        assert!(err.contains("parent"), "unexpected error: {err}");
        assert!(!Path::new("bare-save.sav").exists());
    }

    #[test]
    fn a_damaged_slot_recovers_from_the_previous_save() {
        let Some(save) = retail_save() else {
            return;
        };
        let dir = scratch_dir("recover");
        let path = dir.join("SaveData01.sav");
        write_save(&path, &save).expect("first save");
        write_save(&path, &save).expect("second save");
        std::fs::write(&path, b"not a save").expect("damage the slot");
        assert!(read_save(&path).is_err());
        assert!(has_valid_previous_save(&path));
        recover_previous_save(&path).expect("recover");
        assert!(read_save(&path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_slot_does_not_replace_a_good_backup() {
        let Some(save) = retail_save() else {
            return;
        };
        let dir = scratch_dir("keep-backup");
        let path = dir.join("SaveData01.sav");
        write_save(&path, &save).expect("first save");
        write_save(&path, &save).expect("second save");
        let backup = previous_save_path(&path);
        let good_backup = std::fs::read(&backup).expect("backup bytes");
        std::fs::write(&path, b"not a save").expect("damage the slot");
        write_save(&path, &save).expect("overwrite the damaged slot");
        assert_eq!(std::fs::read(&backup).expect("backup bytes"), good_backup);
        assert!(read_save(&path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_text_picture_round_trips_through_its_save_record() {
        let mut picture = Picture::new(6200);
        picture.kind = PictureKind::Text;
        picture.text = "\\E\\f[24]\\c[9]21:40".to_owned();
        picture.x = 140;
        picture.y = 7;
        picture.anchor = 3;
        picture.opacity = 255;
        let record = picture_to_record(&picture);
        assert_eq!(decode_picture_text(&record.md1), picture.text);
        assert_eq!(record.var5, 1);
        assert_eq!(record.var4, 3);
        let restored = picture_from_record(&record).expect("text record");
        assert_eq!(restored.text, picture.text);
        assert_eq!(restored.x, 140);
        assert_eq!(restored.y, 7);
        assert_eq!(restored.anchor, 3);
    }

    #[test]
    fn a_file_picture_keeps_its_sprite_grid_in_the_record() {
        let mut picture = Picture::new(90);
        picture.file = "Picture/stand_imouto_paja2.png".to_owned();
        picture.split = (6, 2);
        picture.pattern_index = 2;
        picture.window = None;
        let record = picture_to_record(&picture);
        assert_eq!(record.vars7_18[2], 6);
        assert_eq!(record.vars7_18[3], 2);
        assert_eq!(record.vars7_18[4], 2);
        let restored = picture_from_record(&record).expect("file record");
        assert_eq!(restored.file, picture.file);
        assert_eq!(restored.split, (6, 2));
        assert_eq!(restored.pattern_index, 2);
    }

    #[test]
    fn a_saved_text_picture_decodes_its_font_sizes() {
        // The exact bytes SaveData01 stores for picture 6200, whose live text is \f[24]21:40.
        let bytes = [
            0x01, 0x05, 0x03, 0x0e, 0x26, 0x01, b'2', b'1', b':', b'4', b'0', 0x00,
        ];
        assert_eq!(decode_picture_text(&bytes), "\\f[24]21:40");
    }

    #[test]
    fn a_saved_text_picture_decodes_colour_outline_and_multiple_runs() {
        // SaveData01 picture 6210: \c[0] \f[18] 周六 (stored as GBK D6DC D2BB).
        let bytes = [
            0x01, 0x06, 0x02, 0x0e, 0x0e, 0x0f, 0x01, 0x01, 0x05, 0x03, 0x0e, 0x20, 0x01, 0xd6,
            0xdc, 0xc1, 0xf9, 0x00,
        ];
        assert_eq!(decode_picture_text(&bytes), "\\c[0]\\f[18]周六");
    }

    #[test]
    fn every_retail_text_picture_survives_re_encoding() {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.pop();
        path.pop();
        path.push("work");
        path.push("Data");
        path.push("Save");
        path.push("SaveData01.sav");
        let Ok(save) = read_save(&path) else { return };
        let mut checked = 0;
        for record in &save.part5.events {
            if record.var5 != 1 {
                continue;
            }
            let text = decode_picture_text(&record.md1);
            let reencoded = encode_picture_text(&text);
            // Escape 04 is a font-plus-letter-spacing variant; it includes a
            // form-feed control prefix and re-encodes as the plain 05 font, so
            // compare decoded text.
            assert_eq!(
                decode_picture_text(&reencoded),
                text,
                "picture {}",
                record.var1
            );
            checked += 1;
        }
        assert!(checked > 20, "checked {checked} text records");
    }

    #[test]
    fn a_negative_horizontal_scale_survives_a_save_round_trip() {
        // Retail SaveData08 pictures 1996/1998 store scale[0] = -100 as u32. The renderer
        // clamps it to 0, but the record must be reproduced exactly on save.
        let record = SavePart5_1 {
            var1: 1996,
            var4: 0,
            var5: 0,
            var6: 1,
            vars7_18: [
                492,
                57,
                215,
                6,
                1,
                128,
                0,
                u32::MAX,
                1,
                (-100i32) as u32,
                100,
                0,
            ],
            md1: b"<SQUARE>\0".to_vec(),
            ..SavePart5_1::default()
        };
        let picture = picture_from_record(&record).expect("a window picture");
        assert_eq!(picture.scale, -100);
        let written = picture_to_record(&picture);
        assert_eq!(
            written.vars7_18[9],
            (-100i32) as u32,
            "negative scale must be kept"
        );
    }

    #[test]
    fn a_saved_picture_keeps_its_window_box_scale_and_anchor() {
        let record = SavePart5_1 {
            var1: 6233,
            var4: 0,
            var5: 0,
            var6: 1,
            vars7_18: [480, 15, 150, 14, 1, 255, 0, u32::MAX, 1, 62, 100, 0],
            md1: b"<SQUARE>\0".to_vec(),
            ..SavePart5_1::default()
        };
        let picture = picture_from_record(&record).expect("a window picture");
        assert_eq!(picture.kind, PictureKind::WindowFile);
        assert_eq!(picture.file, "<SQUARE>");
        assert_eq!(picture.window, Some((150, 14)));
        assert_eq!(picture.scale, 62);
    }

    #[test]
    fn bit_flipped_main_slot_does_not_overwrite_valid_previous_backup() {
        let save = synthetic_save_for_tests();
        let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        dir.pop();
        dir.pop();
        dir.push("target");
        dir.push("test-scratch");
        dir.push(format!("save-checksum-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");

        let path = dir.join("SaveData01.sav");
        write_save(&path, &save).expect("first save");
        write_save(&path, &save).expect("second save creates .prev");
        let backup = previous_save_path(&path);
        let good_backup = std::fs::read(&backup).expect("good .prev bytes");
        assert!(has_valid_previous_save(&path));

        // Flip one byte in the encrypted body so SaveFile::parse still succeeds
        // structurally while checksum_ok() becomes false.
        let mut flipped_main = std::fs::read(&path).expect("main bytes");
        let target_idx = wolf_save::CRYPT_START + 8;
        flipped_main[target_idx] ^= 0x01;
        let parsed_corrupt = SaveFile::parse(&flipped_main).expect("structurally parseable");
        assert!(!parsed_corrupt.checksum_ok());
        std::fs::write(&path, &flipped_main).expect("write bit-flipped main slot");

        // Writing a fresh save must NOT copy the checksum-corrupt main slot into .prev.
        write_save(&path, &save).expect("overwrite bit-flipped slot");
        assert_eq!(std::fs::read(&backup).expect("backup bytes"), good_backup);
        assert!(has_valid_previous_save(&path));
        recover_previous_save(&path).expect("good .prev recovers");

        // A checksum-corrupt .prev itself is rejected by both predicates and recovery.
        let mut flipped_backup = good_backup;
        flipped_backup[target_idx] ^= 0x01;
        std::fs::write(&backup, &flipped_backup).expect("write bit-flipped .prev");
        assert!(!has_valid_previous_save(&path));
        assert!(recover_previous_save(&path).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_resets_ce258_running_and_auto_saved_frames() {
        use wolf_format::commonevent::CommonEventData;

        let dir = scratch_dir("apply-resets-auto-save-state");
        let basic = dir.join("BasicData");
        std::fs::create_dir_all(&basic).expect("BasicData dir");
        let mut empty_ce = Vec::with_capacity(16);
        empty_ce.extend_from_slice(&CommonEventData::MAGIC);
        empty_ce.push(0x00);
        empty_ce.extend_from_slice(&CommonEventData::MAGIC_TYPE);
        empty_ce.push(0x8F);
        empty_ce.extend_from_slice(&0u32.to_le_bytes());
        empty_ce.push(0x8F);
        std::fs::write(basic.join("CommonEvent.dat"), &empty_ce).expect("write CommonEvent.dat");

        let mut game = Game::new(&dir).expect("synthetic game");
        game.ce258_running = true;
        game.auto_saved_frames = 42;

        let save = synthetic_save_for_tests();
        let _ = apply(&mut game, &save);

        assert!(!game.ce258_running, "apply must clear ce258_running");
        assert_eq!(
            game.auto_saved_frames, 0,
            "apply must clear auto_saved_frames"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
