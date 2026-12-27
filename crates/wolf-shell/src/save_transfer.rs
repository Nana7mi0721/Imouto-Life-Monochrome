//! Pure-Rust save transfer module for ZIP archives and individual `.sav` files.
//!
//! Implements RFC-compliant ZIP reading/writing (Stored and Deflate with CRC-32
//! verification and bounded decompression against zip bombs), strict flat filename
//! validation, in-memory `wolf_save::SaveFile` verification prior to disk writes,
//! automatic `Save-backup-YYYYMMDD-HHMMSS` sibling backups, atomic file replacement,
//! and stale `_bg_resume.sav` cleanup.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use wolf_save::SaveFile;

use crate::config::sync_parent_dir_best_effort;
use crate::ui_state::BG_RESUME_FILENAME;

/// Process-local monotonic counter for collision-free atomic temp files.
static ATOMIC_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Maximum compression ratio permitted for deflated entries larger than
/// [`ZIP_RATIO_CHECK_MIN_BYTES`] (anti-zip-bomb guard).
const MAX_ZIP_COMPRESSION_RATIO: u64 = 100;

/// Minimum uncompressed byte threshold before enforcing [`MAX_ZIP_COMPRESSION_RATIO`]
/// so tiny synthetic fixtures (e.g. 4 KiB uniform runs) still round-trip cleanly.
const ZIP_RATIO_CHECK_MIN_BYTES: u64 = 64 * 1024;

/// Unix creator OS identifier in ZIP `version_made_by` upper byte (APPNOTE 4.4.2.2).
const ZIP_MADE_BY_UNIX: u8 = 3;

/// POSIX `S_IFMT` mask and `S_IFLNK` symlink mode stored in upper 16 bits of
/// ZIP `external_file_attributes` for Unix-created archives.
const UNIX_S_IFMT: u32 = 0o170000;
const UNIX_S_IFLNK: u32 = 0o120000;

/// Maximum permitted size in bytes for any single `.sav` payload (4 MiB).
pub const MAX_SAV_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of entries permitted in a save transfer ZIP archive.
pub const MAX_ZIP_ENTRIES: usize = 128;

/// Maximum permitted on-disk size and total uncompressed size for a ZIP archive (64 MiB).
pub const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;

/// Maximum permitted byte size for Android SAF save imports and exports (64 MiB).
pub const MAX_SAF_TRANSFER_BYTES: usize = MAX_ARCHIVE_BYTES;

/// Canonical system save filename.
const SYSTEM_SAVE_FILENAME: &str = "System.sav";

/// Optional archive manifest filename written by legacy `v0.1.5` exports.
const MANIFEST_FILENAME: &str = "manifest.txt";

/// Local File Header signature (`PK\x03\x04`).
const ZIP_LOCAL_SIGNATURE: u32 = 0x0403_4b50;

/// Central Directory File Header signature (`PK\x01\x02`).
const ZIP_CENTRAL_SIGNATURE: u32 = 0x0201_4b50;

/// End of Central Directory signature (`PK\x05\x06`).
const ZIP_EOCD_SIGNATURE: u32 = 0x0605_4b50;

/// Fixed byte lengths of ZIP structural headers.
const ZIP_LFH_FIXED_LEN: usize = 30;
const ZIP_CDH_FIXED_LEN: usize = 46;
const ZIP_EOCD_MIN_LEN: usize = 22;

/// ZIP compression method codes supported by this module.
const ZIP_METHOD_STORED: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;

/// ZIP general purpose bit flags.
const ZIP_FLAG_ENCRYPTED: u16 = 0x0001;
const ZIP_FLAG_DATA_DESCRIPTOR: u16 = 0x0008;
const ZIP_FLAG_UTF8: u16 = 0x0800;

/// Deterministic DOS timestamp (`1980-01-01 00:00:00`) written into ZIP headers.
const ZIP_DOS_TIME_ZERO: u16 = 0x0000;
const ZIP_DOS_DATE_EPOCH: u16 = 0x0021;

/// Minimum single-slot index accepted by [`SaveTarget::Slot`].
const SINGLE_SLOT_MIN: u32 = 1;

/// Maximum single-slot index accepted by [`SaveTarget::Slot`].
const SINGLE_SLOT_MAX: u32 = 4;

/// Target location for exporting or importing a single `.sav` file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SaveTarget {
    /// Global system save (`System.sav`).
    System,
    /// Numbered save slot (`1..=4` mapping to `SaveData01.sav..=SaveData04.sav`).
    Slot(u32),
}

impl SaveTarget {
    /// Returns the canonical flat filename for this target.
    pub fn filename(&self) -> Result<String, String> {
        match *self {
            Self::System => Ok(SYSTEM_SAVE_FILENAME.to_owned()),
            Self::Slot(slot) if (SINGLE_SLOT_MIN..=SINGLE_SLOT_MAX).contains(&slot) => {
                Ok(format!("SaveData{slot:02}.sav"))
            }
            Self::Slot(other) => Err(format!(
                "invalid save slot {other}; expected {SINGLE_SLOT_MIN}..={SINGLE_SLOT_MAX}"
            )),
        }
    }
}

/// Summary of filesystem mutations performed by a save export or import operation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransferReport {
    /// Canonical filenames written or packed during the transfer.
    pub written_files: Vec<String>,
    /// Formal `SaveData*.sav` filenames removed because they were absent from an imported ZIP.
    pub removed_files: Vec<String>,
    /// Sibling `Save-backup-*` directory created before mutating `save_dir`, if any.
    pub backup_dir: Option<PathBuf>,
}

/// Returns `true` when `name` is a flat, transferable WOLF save filename.
///
/// Accepts only `System.sav` or `SaveDataNN.sav` where `NN` is two ASCII digits in
/// `01..=99` (case-insensitive ASCII). Rejects path separators (`/`, `\`), parent
/// traversal (`..`), NUL or control characters, `_bg_resume.sav`, `.prev`, `.tmp`,
/// and any other filenames.
#[must_use]
pub fn is_transferable_save_name(name: &str) -> bool {
    canonical_transferable_save_name(name).is_some()
}

/// Normalizes a flat transferable save filename to its canonical casing (`System.sav`
/// or `SaveDataNN.sav`), returning `None` for any disallowed or unsafe name.
fn canonical_transferable_save_name(name: &str) -> Option<String> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains("..")
        || name.contains(':')
        || name.bytes().any(|b| b < 0x20 || b == 0x7F)
    {
        return None;
    }
    if name.eq_ignore_ascii_case(SYSTEM_SAVE_FILENAME) {
        return Some(SYSTEM_SAVE_FILENAME.to_owned());
    }
    // `SaveDataNN.sav` is always 14 ASCII bytes: 8 + 2 digits + 4.
    let bytes = name.as_bytes();
    if bytes.len() == 14
        && bytes[..8].eq_ignore_ascii_case(b"SaveData")
        && bytes[10..].eq_ignore_ascii_case(b".sav")
        && bytes[8].is_ascii_digit()
        && bytes[9].is_ascii_digit()
        && !(bytes[8] == b'0' && bytes[9] == b'0')
    {
        return Some(format!(
            "SaveData{}{}.sav",
            char::from(bytes[8]),
            char::from(bytes[9])
        ));
    }
    None
}

/// Metadata retained for each local file header to emit the ZIP Central Directory.
struct CentralEntryRecord<'a> {
    name: &'a [u8],
    method: u16,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    local_header_offset: u32,
}

/// Packs `(name, payload)` pairs into a standard RFC-compliant ZIP archive.
///
/// Uses Deflate (method 8) with [`Compression::default()`] when compression shrinks
/// the payload, and falls back to Stored (method 0) otherwise. Sets UTF-8 bit 11
/// (`0x0800`) on all headers and writes accurate CRC-32 values and sizes.
pub fn write_zip_entries(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    if entries.len() > MAX_ZIP_ENTRIES {
        return Err(format!(
            "too many zip entries ({}); maximum supported is {MAX_ZIP_ENTRIES}",
            entries.len()
        ));
    }

    let mut out = Vec::new();
    let mut records = Vec::with_capacity(entries.len());

    for (name, data) in entries {
        if name.is_empty() {
            return Err("zip entry name must not be empty".to_owned());
        }
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| format!("zip entry name exceeds 65535 bytes: {name:?}"))?;
        let uncompressed_size = u32::try_from(data.len())
            .map_err(|_| format!("zip entry {name:?} exceeds 4 GiB limit"))?;

        let crc32 = crc32fast::hash(data);
        let (method, compressed_bytes) = compress_zip_payload(data, name)?;
        let compressed_size = u32::try_from(compressed_bytes.len())
            .map_err(|_| format!("compressed zip entry {name:?} exceeds 4 GiB limit"))?;
        let local_header_offset = u32::try_from(out.len())
            .map_err(|_| "zip archive offset exceeds 4 GiB limit".to_owned())?;

        // Local File Header (30 bytes + filename).
        out.extend_from_slice(&ZIP_LOCAL_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed to extract (2.0)
        out.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&ZIP_DOS_TIME_ZERO.to_le_bytes());
        out.extend_from_slice(&ZIP_DOS_DATE_EPOCH.to_le_bytes());
        out.extend_from_slice(&crc32.to_le_bytes());
        out.extend_from_slice(&compressed_size.to_le_bytes());
        out.extend_from_slice(&uncompressed_size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra field length
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&compressed_bytes);

        records.push(CentralEntryRecord {
            name: name_bytes,
            method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| "zip central directory offset exceeds 4 GiB limit".to_owned())?;

    for rec in &records {
        let name_len = rec.name.len() as u16;
        // Central Directory File Header (46 bytes + filename).
        out.extend_from_slice(&ZIP_CENTRAL_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed to extract
        out.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&rec.method.to_le_bytes());
        out.extend_from_slice(&ZIP_DOS_TIME_ZERO.to_le_bytes());
        out.extend_from_slice(&ZIP_DOS_DATE_EPOCH.to_le_bytes());
        out.extend_from_slice(&rec.crc32.to_le_bytes());
        out.extend_from_slice(&rec.compressed_size.to_le_bytes());
        out.extend_from_slice(&rec.uncompressed_size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra field length
        out.extend_from_slice(&0u16.to_le_bytes()); // file comment length
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        out.extend_from_slice(&0u16.to_le_bytes()); // internal file attributes
        out.extend_from_slice(&0u32.to_le_bytes()); // external file attributes
        out.extend_from_slice(&rec.local_header_offset.to_le_bytes());
        out.extend_from_slice(rec.name);
    }

    let cd_size = u32::try_from(out.len() - cd_offset as usize)
        .map_err(|_| "zip central directory size exceeds 4 GiB limit".to_owned())?;
    let entry_count = records.len() as u16;

    // End of Central Directory record (22 bytes).
    out.extend_from_slice(&ZIP_EOCD_SIGNATURE.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // number of this disk
    out.extend_from_slice(&0u16.to_le_bytes()); // disk with central directory
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment length

    Ok(out)
}

fn compress_zip_payload(data: &[u8], name: &str) -> Result<(u16, Vec<u8>), String> {
    if data.is_empty() {
        return Ok((ZIP_METHOD_STORED, Vec::new()));
    }
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(data)
        .map_err(|err| format!("failed to compress zip entry {name:?}: {err}"))?;
    let deflated = encoder
        .finish()
        .map_err(|err| format!("failed to finalize compression for {name:?}: {err}"))?;
    if deflated.len() < data.len() {
        Ok((ZIP_METHOD_DEFLATE, deflated))
    } else {
        Ok((ZIP_METHOD_STORED, data.to_vec()))
    }
}

/// Parses a standard ZIP archive from memory, enforcing entry count, non-overlapping
/// local payload ranges, compression ratio, Unix symlink rejection, bounded
/// decompression (`MAX_SAV_BYTES`), local header integrity, and CRC-32 verification.
pub fn read_zip_entries(zip_bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut cursor = Cursor::new(zip_bytes);
    read_zip_entries_from_reader(&mut cursor, zip_bytes.len() as u64, false)
}

/// Validated Central Directory metadata parsed before any payload is extracted.
struct ParsedZipEntry {
    name: String,
    canonical_name: Option<String>,
    method: u16,
    crc32: u32,
    comp_size: u32,
    uncomp_size: u32,
    lfh_start: u64,
    data_start: u64,
    data_end: u64,
}

fn read_zip_entries_from_reader<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    validate_save_names: bool,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    if file_len < ZIP_EOCD_MIN_LEN as u64 {
        return Err("invalid zip archive: file is smaller than EOCD header".to_owned());
    }
    if file_len > MAX_ARCHIVE_BYTES as u64 {
        return Err(format!(
            "zip archive exceeds maximum allowed size of {MAX_ARCHIVE_BYTES} bytes ({file_len} bytes)"
        ));
    }

    // Read only the trailing EOCD search window (<= 64 KiB + 22 bytes).
    let tail_len = file_len.min((ZIP_EOCD_MIN_LEN + usize::from(u16::MAX)) as u64) as usize;
    let tail_offset = file_len - tail_len as u64;
    reader
        .seek(SeekFrom::Start(tail_offset))
        .map_err(|err| format!("failed to seek to zip EOCD window: {err}"))?;
    let mut tail = vec![0u8; tail_len];
    reader
        .read_exact(&mut tail)
        .map_err(|err| format!("failed to read zip EOCD window: {err}"))?;

    let eocd_rel = find_eocd(&tail)
        .ok_or_else(|| "invalid zip archive: End of Central Directory not found".to_owned())?;
    let eocd_pos = tail_offset + eocd_rel as u64;

    let disk_num = read_u16_le(&tail, eocd_rel + 4).unwrap_or(0);
    let cd_disk = read_u16_le(&tail, eocd_rel + 6).unwrap_or(0);
    let disk_entries = read_u16_le(&tail, eocd_rel + 8).unwrap_or(0);
    let total_entries = read_u16_le(&tail, eocd_rel + 10).unwrap_or(0);
    let cd_size = read_u32_le(&tail, eocd_rel + 12).unwrap_or(0);
    let cd_offset = read_u32_le(&tail, eocd_rel + 16).unwrap_or(0);

    if disk_num != 0 || cd_disk != 0 || disk_entries != total_entries {
        return Err("unsupported multi-disk zip archive".to_owned());
    }
    if total_entries == u16::MAX || cd_size == u32::MAX || cd_offset == u32::MAX {
        return Err("unsupported ZIP64 archive".to_owned());
    }
    if usize::from(total_entries) > MAX_ZIP_ENTRIES {
        return Err(format!(
            "zip archive contains {total_entries} entries; maximum allowed is {MAX_ZIP_ENTRIES}"
        ));
    }

    let cd_start = u64::from(cd_offset);
    let cd_end = cd_start
        .checked_add(u64::from(cd_size))
        .ok_or_else(|| "zip central directory range overflow".to_owned())?;
    if cd_end > eocd_pos {
        return Err("zip central directory extends past EOCD".to_owned());
    }
    if cd_size as usize > MAX_ARCHIVE_BYTES {
        return Err("zip central directory exceeds archive size limit".to_owned());
    }

    // Stream only the Central Directory region.
    reader
        .seek(SeekFrom::Start(cd_start))
        .map_err(|err| format!("failed to seek to zip central directory: {err}"))?;
    let mut cd_buf = vec![0u8; cd_size as usize];
    reader
        .read_exact(&mut cd_buf)
        .map_err(|err| format!("failed to read zip central directory: {err}"))?;

    // Phase 1: parse, validate names/dedup/symlinks/headers/ratio/ranges BEFORE extracting payloads.
    let mut parsed_entries = Vec::with_capacity(usize::from(total_entries));
    let mut seen_canonical: HashSet<String> = HashSet::new();
    let mut cursor = 0usize;

    for idx in 0..usize::from(total_entries) {
        let header_end = cursor
            .checked_add(ZIP_CDH_FIXED_LEN)
            .ok_or_else(|| format!("zip central directory overflow at entry {idx}"))?;
        if header_end > cd_buf.len() {
            return Err(format!("truncated zip central directory at entry {idx}"));
        }
        if read_u32_le(&cd_buf, cursor) != Some(ZIP_CENTRAL_SIGNATURE) {
            return Err(format!(
                "invalid zip central directory signature at entry {idx}"
            ));
        }

        let version_made_by = read_u16_le(&cd_buf, cursor + 4).unwrap_or(0);
        let flags = read_u16_le(&cd_buf, cursor + 8).unwrap_or(0);
        let method = read_u16_le(&cd_buf, cursor + 10).unwrap_or(0);
        let crc32 = read_u32_le(&cd_buf, cursor + 16).unwrap_or(0);
        let comp_size = read_u32_le(&cd_buf, cursor + 20).unwrap_or(0);
        let uncomp_size = read_u32_le(&cd_buf, cursor + 24).unwrap_or(0);
        let name_len = usize::from(read_u16_le(&cd_buf, cursor + 28).unwrap_or(0));
        let extra_len = usize::from(read_u16_le(&cd_buf, cursor + 30).unwrap_or(0));
        let comment_len = usize::from(read_u16_le(&cd_buf, cursor + 32).unwrap_or(0));
        let external_attrs = read_u32_le(&cd_buf, cursor + 38).unwrap_or(0);
        let local_offset = read_u32_le(&cd_buf, cursor + 42).unwrap_or(0);

        let name_end = header_end
            .checked_add(name_len)
            .ok_or_else(|| format!("zip entry name length overflow at entry {idx}"))?;
        let next_cursor = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| format!("zip central directory entry overflow at entry {idx}"))?;
        if next_cursor > cd_buf.len() {
            return Err(format!(
                "truncated zip central directory metadata at entry {idx}"
            ));
        }

        let name_bytes = &cd_buf[header_end..name_end];
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| format!("zip entry {idx} filename is not valid UTF-8"))?;

        // Reject Unix symlinks (`S_IFLNK`) encoded in external_file_attributes.
        let made_by_os = (version_made_by >> 8) as u8;
        if made_by_os == ZIP_MADE_BY_UNIX && ((external_attrs >> 16) & UNIX_S_IFMT) == UNIX_S_IFLNK
        {
            return Err(format!("symlink zip entry is not supported: {name:?}"));
        }
        if (flags & ZIP_FLAG_ENCRYPTED) != 0 {
            return Err(format!("encrypted zip entry is not supported: {name:?}"));
        }
        if comp_size == u32::MAX || uncomp_size == u32::MAX || local_offset == u32::MAX {
            return Err(format!("ZIP64 entry is not supported: {name:?}"));
        }
        if method != ZIP_METHOD_STORED && method != ZIP_METHOD_DEFLATE {
            return Err(format!(
                "unsupported zip compression method {method} for entry {name:?}"
            ));
        }
        if (uncomp_size as usize) > MAX_SAV_BYTES {
            return Err(format!(
                "zip entry {name:?} declares {uncomp_size} bytes, exceeding maximum {MAX_SAV_BYTES} bytes"
            ));
        }
        check_compression_ratio(method, u64::from(comp_size), u64::from(uncomp_size), name)?;

        // Normalize and deduplicate transferable save filenames BEFORE extraction.
        let canonical_name = if validate_save_names {
            let normalized = normalize_zip_entry_name(name, uncomp_size == 0)?;
            if let Some(ref canon) = normalized {
                if !seen_canonical.insert(canon.clone()) {
                    return Err(format!(
                        "zip archive contains duplicate save entry: {canon}"
                    ));
                }
            }
            normalized
        } else {
            None
        };

        // Read and validate matching Local File Header via seek.
        let lfh_start = u64::from(local_offset);
        let lfh_fixed_end = lfh_start
            .checked_add(ZIP_LFH_FIXED_LEN as u64)
            .ok_or_else(|| format!("local header offset overflow for {name:?}"))?;
        if lfh_fixed_end > cd_start {
            return Err(format!("local header out of bounds for {name:?}"));
        }
        reader
            .seek(SeekFrom::Start(lfh_start))
            .map_err(|err| format!("failed to seek to local header for {name:?}: {err}"))?;
        let mut lfh_fixed = [0u8; ZIP_LFH_FIXED_LEN];
        reader
            .read_exact(&mut lfh_fixed)
            .map_err(|err| format!("failed to read local header for {name:?}: {err}"))?;
        if read_u32_le(&lfh_fixed, 0) != Some(ZIP_LOCAL_SIGNATURE) {
            return Err(format!("invalid local file header signature for {name:?}"));
        }

        let lfh_flags = read_u16_le(&lfh_fixed, 6).unwrap_or(0);
        let lfh_method = read_u16_le(&lfh_fixed, 8).unwrap_or(0);
        let lfh_crc32 = read_u32_le(&lfh_fixed, 14).unwrap_or(0);
        let lfh_comp_size = read_u32_le(&lfh_fixed, 18).unwrap_or(0);
        let lfh_uncomp_size = read_u32_le(&lfh_fixed, 22).unwrap_or(0);
        let lfh_name_len = usize::from(read_u16_le(&lfh_fixed, 26).unwrap_or(0));
        let lfh_extra_len = usize::from(read_u16_le(&lfh_fixed, 28).unwrap_or(0));

        if (lfh_flags & ZIP_FLAG_ENCRYPTED) != 0 {
            return Err(format!("encrypted local header is not supported: {name:?}"));
        }
        if lfh_method != method {
            return Err(format!(
                "compression method mismatch between central and local header for {name:?}"
            ));
        }
        if (lfh_flags & ZIP_FLAG_DATA_DESCRIPTOR) == 0
            && (lfh_crc32 != crc32 || lfh_comp_size != comp_size || lfh_uncomp_size != uncomp_size)
        {
            return Err(format!(
                "local header metadata mismatch with central directory for {name:?}"
            ));
        }

        let lfh_name_end = lfh_fixed_end
            .checked_add(lfh_name_len as u64)
            .ok_or_else(|| format!("local header filename overflow for {name:?}"))?;
        let data_start = lfh_name_end
            .checked_add(lfh_extra_len as u64)
            .ok_or_else(|| format!("local header extra field overflow for {name:?}"))?;
        let data_end = data_start
            .checked_add(u64::from(comp_size))
            .ok_or_else(|| format!("compressed payload range overflow for {name:?}"))?;
        if data_end > cd_start {
            return Err(format!(
                "compressed payload extends into central directory for {name:?}"
            ));
        }

        let mut lfh_name_bytes = vec![0u8; lfh_name_len];
        reader
            .read_exact(&mut lfh_name_bytes)
            .map_err(|err| format!("failed to read local header filename for {name:?}: {err}"))?;
        if lfh_name_bytes != name_bytes {
            return Err(format!(
                "filename mismatch between central and local header for {name:?}"
            ));
        }

        parsed_entries.push(ParsedZipEntry {
            name: name.to_owned(),
            canonical_name,
            method,
            crc32,
            comp_size,
            uncomp_size,
            lfh_start,
            data_start,
            data_end,
        });
        cursor = next_cursor;
    }

    if cursor != cd_buf.len() {
        return Err("zip central directory contains unexpected trailing bytes".to_owned());
    }

    // Verify `[local_offset, data_end)` ranges never overlap (anti-zip-bomb).
    let mut ranges: Vec<(u64, u64)> = parsed_entries
        .iter()
        .map(|e| (e.lfh_start, e.data_end))
        .collect();
    ranges.sort_by_key(|&(start, end)| (start, end));
    for pair in ranges.windows(2) {
        let (_, prev_end) = pair[0];
        let (next_start, _) = pair[1];
        if prev_end > next_start {
            return Err("invalid zip archive: overlapping entry payload ranges".to_owned());
        }
    }

    // Phase 2: stream and decompress each validated entry.
    let mut entries = Vec::with_capacity(parsed_entries.len());
    let mut total_uncompressed: usize = 0;

    for meta in parsed_entries {
        if validate_save_names && meta.canonical_name.is_none() {
            continue;
        }
        if (meta.comp_size as usize) > MAX_ARCHIVE_BYTES {
            return Err(format!(
                "compressed payload exceeds maximum archive size for {:?}",
                meta.name
            ));
        }
        reader
            .seek(SeekFrom::Start(meta.data_start))
            .map_err(|err| format!("failed to seek to payload for {:?}: {err}", meta.name))?;
        let mut compressed = vec![0u8; meta.comp_size as usize];
        reader
            .read_exact(&mut compressed)
            .map_err(|err| format!("failed to read payload for {:?}: {err}", meta.name))?;

        let payload = decompress_zip_entry(
            &compressed,
            meta.method,
            meta.uncomp_size as usize,
            &meta.name,
        )?;

        let actual_crc = crc32fast::hash(&payload);
        if actual_crc != meta.crc32 {
            return Err(format!(
                "CRC-32 mismatch for zip entry {:?}: expected {:#010x}, got {actual_crc:#010x}",
                meta.name, meta.crc32
            ));
        }

        total_uncompressed = total_uncompressed
            .checked_add(payload.len())
            .filter(|&sum| sum <= MAX_ARCHIVE_BYTES)
            .ok_or_else(|| {
                format!("zip archive uncompressed total exceeds {MAX_ARCHIVE_BYTES} bytes")
            })?;

        let out_name = meta.canonical_name.unwrap_or(meta.name);
        entries.push((out_name, payload));
    }

    Ok(entries)
}

fn check_compression_ratio(
    method: u16,
    comp_size: u64,
    uncomp_size: u64,
    name: &str,
) -> Result<(), String> {
    if method != ZIP_METHOD_DEFLATE || uncomp_size == 0 {
        return Ok(());
    }
    if comp_size == 0 {
        return Err(format!(
            "zip entry {name:?} has zero compressed bytes for non-empty deflate payload"
        ));
    }
    let ratio_cap = comp_size.saturating_mul(MAX_ZIP_COMPRESSION_RATIO);
    if uncomp_size > ZIP_RATIO_CHECK_MIN_BYTES && uncomp_size > ratio_cap {
        return Err(format!(
            "zip entry {name:?} compression ratio exceeds maximum {MAX_ZIP_COMPRESSION_RATIO}:1"
        ));
    }
    Ok(())
}

fn find_eocd(zip_bytes: &[u8]) -> Option<usize> {
    let max_pos = zip_bytes.len().checked_sub(ZIP_EOCD_MIN_LEN)?;
    let min_pos = zip_bytes
        .len()
        .saturating_sub(ZIP_EOCD_MIN_LEN + usize::from(u16::MAX));
    for pos in (min_pos..=max_pos).rev() {
        if read_u32_le(zip_bytes, pos) == Some(ZIP_EOCD_SIGNATURE) {
            let comment_len = usize::from(read_u16_le(zip_bytes, pos + 20)?);
            if pos + ZIP_EOCD_MIN_LEN + comment_len == zip_bytes.len() {
                return Some(pos);
            }
        }
    }
    None
}

fn decompress_zip_entry(
    compressed: &[u8],
    method: u16,
    expected_len: usize,
    name: &str,
) -> Result<Vec<u8>, String> {
    match method {
        ZIP_METHOD_STORED => {
            if compressed.len() != expected_len {
                return Err(format!(
                    "stored zip entry {name:?} size mismatch: compressed={}, uncompressed={expected_len}",
                    compressed.len()
                ));
            }
            if compressed.len() > MAX_SAV_BYTES {
                return Err(format!(
                    "zip entry {name:?} exceeds maximum allowed size of {MAX_SAV_BYTES} bytes"
                ));
            }
            Ok(compressed.to_vec())
        }
        ZIP_METHOD_DEFLATE => {
            if compressed.is_empty() && expected_len > 0 {
                return Err(format!(
                    "zip entry {name:?} has zero compressed bytes for non-empty deflate payload"
                ));
            }
            let ratio_cap = (compressed.len() as u64)
                .saturating_mul(MAX_ZIP_COMPRESSION_RATIO)
                .max(ZIP_RATIO_CHECK_MIN_BYTES);
            let hard_cap = (MAX_SAV_BYTES as u64).min(ratio_cap);
            // Hard-bound reads so forged headers cannot trigger zip bombs or excessive ratios.
            let mut decoder = DeflateDecoder::new(compressed).take(hard_cap + 1);
            let mut out = Vec::with_capacity(expected_len.min(hard_cap as usize));
            decoder
                .read_to_end(&mut out)
                .map_err(|err| format!("failed to deflate-decode zip entry {name:?}: {err}"))?;
            if out.len() > MAX_SAV_BYTES {
                return Err(format!(
                    "zip entry {name:?} exceeded maximum allowed uncompressed size of {MAX_SAV_BYTES} bytes"
                ));
            }
            if (out.len() as u64) > hard_cap {
                return Err(format!(
                    "zip entry {name:?} compression ratio exceeds maximum {MAX_ZIP_COMPRESSION_RATIO}:1"
                ));
            }
            if out.len() != expected_len {
                return Err(format!(
                    "deflated zip entry {name:?} length mismatch: expected {expected_len}, got {}",
                    out.len()
                ));
            }
            Ok(out)
        }
        other => Err(format!(
            "unsupported zip compression method {other} for entry {name:?}"
        )),
    }
}

fn read_u16_le(buf: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice = buf.get(offset..end)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = buf.get(offset..end)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Validates that `bytes` is a non-empty, size-bounded, structurally valid WOLF `.sav` file.
///
/// Checksum mismatches are permitted when structural parsing succeeds, matching the
/// runtime's load-with-warning policy.
pub fn validate_save_bytes(bytes: &[u8], label: &str) -> Result<(), String> {
    if bytes.is_empty() {
        return Err(format!("{label}: save payload is empty"));
    }
    if bytes.len() > MAX_SAV_BYTES {
        return Err(format!(
            "{label}: save payload exceeds maximum allowed size of {MAX_SAV_BYTES} bytes ({} bytes)",
            bytes.len()
        ));
    }
    SaveFile::parse(bytes)
        .map(|_| ())
        .map_err(|err| format!("{label}: invalid WOLF .sav file ({err})"))
}

/// Creates a unique sibling `Save-backup-YYYYMMDD-HHMMSS` directory containing copies
/// of all transferable `.sav` files currently in `save_dir`.
///
/// Appends `-1`, `-2`, ... if the timestamped directory already exists. Returns
/// `Ok(None)` without creating any directory when `save_dir` does not exist or holds
/// no transferable `.sav` files.
pub fn create_save_backup(save_dir: &Path) -> Result<Option<PathBuf>, String> {
    if !save_dir.is_dir() {
        return Ok(None);
    }

    let saves = collect_transferable_saves(save_dir)?;
    if saves.is_empty() {
        return Ok(None);
    }

    let parent = match save_dir.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        Some(_) => Path::new("."),
        None => save_dir,
    };
    fs::create_dir_all(parent).map_err(|err| {
        format!(
            "failed to prepare backup parent directory {}: {err}",
            parent.display()
        )
    })?;

    let stamp = format_utc_timestamp(current_unix_secs());
    let backup_dir = create_unique_backup_dir(parent, &stamp)?;

    for (canonical_name, src_path) in &saves {
        let dst_path = backup_dir.join(canonical_name);
        if let Err(err) = fs::copy(src_path, &dst_path) {
            let _ = fs::remove_dir_all(&backup_dir);
            return Err(format!(
                "failed to back up {} into {}: {err}",
                src_path.display(),
                backup_dir.display()
            ));
        }
    }

    Ok(Some(backup_dir))
}

/// Exports all transferable `.sav` files (`System.sav` and `SaveDataNN.sav`) from
/// `save_dir` into a standard ZIP archive written atomically to `dest_zip`.
///
/// Ignores `_bg_resume.sav`, `.prev`, `.tmp`, symlinks, and unrelated files. Fails
/// gracefully if `save_dir` contains no transferable `.sav` files or if the archive
/// exceeds [`MAX_ARCHIVE_BYTES`].
pub fn export_save_zip(save_dir: &Path, dest_zip: &Path) -> Result<TransferReport, String> {
    export_save_zip_bounded(save_dir, dest_zip, MAX_ARCHIVE_BYTES)
}

/// Exports all transferable `.sav` files (`System.sav` and `SaveDataNN.sav`) from
/// `save_dir` into a standard ZIP archive written atomically to `dest_zip`, rejecting
/// archives larger than `max_bytes` before touching `dest_zip`.
pub fn export_save_zip_bounded(
    save_dir: &Path,
    dest_zip: &Path,
    max_bytes: usize,
) -> Result<TransferReport, String> {
    if !save_dir.is_dir() {
        return Err(format!(
            "save directory does not exist: {}",
            save_dir.display()
        ));
    }

    let saves = collect_transferable_saves(save_dir)?;
    if saves.is_empty() {
        return Err(format!(
            "no transferable .sav files found in {}",
            save_dir.display()
        ));
    }

    let mut entries = Vec::with_capacity(saves.len());
    let mut written_files = Vec::with_capacity(saves.len());
    for (canonical_name, path) in saves {
        let bytes = read_file_bounded(&path, MAX_SAV_BYTES, &canonical_name)?;
        written_files.push(canonical_name.clone());
        entries.push((canonical_name, bytes));
    }

    let zip_bytes = write_zip_entries(&entries)?;
    if zip_bytes.len() > max_bytes {
        return Err(format!(
            "exported zip archive exceeds maximum allowed size of {max_bytes} bytes ({} bytes)",
            zip_bytes.len()
        ));
    }
    write_bytes_atomic(dest_zip, &zip_bytes)?;

    Ok(TransferReport {
        written_files,
        removed_files: Vec::new(),
        backup_dir: None,
    })
}

/// Inspects a save ZIP archive in memory without modifying disk, returning the count
/// of validated transferable `.sav` files inside.
pub fn inspect_save_zip(src_zip: &Path) -> Result<usize, String> {
    let entries = load_and_validate_zip_entries(src_zip)?;
    Ok(entries.len())
}

/// Inspects a single `.sav` file in memory without modifying disk.
pub fn inspect_single_sav(src_path: &Path) -> Result<(), String> {
    let src_label = src_path.display().to_string();
    let bytes = read_file_bounded(src_path, MAX_SAV_BYTES, &src_label)?;
    validate_save_bytes(&bytes, &src_label)
}

fn load_and_validate_zip_entries(src_zip: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let src_label = src_zip.display().to_string();
    let meta = fs::symlink_metadata(src_zip)
        .map_err(|err| format!("failed to inspect {src_label}: {err}"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{src_label}: symlinks are not supported"));
    }
    let mut file =
        fs::File::open(src_zip).map_err(|err| format!("failed to open {src_label}: {err}"))?;
    let file_len = file
        .metadata()
        .map_err(|err| format!("failed to stat {src_label}: {err}"))?
        .len();
    if file_len > MAX_ARCHIVE_BYTES as u64 {
        return Err(format!(
            "{src_label}: file exceeds maximum allowed size of {MAX_ARCHIVE_BYTES} bytes ({file_len} bytes)"
        ));
    }

    let raw_entries = read_zip_entries_from_reader(&mut file, file_len, true)?;

    let mut validated_entries: Vec<(String, Vec<u8>)> = Vec::new();
    for (canonical_name, payload) in raw_entries {
        validate_save_bytes(&payload, &canonical_name)?;
        validated_entries.push((canonical_name, payload));
    }

    if validated_entries.is_empty() {
        return Err("zip archive contains no transferable .sav files".to_owned());
    }

    validated_entries.sort_by(|a, b| compare_save_names(&a.0, &b.0));
    Ok(validated_entries)
}

/// Imports a save ZIP archive into `save_dir`.
///
/// Performs full path validation and `SaveFile::parse` checks on every entry in memory
/// before creating a sibling `Save-backup-*` directory or modifying `save_dir`.
/// Atomically writes every imported `.sav`, removes existing `SaveData*.sav` slots
/// absent from the archive (never deleting `System.sav`), and deletes any stale
/// `_bg_resume.sav`.
///
/// If any I/O error occurs after creating `Save-backup-*`, attempts to roll back
/// `save_dir` from `backup_dir` and always reports the backup directory path in the
/// returned error message.
pub fn import_save_zip(save_dir: &Path, src_zip: &Path) -> Result<TransferReport, String> {
    import_save_zip_with_ops(save_dir, src_zip, write_bytes_atomic, remove_file_io)
}

fn remove_file_io(path: &Path) -> Result<(), String> {
    fs::remove_file(path).map_err(|err| {
        format!(
            "failed to remove obsolete save slot {}: {err}",
            path.display()
        )
    })
}

fn import_save_zip_with_ops<W, R>(
    save_dir: &Path,
    src_zip: &Path,
    mut write_fn: W,
    mut remove_fn: R,
) -> Result<TransferReport, String>
where
    W: FnMut(&Path, &[u8]) -> Result<(), String>,
    R: FnMut(&Path) -> Result<(), String>,
{
    let validated_entries = load_and_validate_zip_entries(src_zip)?;
    let seen_names: HashSet<String> = validated_entries
        .iter()
        .map(|(name, _)| name.clone())
        .collect();

    let backup_dir = create_save_backup(save_dir)?;
    let mut written_files = Vec::with_capacity(validated_entries.len());

    let apply_result: Result<Vec<String>, String> = (|| {
        fs::create_dir_all(save_dir).map_err(|err| {
            format!(
                "failed to create save directory {}: {err}",
                save_dir.display()
            )
        })?;

        for (canonical_name, payload) in &validated_entries {
            let target_path = save_dir.join(canonical_name);
            write_fn(&target_path, payload)?;
            written_files.push(canonical_name.clone());
        }

        // Remove numbered SaveData*.sav slots not present in the imported ZIP (and any
        // non-canonical-case duplicates on case-sensitive filesystems); never delete System.sav.
        let mut removed_files = Vec::new();
        for (existing_canonical, existing_path) in collect_all_transferable_entries(save_dir)? {
            let actual_name = existing_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            let is_non_canonical_dup =
                seen_names.contains(&existing_canonical) && actual_name != existing_canonical;
            let is_obsolete_slot = existing_canonical != SYSTEM_SAVE_FILENAME
                && !seen_names.contains(&existing_canonical);
            if !is_obsolete_slot && !is_non_canonical_dup {
                continue;
            }
            remove_fn(&existing_path)?;
            if is_obsolete_slot {
                removed_files.push(existing_canonical);
            }
        }
        removed_files.sort_by(|a, b| compare_save_names(a, b));

        remove_bg_resume_if_present(save_dir)?;
        Ok(removed_files)
    })();

    match apply_result {
        Ok(removed_files) => Ok(TransferReport {
            written_files,
            removed_files,
            backup_dir,
        }),
        Err(err) => Err(rollback_and_format_error(
            save_dir,
            backup_dir.as_deref(),
            &written_files,
            err,
        )),
    }
}

/// Attempts to restore `save_dir` to its pre-import state using `backup_dir` (and
/// removes any newly introduced files that did not exist in `backup_dir`), returning a
/// diagnostic error that always names `backup_dir` when present.
fn rollback_and_format_error(
    save_dir: &Path,
    backup_dir: Option<&Path>,
    written_files: &[String],
    original_err: String,
) -> String {
    let mut rollback_errors: Vec<String> = Vec::new();
    let mut backed_up_names: HashSet<String> = HashSet::new();

    if let Some(bk) = backup_dir {
        match collect_transferable_saves(bk) {
            Ok(backed_up) => {
                for (canonical_name, src_path) in backed_up {
                    backed_up_names.insert(canonical_name.clone());
                    let dst_path = save_dir.join(&canonical_name);
                    match read_file_bounded(&src_path, MAX_SAV_BYTES, &canonical_name) {
                        Ok(bytes) => {
                            if let Err(write_err) = write_bytes_atomic(&dst_path, &bytes) {
                                rollback_errors.push(write_err);
                            }
                        }
                        Err(read_err) => rollback_errors.push(read_err),
                    }
                }
            }
            Err(enum_err) => rollback_errors.push(enum_err),
        }
    }

    for written_name in written_files {
        if backed_up_names.contains(written_name) {
            continue;
        }
        let target_path = save_dir.join(written_name);
        if is_symlink_path(&target_path) {
            rollback_errors.push(format!(
                "refusing to remove symlink during rollback: {}",
                target_path.display()
            ));
            continue;
        }
        match fs::remove_file(&target_path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => rollback_errors.push(format!(
                "failed to remove partial file {}: {err}",
                target_path.display()
            )),
        }
    }

    match (backup_dir, rollback_errors.is_empty()) {
        (Some(bk), true) => format!(
            "{original_err} (rolled back save directory from backup {})",
            bk.display()
        ),
        (Some(bk), false) => format!(
            "{original_err} (backup directory: {}; rollback encountered errors: {})",
            bk.display(),
            rollback_errors.join("; ")
        ),
        (None, true) => format!("{original_err} (cleaned up partial files)"),
        (None, false) => format!(
            "{original_err} (partial cleanup errors: {})",
            rollback_errors.join("; ")
        ),
    }
}

/// Exports a single `.sav` file (`System.sav` or `SaveData01.sav..=SaveData04.sav`)
/// from `save_dir` atomically to `dest_path`.
pub fn export_single_sav(
    save_dir: &Path,
    target: SaveTarget,
    dest_path: &Path,
) -> Result<TransferReport, String> {
    let filename = target.filename()?;
    let src_path = save_dir.join(&filename);
    if !src_path.is_file() {
        return Err(format!("save file not found: {}", src_path.display()));
    }
    let bytes = read_file_bounded(&src_path, MAX_SAV_BYTES, &filename)?;
    validate_save_bytes(&bytes, &filename)?;
    write_bytes_atomic(dest_path, &bytes)?;

    Ok(TransferReport {
        written_files: vec![filename],
        removed_files: Vec::new(),
        backup_dir: None,
    })
}

/// Imports a single `.sav` file into `save_dir` at `target`.
///
/// Validates the input bytes in memory before creating an automatic backup or writing
/// to `save_dir`, replaces the target slot atomically, and removes any stale
/// `_bg_resume.sav`. Rolls back from `backup_dir` if writing fails after backup creation.
pub fn import_single_sav(
    save_dir: &Path,
    target: SaveTarget,
    src_path: &Path,
) -> Result<TransferReport, String> {
    let filename = target.filename()?;
    let src_label = src_path.display().to_string();
    let bytes = read_file_bounded(src_path, MAX_SAV_BYTES, &src_label)?;
    validate_save_bytes(&bytes, &src_label)?;

    let backup_dir = create_save_backup(save_dir)?;
    let mut written_files = Vec::new();
    let apply_result: Result<(), String> = (|| {
        fs::create_dir_all(save_dir).map_err(|err| {
            format!(
                "failed to create save directory {}: {err}",
                save_dir.display()
            )
        })?;

        let target_path = save_dir.join(&filename);
        write_bytes_atomic(&target_path, &bytes)?;
        written_files.push(filename.clone());
        remove_bg_resume_if_present(save_dir)?;
        Ok(())
    })();

    match apply_result {
        Ok(()) => Ok(TransferReport {
            written_files,
            removed_files: Vec::new(),
            backup_dir,
        }),
        Err(err) => Err(rollback_and_format_error(
            save_dir,
            backup_dir.as_deref(),
            &written_files,
            err,
        )),
    }
}

/// Validates a raw ZIP entry path for `import_save_zip`.
///
/// Strips at most one optional leading `Save/` prefix, rejects all path traversal or
/// nested directories, skips empty `Save/` directory markers and `manifest.txt`, and
/// requires all remaining files to pass [`is_transferable_save_name`].
fn normalize_zip_entry_name(raw_name: &str, data_is_empty: bool) -> Result<Option<String>, String> {
    if raw_name.is_empty()
        || raw_name.starts_with('/')
        || raw_name.contains('\\')
        || raw_name.contains('\0')
        || raw_name.contains("..")
        || raw_name.contains(':')
        || raw_name.bytes().any(|b| b < 0x20 || b == 0x7F)
    {
        return Err(format!("rejected unsafe zip entry path: {raw_name:?}"));
    }

    if raw_name.eq_ignore_ascii_case("Save/") && data_is_empty {
        return Ok(None);
    }

    let flat = if raw_name.len() > 5 && raw_name.as_bytes()[..5].eq_ignore_ascii_case(b"Save/") {
        &raw_name[5..]
    } else {
        raw_name
    };

    if flat.contains('/') {
        return Err(format!("rejected nested zip entry path: {raw_name:?}"));
    }

    if flat.eq_ignore_ascii_case(MANIFEST_FILENAME) {
        return Ok(None);
    }

    canonical_transferable_save_name(flat)
        .map(Some)
        .ok_or_else(|| format!("rejected non-transferable zip entry: {raw_name:?}"))
}

/// Collects regular (non-symlink) transferable `.sav` files in `save_dir`, sorted with
/// `System.sav` first followed by ascending `SaveDataNN.sav`.
fn collect_transferable_saves(save_dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let dir = fs::read_dir(save_dir).map_err(|err| {
        format!(
            "failed to read save directory {}: {err}",
            save_dir.display()
        )
    })?;

    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for entry in dir {
        let entry = entry
            .map_err(|err| format!("failed to enumerate entry in {}: {err}", save_dir.display()))?;
        let file_type = entry.file_type().map_err(|err| {
            format!(
                "failed to inspect file type for {}: {err}",
                entry.path().display()
            )
        })?;
        // Use `file_type()` directly so symlinks are skipped without dereferencing.
        if !file_type.is_file() {
            continue;
        }
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(canonical) = canonical_transferable_save_name(&file_name) else {
            continue;
        };
        if seen.insert(canonical.clone()) {
            out.push((canonical, entry.path()));
        }
    }

    out.sort_by(|a, b| compare_save_names(&a.0, &b.0));
    Ok(out)
}

/// Collects all regular (non-symlink) transferable `.sav` files in `save_dir` without
/// deduplicating case variants, so case-sensitive filesystems can clean up non-canonical
/// duplicates left alongside newly imported canonical filenames.
fn collect_all_transferable_entries(save_dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let dir = fs::read_dir(save_dir).map_err(|err| {
        format!(
            "failed to read save directory {}: {err}",
            save_dir.display()
        )
    })?;

    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for entry in dir {
        let entry = entry
            .map_err(|err| format!("failed to enumerate entry in {}: {err}", save_dir.display()))?;
        let file_type = entry.file_type().map_err(|err| {
            format!(
                "failed to inspect file type for {}: {err}",
                entry.path().display()
            )
        })?;
        if !file_type.is_file() {
            continue;
        }
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(canonical) = canonical_transferable_save_name(&file_name) else {
            continue;
        };
        out.push((canonical, entry.path()));
    }

    out.sort_by(|a, b| compare_save_names(&a.0, &b.0));
    Ok(out)
}

fn compare_save_names(a: &str, b: &str) -> std::cmp::Ordering {
    match (a == SYSTEM_SAVE_FILENAME, b == SYSTEM_SAVE_FILENAME) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.cmp(b),
    }
}

fn remove_bg_resume_if_present(save_dir: &Path) -> Result<(), String> {
    for name in [BG_RESUME_FILENAME, &format!("{BG_RESUME_FILENAME}.tmp")] {
        let bg_path = save_dir.join(name);
        match fs::remove_file(&bg_path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "failed to remove stale {}: {err}",
                    bg_path.display()
                ));
            }
        }
    }
    Ok(())
}

fn read_file_bounded(path: &Path, max_bytes: usize, label: &str) -> Result<Vec<u8>, String> {
    let file = fs::File::open(path).map_err(|err| format!("failed to open {label}: {err}"))?;
    if let Ok(meta) = file.metadata() {
        if meta.len() > max_bytes as u64 {
            return Err(format!(
                "{label}: file exceeds maximum allowed size of {max_bytes} bytes ({} bytes)",
                meta.len()
            ));
        }
    }
    let mut limited = file.take((max_bytes as u64) + 1);
    let mut bytes = Vec::new();
    limited
        .read_to_end(&mut bytes)
        .map_err(|err| format!("failed to read {label}: {err}"))?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "{label}: file exceeds maximum allowed size of {max_bytes} bytes"
        ));
    }
    Ok(bytes)
}

fn is_symlink_path(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Atomically writes raw bytes to `target` via a unique `create_new` sibling `.tmp`
/// file, `sync_all`, rename, and best-effort parent directory fsync. Rejects symlinks.
fn write_bytes_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|err| {
            format!(
                "failed to create destination directory {}: {err}",
                parent.display()
            )
        })?;
    }

    if is_symlink_path(target) {
        return Err(format!(
            "destination path {} is a symlink, refusing to overwrite",
            target.display()
        ));
    }

    if target.is_dir() {
        return Err(format!(
            "destination path {} is a directory, cannot overwrite with file",
            target.display()
        ));
    }

    let pid = std::process::id();
    let seq = ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = sibling_with_suffix(target, &format!(".{pid}.{seq}.tmp"));
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|err| {
                format!(
                    "failed to create temporary file {}: {err}",
                    tmp_path.display()
                )
            })?;
        if let Err(err) = file
            .write_all(bytes)
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all())
        {
            drop(file);
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "failed to write temporary file {}: {err}",
                tmp_path.display()
            ));
        }
    }

    let rename_res = match fs::rename(&tmp_path, target) {
        Ok(()) => Ok(()),
        Err(_) if !is_symlink_path(target) && target.is_file() => {
            let swap_path = sibling_with_suffix(target, &format!(".{pid}.{seq}.swap.tmp"));
            let _ = fs::remove_file(&swap_path);
            if let Err(err) = fs::rename(target, &swap_path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!(
                    "failed to stage existing file {} for replacement: {err}",
                    target.display()
                ));
            }
            match fs::rename(&tmp_path, target) {
                Ok(()) => {
                    let _ = fs::remove_file(&swap_path);
                    Ok(())
                }
                Err(commit_err) => {
                    let _ = fs::rename(&swap_path, target);
                    let _ = fs::remove_file(&tmp_path);
                    Err(format!(
                        "failed to commit replacement file {}: {commit_err}",
                        target.display()
                    ))
                }
            }
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            Err(format!(
                "failed to rename {} to {}: {err}",
                tmp_path.display(),
                target.display()
            ))
        }
    };
    if rename_res.is_ok() {
        sync_parent_dir_best_effort(target);
    }
    rename_res
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn create_unique_backup_dir(parent: &Path, stamp: &str) -> Result<PathBuf, String> {
    let base_name = format!("Save-backup-{stamp}");
    let first = parent.join(&base_name);
    match fs::create_dir(&first) {
        Ok(()) => return Ok(first),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => {
            return Err(format!(
                "failed to create backup directory {}: {err}",
                first.display()
            ));
        }
    }

    for suffix in 1u32..=10_000 {
        let candidate = parent.join(format!("{base_name}-{suffix}"));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!(
                    "failed to create backup directory {}: {err}",
                    candidate.display()
                ));
            }
        }
    }

    Err(format!(
        "exhausted unique backup directory names under {}",
        parent.display()
    ))
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Formats a Unix timestamp in seconds as UTC `YYYYMMDD-HHMMSS` using Howard Hinnant's
/// civil-from-days integer calendar conversion.
fn format_utc_timestamp(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    format!("{year:04}{m:02}{d:02}-{hour:02}{minute:02}{second:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wolf_shell_save_transfer_{label}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Builds a minimal, offline, structurally valid encrypted WOLF `.sav` fixture.
    fn synthetic_valid_save(label: &str) -> Vec<u8> {
        let mut name_raw = label.as_bytes().to_vec();
        name_raw.push(0);

        let mut plain = vec![0u8; wolf_save::HEADER_LEN];
        plain[0] = 0x11;
        plain[3] = 0x22;
        plain[6] = 0x55; // UTF-8 flag
        plain[9] = 0x33;
        plain.push(wolf_save::START_BYTE);
        plain.extend_from_slice(
            &u16::try_from(name_raw.len())
                .expect("label fits u16")
                .to_le_bytes(),
        );
        plain.extend_from_slice(&name_raw);
        plain.extend_from_slice(&0u16.to_le_bytes()); // file_version 0

        // SavePart1 (version 0): 56 zero bytes.
        plain.extend_from_slice(&[0u8; 56]);
        // SavePart2 (version 0): 170 zero bytes.
        plain.extend_from_slice(&[0u8; 170]);

        // SavePart3: one normal-variable row, one event list, one CSelf5 string.
        plain.extend_from_slice(&1u32.to_le_bytes()); // var1
        plain.extend_from_slice(&0u32.to_le_bytes()); // var2 = 0 groups
        plain.extend_from_slice(&1u32.to_le_bytes()); // var3 = 1 row
        plain.extend_from_slice(&2u32.to_le_bytes()); // row_counts[0]
        plain.extend_from_slice(&10u32.to_le_bytes());
        plain.extend_from_slice(&20u32.to_le_bytes());
        plain.extend_from_slice(&0u32.to_le_bytes()); // var4 = 0 mds1
        plain.extend_from_slice(&1u32.to_le_bytes()); // var5 = 1 list
        plain.push(1); // list_counts[0]
        plain.extend_from_slice(&5u32.to_le_bytes());
        plain.extend_from_slice(&1u32.to_le_bytes()); // var6 = 1 slot
        plain.push(1); // slot_counts[0]
        plain.extend_from_slice(&3u16.to_le_bytes());
        plain.extend_from_slice(&[b'o', b'k', 0]);

        plain.extend_from_slice(&[0u8; 82]); // SavePart4 (version 0)
        plain.extend_from_slice(&[0u8; 2]); // SavePart5 (version 0, 0 events)
        plain.extend_from_slice(&[0x6F, 0, 0, 0, 0]); // VariableDatabase, 0 types
        plain.push(0); // SavePart7 gate
        plain.push(wolf_save::END_BYTE);

        plain[2] = plain[wolf_save::CRYPT_START..]
            .iter()
            .fold(0u8, |acc, byte| acc.wrapping_add(*byte));

        let encrypted = wolf_save::encrypt(&plain).expect("encrypt synthetic save");
        let parsed = SaveFile::parse(&encrypted).expect("synthetic save must parse");
        assert!(parsed.checksum_ok());
        assert_eq!(parsed.name, label);
        encrypted
    }

    /// Constructs a raw single-entry ZIP with explicit header metadata (used to craft
    /// zip-bomb and forged-header fixtures).
    fn craft_raw_single_entry_zip(
        name: &str,
        method: u16,
        compressed: &[u8],
        declared_uncompressed: u32,
        crc32: u32,
    ) -> Vec<u8> {
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len() as u16;
        let comp_len = compressed.len() as u32;
        let mut out = Vec::new();

        out.extend_from_slice(&ZIP_LOCAL_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&ZIP_DOS_TIME_ZERO.to_le_bytes());
        out.extend_from_slice(&ZIP_DOS_DATE_EPOCH.to_le_bytes());
        out.extend_from_slice(&crc32.to_le_bytes());
        out.extend_from_slice(&comp_len.to_le_bytes());
        out.extend_from_slice(&declared_uncompressed.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(compressed);

        let cd_offset = out.len() as u32;
        out.extend_from_slice(&ZIP_CENTRAL_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&ZIP_DOS_TIME_ZERO.to_le_bytes());
        out.extend_from_slice(&ZIP_DOS_DATE_EPOCH.to_le_bytes());
        out.extend_from_slice(&crc32.to_le_bytes());
        out.extend_from_slice(&comp_len.to_le_bytes());
        out.extend_from_slice(&declared_uncompressed.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(name_bytes);

        let cd_size = (out.len() as u32) - cd_offset;
        out.extend_from_slice(&ZIP_EOCD_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn transferable_save_name_validation() {
        assert!(is_transferable_save_name("System.sav"));
        assert!(is_transferable_save_name("system.sav"));
        assert!(is_transferable_save_name("SaveData01.sav"));
        assert!(is_transferable_save_name("SaveData04.sav"));
        assert!(is_transferable_save_name("SaveData99.sav"));
        assert!(is_transferable_save_name("savedata12.sav"));

        for invalid in [
            "",
            "SaveData00.sav",
            "SaveData1.sav",
            "SaveData001.sav",
            "SaveDataAB.sav",
            "_bg_resume.sav",
            "SaveData01.sav.prev",
            "SaveData01.sav.tmp",
            "System.sav.prev",
            "Save/System.sav",
            "Save\\System.sav",
            "../System.sav",
            "..\\SaveData01.sav",
            "System.sav\0",
            "manifest.txt",
            "other.sav",
        ] {
            assert!(
                !is_transferable_save_name(invalid),
                "expected {invalid:?} to be rejected"
            );
        }
    }

    #[test]
    fn save_target_filenames_and_bounds() {
        assert_eq!(SaveTarget::System.filename().unwrap(), "System.sav");
        assert_eq!(SaveTarget::Slot(1).filename().unwrap(), "SaveData01.sav");
        assert_eq!(SaveTarget::Slot(2).filename().unwrap(), "SaveData02.sav");
        assert_eq!(SaveTarget::Slot(3).filename().unwrap(), "SaveData03.sav");
        assert_eq!(SaveTarget::Slot(4).filename().unwrap(), "SaveData04.sav");
        assert!(SaveTarget::Slot(0).filename().is_err());
        assert!(SaveTarget::Slot(5).filename().is_err());
    }

    #[test]
    fn utc_timestamp_formatting_matches_known_dates() {
        assert_eq!(format_utc_timestamp(0), "19700101-000000");
        // 2024-02-29 23:59:59 UTC (leap day)
        assert_eq!(format_utc_timestamp(1_709_251_199), "20240229-235959");
    }

    #[test]
    fn zip_roundtrip_stored_deflate_and_archive_comment() {
        let compressible = vec![b'A'; 4096];
        let tiny_incompressible = vec![0xDE, 0xAD, 0xBE, 0xEF];
        let empty = Vec::new();
        let entries = vec![
            ("System.sav".to_owned(), compressible.clone()),
            ("SaveData01.sav".to_owned(), tiny_incompressible.clone()),
            ("SaveData02.sav".to_owned(), empty.clone()),
        ];

        let mut zip = write_zip_entries(&entries).expect("write zip");
        // Verify first entry used Deflate (method 8) and tiny entry fell back to Stored (method 0).
        let first_method = read_u16_le(&zip, 8).unwrap();
        assert_eq!(first_method, ZIP_METHOD_DEFLATE);

        // Append a ZIP archive comment to exercise backwards EOCD scanning.
        let comment = b"imouto-life-save-archive-comment";
        let comment_len_pos = zip.len() - 2;
        zip[comment_len_pos..comment_len_pos + 2]
            .copy_from_slice(&(comment.len() as u16).to_le_bytes());
        zip.extend_from_slice(comment);

        let decoded = read_zip_entries(&zip).expect("read zip with comment");
        assert_eq!(decoded, entries);
    }

    #[test]
    fn zip_detects_crc_mismatch() {
        let payload = b"0123456789".to_vec();
        let mut zip =
            write_zip_entries(&[("SaveData01.sav".to_owned(), payload)]).expect("write zip");
        // Stored payload sits right after LFH (30) + filename ("SaveData01.sav" = 14) = 44.
        assert_eq!(read_u16_le(&zip, 8), Some(ZIP_METHOD_STORED));
        zip[44] ^= 0x01;

        let err = read_zip_entries(&zip).expect_err("corrupted byte must trigger CRC failure");
        assert!(
            err.contains("CRC-32"),
            "expected CRC-32 error message, got: {err}"
        );
    }

    #[test]
    fn zip_rejects_declared_and_forged_zip_bombs() {
        // Compress `MAX_SAV_BYTES + 1024` zeroes into a tiny deflate payload.
        let bomb_raw = vec![0u8; MAX_SAV_BYTES + 1024];
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(&bomb_raw).expect("compress bomb");
        let bomb_deflated = encoder.finish().expect("finish bomb");
        assert!(bomb_deflated.len() < 32 * 1024);
        let bomb_crc = crc32fast::hash(&bomb_raw);

        // Case 1: header honestly declares oversized uncompressed length.
        let declared_bomb = craft_raw_single_entry_zip(
            "SaveData01.sav",
            ZIP_METHOD_DEFLATE,
            &bomb_deflated,
            bomb_raw.len() as u32,
            bomb_crc,
        );
        let err1 = read_zip_entries(&declared_bomb).expect_err("oversized entry must fail");
        assert!(err1.contains("exceeding maximum"));

        // Case 2: forged header lies that uncompressed size is 64 bytes while stream inflates past MAX_SAV_BYTES.
        let forged_bomb = craft_raw_single_entry_zip(
            "SaveData01.sav",
            ZIP_METHOD_DEFLATE,
            &bomb_deflated,
            64,
            bomb_crc,
        );
        let err2 = read_zip_entries(&forged_bomb).expect_err("forged zip bomb must fail");
        assert!(
            err2.contains("compression ratio")
                || err2.contains("exceeded maximum allowed uncompressed size"),
            "unexpected forged bomb error: {err2}"
        );
    }

    #[test]
    fn zip_import_rejects_traversal_and_invalid_entries_with_zero_disk_mutation() {
        let root = unique_temp_dir("traversal");
        let save_dir = root.join("Save");
        fs::create_dir_all(&save_dir).unwrap();
        let orig_sys = synthetic_valid_save("orig_sys");
        fs::write(save_dir.join("System.sav"), &orig_sys).unwrap();

        let valid_sav = synthetic_valid_save("payload");
        let bad_cases = [
            "../System.sav",
            "Save/../System.sav",
            "Save/sub/SaveData01.sav",
            "Other/SaveData01.sav",
            "/System.sav",
            "Save\\SaveData01.sav",
            "_bg_resume.sav",
            "SaveData01.sav.prev",
            "notes.txt",
        ];

        for (idx, bad_name) in bad_cases.iter().enumerate() {
            let zip_bytes =
                write_zip_entries(&[((*bad_name).to_owned(), valid_sav.clone())]).unwrap();
            let zip_path = root.join(format!("bad_{idx}.zip"));
            fs::write(&zip_path, zip_bytes).unwrap();

            let err = import_save_zip(&save_dir, &zip_path)
                .expect_err(&format!("expected {bad_name:?} to be rejected"));
            assert!(!err.is_empty());
        }

        // Verify zero backups were created and System.sav is untouched.
        assert_eq!(fs::read(save_dir.join("System.sav")).unwrap(), orig_sys);
        let backup_dirs: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("Save-backup-"))
            .collect();
        assert!(backup_dirs.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn export_and_import_zip_roundtrip_preserves_system_removes_absent_slots_and_cleans_bg_resume()
    {
        let root = unique_temp_dir("roundtrip");
        let src_save_dir = root.join("SrcSave");
        fs::create_dir_all(&src_save_dir).unwrap();

        let slot1_bytes = synthetic_valid_save("slot1_v2");
        let slot3_bytes = synthetic_valid_save("slot3_v2");
        fs::write(src_save_dir.join("SaveData01.sav"), &slot1_bytes).unwrap();
        fs::write(src_save_dir.join("SaveData03.sav"), &slot3_bytes).unwrap();
        // Ignored artifacts that must never be exported.
        fs::write(src_save_dir.join(BG_RESUME_FILENAME), b"stale").unwrap();
        fs::write(src_save_dir.join("SaveData01.sav.prev"), b"prev").unwrap();
        fs::write(src_save_dir.join("SaveData01.sav.tmp"), b"tmp").unwrap();

        let zip_path = root.join("backup.zip");
        let export_report = export_save_zip(&src_save_dir, &zip_path).expect("export zip");
        assert_eq!(
            export_report.written_files,
            vec!["SaveData01.sav", "SaveData03.sav"]
        );
        assert!(export_report.backup_dir.is_none());

        // Destination Save/ initially holds System.sav, SaveData01.sav, SaveData02.sav, and _bg_resume.sav.
        let dst_parent = root.join("PlayerData");
        let dst_save_dir = dst_parent.join("Save");
        fs::create_dir_all(&dst_save_dir).unwrap();
        let existing_sys = synthetic_valid_save("existing_system");
        let existing_slot1 = synthetic_valid_save("existing_slot1");
        let existing_slot2 = synthetic_valid_save("existing_slot2");
        fs::write(dst_save_dir.join("System.sav"), &existing_sys).unwrap();
        fs::write(dst_save_dir.join("SaveData01.sav"), &existing_slot1).unwrap();
        fs::write(dst_save_dir.join("SaveData02.sav"), &existing_slot2).unwrap();
        fs::write(dst_save_dir.join(BG_RESUME_FILENAME), b"crash-snap").unwrap();

        let import_report = import_save_zip(&dst_save_dir, &zip_path).expect("import zip");
        assert_eq!(
            import_report.written_files,
            vec!["SaveData01.sav", "SaveData03.sav"]
        );
        assert_eq!(import_report.removed_files, vec!["SaveData02.sav"]);

        // System.sav must be preserved because it was absent from the imported ZIP.
        assert_eq!(
            fs::read(dst_save_dir.join("System.sav")).unwrap(),
            existing_sys
        );
        assert_eq!(
            fs::read(dst_save_dir.join("SaveData01.sav")).unwrap(),
            slot1_bytes
        );
        assert_eq!(
            fs::read(dst_save_dir.join("SaveData03.sav")).unwrap(),
            slot3_bytes
        );
        assert!(!dst_save_dir.join("SaveData02.sav").exists());
        assert!(!dst_save_dir.join(BG_RESUME_FILENAME).exists());

        // Backup directory must exist next to Save/ and contain the pre-import saves.
        let backup_dir = import_report.backup_dir.expect("backup dir created");
        assert_eq!(backup_dir.parent(), Some(dst_parent.as_path()));
        assert!(backup_dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("Save-backup-"));
        assert_eq!(
            fs::read(backup_dir.join("System.sav")).unwrap(),
            existing_sys
        );
        assert_eq!(
            fs::read(backup_dir.join("SaveData01.sav")).unwrap(),
            existing_slot1
        );
        assert_eq!(
            fs::read(backup_dir.join("SaveData02.sav")).unwrap(),
            existing_slot2
        );
        assert!(!backup_dir.join(BG_RESUME_FILENAME).exists());

        // A second immediate backup in the same second must pick a unique `-1` sibling suffix.
        let second_backup = create_save_backup(&dst_save_dir)
            .expect("second backup")
            .expect("second backup dir");
        assert_ne!(second_backup, backup_dir);
        assert!(second_backup.is_dir());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn import_zip_accepts_optional_flat_save_prefix_and_manifest() {
        let root = unique_temp_dir("save_prefix");
        let save_dir = root.join("Save");
        let sys_bytes = synthetic_valid_save("prefixed_sys");
        let slot4_bytes = synthetic_valid_save("prefixed_slot4");

        let zip_bytes = write_zip_entries(&[
            ("Save/".to_owned(), Vec::new()),
            (
                "Save/manifest.txt".to_owned(),
                b"app=Imouto Life\n".to_vec(),
            ),
            ("Save/System.sav".to_owned(), sys_bytes.clone()),
            ("Save/SaveData04.sav".to_owned(), slot4_bytes.clone()),
        ])
        .unwrap();
        let zip_path = root.join("folder.zip");
        fs::write(&zip_path, zip_bytes).unwrap();

        let report = import_save_zip(&save_dir, &zip_path).expect("import prefixed zip");
        assert_eq!(report.written_files, vec!["System.sav", "SaveData04.sav"]);
        assert!(report.backup_dir.is_none()); // Save/ did not exist yet.
        assert_eq!(fs::read(save_dir.join("System.sav")).unwrap(), sys_bytes);
        assert_eq!(
            fs::read(save_dir.join("SaveData04.sav")).unwrap(),
            slot4_bytes
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn single_sav_export_and_import_for_system_and_slots() {
        let root = unique_temp_dir("single");
        let save_dir = root.join("Save");
        fs::create_dir_all(&save_dir).unwrap();

        let orig_sys = synthetic_valid_save("orig_sys");
        let orig_slot2 = synthetic_valid_save("orig_slot2");
        fs::write(save_dir.join("System.sav"), &orig_sys).unwrap();
        fs::write(save_dir.join("SaveData02.sav"), &orig_slot2).unwrap();
        fs::write(save_dir.join(BG_RESUME_FILENAME), b"stale-bg").unwrap();

        // Export Slot(2) to a standalone path.
        let exported_path = root.join("exported_slot2.sav");
        let exp = export_single_sav(&save_dir, SaveTarget::Slot(2), &exported_path)
            .expect("export single slot");
        assert_eq!(exp.written_files, vec!["SaveData02.sav"]);
        assert_eq!(fs::read(&exported_path).unwrap(), orig_slot2);

        // Import into Slot(4) without disturbing System.sav or SaveData02.sav.
        let imp4 = import_single_sav(&save_dir, SaveTarget::Slot(4), &exported_path)
            .expect("import slot 4");
        assert_eq!(imp4.written_files, vec!["SaveData04.sav"]);
        assert!(imp4.removed_files.is_empty());
        assert!(imp4.backup_dir.is_some());
        assert_eq!(
            fs::read(save_dir.join("SaveData04.sav")).unwrap(),
            orig_slot2
        );
        assert_eq!(fs::read(save_dir.join("System.sav")).unwrap(), orig_sys);
        assert_eq!(
            fs::read(save_dir.join("SaveData02.sav")).unwrap(),
            orig_slot2
        );
        assert!(!save_dir.join(BG_RESUME_FILENAME).exists());

        // Import a new System.sav.
        let new_sys = synthetic_valid_save("new_sys");
        let new_sys_path = root.join("incoming_system.sav");
        fs::write(&new_sys_path, &new_sys).unwrap();
        let imp_sys =
            import_single_sav(&save_dir, SaveTarget::System, &new_sys_path).expect("import system");
        assert_eq!(imp_sys.written_files, vec!["System.sav"]);
        assert_eq!(fs::read(save_dir.join("System.sav")).unwrap(), new_sys);

        // Invalid slot index is rejected cleanly.
        assert!(import_single_sav(&save_dir, SaveTarget::Slot(5), &new_sys_path).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_sav_rejection_causes_zero_disk_mutation() {
        let root = unique_temp_dir("corrupt");
        let save_dir = root.join("Save");
        fs::create_dir_all(&save_dir).unwrap();

        let orig_slot1 = synthetic_valid_save("precious_slot1");
        fs::write(save_dir.join("SaveData01.sav"), &orig_slot1).unwrap();
        fs::write(save_dir.join(BG_RESUME_FILENAME), b"keep-until-valid").unwrap();

        // Case 1: corrupt single `.sav` file.
        let bad_sav_path = root.join("corrupt.sav");
        fs::write(&bad_sav_path, b"not a valid wolf save file at all").unwrap();
        assert!(import_single_sav(&save_dir, SaveTarget::Slot(1), &bad_sav_path).is_err());

        // Case 2: ZIP containing one valid `.sav` and one corrupt `.sav` must abort atomically.
        let good_sav = synthetic_valid_save("good_slot2");
        let mixed_zip_bytes = write_zip_entries(&[
            ("SaveData02.sav".to_owned(), good_sav),
            ("SaveData01.sav".to_owned(), b"corrupt-payload".to_vec()),
        ])
        .unwrap();
        let mixed_zip_path = root.join("mixed.zip");
        fs::write(&mixed_zip_path, mixed_zip_bytes).unwrap();
        assert!(import_save_zip(&save_dir, &mixed_zip_path).is_err());

        // Confirm zero disk mutations occurred: SaveData01 unchanged, SaveData02 not created,
        // _bg_resume.sav untouched, and no Save-backup-* directory created.
        assert_eq!(
            fs::read(save_dir.join("SaveData01.sav")).unwrap(),
            orig_slot1
        );
        assert!(!save_dir.join("SaveData02.sav").exists());
        assert!(save_dir.join(BG_RESUME_FILENAME).exists());
        let backup_dirs: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("Save-backup-"))
            .collect();
        assert!(backup_dirs.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn import_zip_rolls_back_on_mid_write_failure_and_reports_backup_dir() {
        let root = unique_temp_dir("rollback_write");
        let save_dir = root.join("Save");
        fs::create_dir_all(&save_dir).unwrap();

        let orig_sys = synthetic_valid_save("orig_sys");
        let orig_slot1 = synthetic_valid_save("orig_slot1");
        let orig_slot2 = synthetic_valid_save("orig_slot2");
        fs::write(save_dir.join("System.sav"), &orig_sys).unwrap();
        fs::write(save_dir.join("SaveData01.sav"), &orig_slot1).unwrap();
        fs::write(save_dir.join("SaveData02.sav"), &orig_slot2).unwrap();

        let new_sys = synthetic_valid_save("new_sys");
        let new_slot1 = synthetic_valid_save("new_slot1");
        let new_slot3 = synthetic_valid_save("new_slot3");
        let zip_bytes = write_zip_entries(&[
            ("System.sav".to_owned(), new_sys),
            ("SaveData01.sav".to_owned(), new_slot1),
            ("SaveData03.sav".to_owned(), new_slot3),
        ])
        .unwrap();
        let zip_path = root.join("incoming.zip");
        fs::write(&zip_path, zip_bytes).unwrap();
        assert_eq!(inspect_save_zip(&zip_path).unwrap(), 3);

        // Fail on the 3rd write (SaveData03.sav) after System.sav and SaveData01.sav were overwritten.
        let mut writes = 0usize;
        let err = import_save_zip_with_ops(
            &save_dir,
            &zip_path,
            |target, bytes| {
                writes += 1;
                if writes == 3 {
                    return Err(format!("simulated ENOSPC writing {}", target.display()));
                }
                write_bytes_atomic(target, bytes)
            },
            remove_file_io,
        )
        .expect_err("mid-write failure must return Err");

        // Error message must expose the Save-backup-* directory path.
        assert!(
            err.contains("Save-backup-"),
            "error should include backup dir path, got: {err}"
        );

        // All pre-import saves must be restored and SaveData03.sav must not exist.
        assert_eq!(fs::read(save_dir.join("System.sav")).unwrap(), orig_sys);
        assert_eq!(
            fs::read(save_dir.join("SaveData01.sav")).unwrap(),
            orig_slot1
        );
        assert_eq!(
            fs::read(save_dir.join("SaveData02.sav")).unwrap(),
            orig_slot2
        );
        assert!(!save_dir.join("SaveData03.sav").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn import_zip_rolls_back_on_obsolete_slot_delete_failure_and_removes_new_slots() {
        let root = unique_temp_dir("rollback_delete");
        let save_dir = root.join("Save");
        fs::create_dir_all(&save_dir).unwrap();

        let orig_sys = synthetic_valid_save("orig_sys");
        let orig_slot2 = synthetic_valid_save("orig_slot2");
        fs::write(save_dir.join("System.sav"), &orig_sys).unwrap();
        fs::write(save_dir.join("SaveData02.sav"), &orig_slot2).unwrap();

        let new_sys = synthetic_valid_save("new_sys");
        let new_slot3 = synthetic_valid_save("new_slot3");
        let zip_bytes = write_zip_entries(&[
            ("System.sav".to_owned(), new_sys),
            ("SaveData03.sav".to_owned(), new_slot3),
        ])
        .unwrap();
        let zip_path = root.join("incoming.zip");
        fs::write(&zip_path, zip_bytes).unwrap();

        // All writes succeed (System.sav overwritten, SaveData03.sav added), then deleting SaveData02.sav fails.
        let err = import_save_zip_with_ops(&save_dir, &zip_path, write_bytes_atomic, |path| {
            Err(format!(
                "simulated permission denied removing {}",
                path.display()
            ))
        })
        .expect_err("delete failure must return Err");

        assert!(
            err.contains("Save-backup-"),
            "error should include backup dir path, got: {err}"
        );

        // System.sav must be restored to original, SaveData02 preserved, and newly added SaveData03 removed.
        assert_eq!(fs::read(save_dir.join("System.sav")).unwrap(), orig_sys);
        assert_eq!(
            fs::read(save_dir.join("SaveData02.sav")).unwrap(),
            orig_slot2
        );
        assert!(!save_dir.join("SaveData03.sav").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn import_zip_real_fs_failure_rolls_back_cleanly() {
        let root = unique_temp_dir("rollback_real_fs");
        let save_dir = root.join("Save");
        fs::create_dir_all(&save_dir).unwrap();

        let orig_slot1 = synthetic_valid_save("orig_slot1");
        fs::write(save_dir.join("SaveData01.sav"), &orig_slot1).unwrap();
        // Place a non-empty directory at SaveData02.sav so real `write_bytes_atomic`
        // fails after overwriting SaveData01.sav.
        let blocker_dir = save_dir.join("SaveData02.sav");
        fs::create_dir_all(&blocker_dir).unwrap();
        fs::write(blocker_dir.join("lock.txt"), b"x").unwrap();

        let new_slot1 = synthetic_valid_save("new_slot1");
        let new_slot2 = synthetic_valid_save("new_slot2");
        let zip_bytes = write_zip_entries(&[
            ("SaveData01.sav".to_owned(), new_slot1),
            ("SaveData02.sav".to_owned(), new_slot2),
        ])
        .unwrap();
        let zip_path = root.join("blocked.zip");
        fs::write(&zip_path, zip_bytes).unwrap();

        let err = import_save_zip(&save_dir, &zip_path)
            .expect_err("directory blocking SaveData02.sav must fail");
        assert!(
            err.contains("Save-backup-"),
            "error should include backup dir path, got: {err}"
        );
        // SaveData01.sav must have been rolled back to its original pre-import contents.
        assert_eq!(
            fs::read(save_dir.join("SaveData01.sav")).unwrap(),
            orig_slot1
        );
        // Temporary file must not linger.
        assert!(!save_dir.join("SaveData02.sav.tmp").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inspect_single_sav_validates_without_touching_save_dir() {
        let root = unique_temp_dir("inspect_single");
        let good_path = root.join("good.sav");
        let bad_path = root.join("bad.sav");
        fs::write(&good_path, synthetic_valid_save("ok")).unwrap();
        fs::write(&bad_path, b"corrupt").unwrap();

        assert!(inspect_single_sav(&good_path).is_ok());
        assert!(inspect_single_sav(&bad_path).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_rejects_overlapping_ranges_symlinks_ratio_bombs_and_duplicates() {
        // 1. Overlapping `[local_offset, data_end)` ranges (matching names so overlap check runs).
        let payload = b"abcdef".to_vec();
        let mut overlap = write_zip_entries(&[
            ("SaveData01.sav".to_owned(), payload.clone()),
            ("SaveData01.sav".to_owned(), payload),
        ])
        .unwrap();
        let eocd_pos = find_eocd(&overlap).unwrap();
        let cd_offset = read_u32_le(&overlap, eocd_pos + 16).unwrap() as usize;
        let first_entry_len = ZIP_CDH_FIXED_LEN + "SaveData01.sav".len();
        let second_local_off_pos = cd_offset + first_entry_len + 42;
        overlap[second_local_off_pos..second_local_off_pos + 4]
            .copy_from_slice(&0u32.to_le_bytes());
        let err_overlap = read_zip_entries(&overlap).expect_err("overlapping entries must fail");
        assert!(
            err_overlap.contains("overlapping"),
            "unexpected overlap error: {err_overlap}"
        );

        // 2. Unix S_IFLNK symlink entry.
        let mut sym =
            write_zip_entries(&[("SaveData01.sav".to_owned(), b"target".to_vec())]).unwrap();
        let sym_eocd = find_eocd(&sym).unwrap();
        let sym_cd = read_u32_le(&sym, sym_eocd + 16).unwrap() as usize;
        // version_made_by upper byte = 3 (Unix)
        sym[sym_cd + 4..sym_cd + 6]
            .copy_from_slice(&((u16::from(ZIP_MADE_BY_UNIX) << 8) | 20).to_le_bytes());
        // external_file_attributes upper 16 bits = S_IFLNK | 0o777
        let symlink_attrs: u32 = (UNIX_S_IFLNK | 0o777) << 16;
        sym[sym_cd + 38..sym_cd + 42].copy_from_slice(&symlink_attrs.to_le_bytes());
        let err_sym = read_zip_entries(&sym).expect_err("Unix symlink entry must fail");
        assert!(
            err_sym.contains("symlink"),
            "unexpected symlink error: {err_sym}"
        );

        // 3. High compression ratio bomb under MAX_SAV_BYTES (256 KiB of zeroes -> ~300 bytes).
        let ratio_raw = vec![0u8; 256 * 1024];
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&ratio_raw).unwrap();
        let ratio_deflated = enc.finish().unwrap();
        let ratio_crc = crc32fast::hash(&ratio_raw);
        let ratio_zip = craft_raw_single_entry_zip(
            "SaveData01.sav",
            ZIP_METHOD_DEFLATE,
            &ratio_deflated,
            ratio_raw.len() as u32,
            ratio_crc,
        );
        let err_ratio = read_zip_entries(&ratio_zip).expect_err("high-ratio zip must fail");
        assert!(
            err_ratio.contains("ratio"),
            "unexpected ratio error: {err_ratio}"
        );

        // 4. Duplicate normalized filenames rejected before extraction.
        let root = unique_temp_dir("dup_zip");
        let dup_zip_path = root.join("dup.zip");
        let valid = synthetic_valid_save("dup");
        let dup_zip = write_zip_entries(&[
            ("SaveData01.sav".to_owned(), valid.clone()),
            ("Save/savedata01.sav".to_owned(), valid),
        ])
        .unwrap();
        fs::write(&dup_zip_path, dup_zip).unwrap();
        let err_dup = inspect_save_zip(&dup_zip_path).expect_err("duplicate entries must fail");
        assert!(
            err_dup.contains("duplicate"),
            "unexpected duplicate error: {err_dup}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn write_bytes_atomic_creates_unique_temp_and_cleans_up() {
        let root = unique_temp_dir("atomic_bytes");
        let target = root.join("Save").join("System.sav");
        write_bytes_atomic(&target, b"first").expect("write first");
        assert_eq!(fs::read(&target).unwrap(), b"first");
        write_bytes_atomic(&target, b"second").expect("overwrite second");
        assert_eq!(fs::read(&target).unwrap(), b"second");
        let leftovers: Vec<_> = fs::read_dir(root.join("Save"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
        let _ = fs::remove_dir_all(&root);
    }
}
