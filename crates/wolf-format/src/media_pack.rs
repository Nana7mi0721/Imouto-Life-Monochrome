//! Read-only, obfuscated media pack (`Data/media.pak`).
//!
//! Version 2 adds per-entry zstd compression; the reader also accepts version 1
//! packs, which stored every body uncompressed. A plaintext 32-byte header points
//! at an obfuscated index at the end of the file, while every stored body starts
//! at a 16-byte-aligned absolute offset. A fixed 32-byte seed drives a splitmix64
//! XOR stream selected by the byte's absolute offset. That lets the reader
//! decrypt any range without loading the whole pack and avoids the repeating-XOR
//! pattern of a whole-file stream.
//!
//! Only media directories belong in this pack. Databases, maps, saves and mod
//! overlays stay as plain files on disk; [`crate::media_pack`] does not impose
//! that policy itself, the packer's manifest and include filters do.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use crate::dxarchive::crc32_for_pack as crc32;

/// Current file magic. The trailing digit is also the format's major version.
pub const MAGIC: [u8; 8] = *b"WOLFMPK2";

/// Version-1 file magic, still accepted by the reader.
pub const MAGIC_V1: [u8; 8] = *b"WOLFMPK1";

/// On-disk format version.
pub const VERSION: u16 = 2;

/// Plaintext header size.
pub const HEADER_SIZE: u64 = 32;

/// Every file body starts at a multiple of this many bytes.
pub const DATA_ALIGNMENT: u64 = 16;

/// Extensions probed when a requested name has none.
pub const PROBE_EXTENSIONS: [&str; 5] = ["png", "jpg", "bmp", "jpeg", "webp"];

/// Stack buffer used for ASCII case-folding and extension probing.
/// Leaves room for `.` plus the longest entry in [`PROBE_EXTENSIONS`].
const STACK_PROBE_BUF: usize = 512;
const STACK_PROBE_MAX_PATH: usize = 500;

/// Fixed 32-byte seed for the deterministic XOR stream.
///
/// This is obfuscation for a read-only media package, not authentication or
/// encryption at rest.
const SEED: [u8; 32] = [
    0x9F, 0x2E, 0x4B, 0xD7, 0x18, 0x63, 0xA5, 0x0C, 0xE4, 0x71, 0x35, 0x8A, 0xC2, 0x5D, 0x90, 0x26,
    0x6B, 0xF3, 0x04, 0xBE, 0x57, 0xA1, 0xD8, 0x39, 0x82, 0x4C, 0xEF, 0x16, 0x75, 0xB0, 0x2D, 0x9A,
];

const STREAM_BLOCK: u64 = 64;
const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;
const INDEX_FIXED_V1: usize = 2 + 8 + 8 + 4;
/// v2: path length, offset, stored size, raw size, CRC, codec, reserved.
const INDEX_FIXED: usize = 2 + 8 + 8 + 8 + 4 + 1 + 1;

/// Refuse to allocate an index larger than this when opening a pack.
///
/// A real index for this title is well under 1 MiB. The bound keeps a damaged
/// or hostile header from turning `open()` into a multi-gigabyte allocation
/// before any entry is validated.
pub const MAX_INDEX_BYTES: u64 = 32 * 1024 * 1024;

/// Refuse entries that claim an implausible decoded size.
///
/// Large background plates are the biggest assets and stay far below this.
/// Mobile builds tighten the cap to reduce OOM risk on constrained devices.
#[cfg(any(target_os = "android", target_os = "ios", target_env = "ohos"))]
const MAX_ENTRY_RAW_BYTES: u64 = 128 * 1024 * 1024;
#[cfg(not(any(target_os = "android", target_os = "ios", target_env = "ohos")))]
const MAX_ENTRY_RAW_BYTES: u64 = 512 * 1024 * 1024;

/// Minimum allowed floor for zstd entry expansion checks (1 MiB), aligned with
/// DXArchive so small solid-colour or silent assets remain readable.
const ZSTD_RATIO_FLOOR: u64 = 1024 * 1024;

/// Maximum decompression ratio allowed for a zstd entry body, aligned with
/// DXArchive's `MAX_ENTRY_EXPANSION_RATIO`.
const MAX_ZSTD_EXPANSION_RATIO: u64 = crate::dxarchive::MAX_ENTRY_EXPANSION_RATIO as u64;

/// Below this size zstd's frame overhead usually outweighs the saving.
pub const ZSTD_MIN_BYTES: usize = 128;

/// Default zstd level for release media packs.
pub const DEFAULT_ZSTD_LEVEL: i32 = 9;

/// v2 body encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum BodyCodec {
    Store = 0,
    Zstd = 1,
}

impl BodyCodec {
    fn from_u8(value: u8) -> Result<Self, MediaPackError> {
        match value {
            0 => Ok(Self::Store),
            1 => Ok(Self::Zstd),
            other => Err(corrupt(format!("unsupported body codec {other}"))),
        }
    }
}

/// How [`MediaPackWriter`] stores entry bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionPolicy {
    /// Store every body verbatim.
    Store,
    /// Compress each body with zstd when that makes the stored body smaller.
    Auto,
}

/// Why a media pack could not be opened, read or written.
#[derive(Debug)]
pub enum MediaPackError {
    /// An open, seek, read or write failed.
    Io {
        /// Path the operation targeted.
        path: PathBuf,
        /// Operating-system error.
        source: std::io::Error,
    },
    /// The pack header or index is malformed.
    Corrupt {
        /// Human-readable description.
        detail: String,
    },
    /// A relative path violates the pack's path rules.
    InvalidPath {
        /// Offending path.
        path: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// The same path was supplied twice, including with different case.
    DuplicatePath {
        /// The duplicate path.
        path: String,
    },
    /// A source file is missing or is not a regular file.
    Source {
        /// Requested source path.
        path: PathBuf,
        /// Why it was rejected.
        detail: String,
    },
    /// A body's CRC-32 did not match the index.
    CrcMismatch {
        /// Path named by the index.
        path: String,
        /// CRC stored in the index.
        expected: u32,
        /// CRC computed from the decrypted bytes.
        actual: u32,
    },
    /// The internal file lock was poisoned by a panicking reader.
    LockPoisoned,
}

impl fmt::Display for MediaPackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "cannot access {}: {source}", path.display()),
            Self::Corrupt { detail } => write!(f, "corrupt media pack: {detail}"),
            Self::InvalidPath { path, reason } => {
                write!(f, "invalid media pack path {path:?}: {reason}")
            }
            Self::DuplicatePath { path } => {
                write!(f, "duplicate media pack path (case-insensitive): {path}")
            }
            Self::Source { path, detail } => {
                write!(f, "cannot pack {}: {detail}", path.display())
            }
            Self::CrcMismatch {
                path,
                expected,
                actual,
            } => write!(
                f,
                "media pack CRC mismatch for {path}: expected {expected:08X}, got {actual:08X}"
            ),
            Self::LockPoisoned => write!(f, "media pack file lock is poisoned"),
        }
    }
}

impl std::error::Error for MediaPackError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn corrupt(detail: impl Into<String>) -> MediaPackError {
    MediaPackError::Corrupt {
        detail: detail.into(),
    }
}

fn io_error(path: &Path, source: std::io::Error) -> MediaPackError {
    MediaPackError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn check_zstd_bounds(path: &str, stored_size: u64, raw_size: u64) -> Result<(), MediaPackError> {
    if raw_size < ZSTD_MIN_BYTES as u64 {
        return Err(corrupt(format!(
            "{path} declares an implausibly small zstd body"
        )));
    }
    if stored_size == 0 {
        return Err(corrupt(format!("{path} declares an empty zstd body")));
    }
    if stored_size > raw_size {
        return Err(corrupt(format!(
            "{path} stores {stored_size} zstd byte(s), exceeding declared raw size {raw_size}"
        )));
    }
    let max_expected = stored_size
        .max(1024)
        .saturating_mul(MAX_ZSTD_EXPANSION_RATIO)
        .max(ZSTD_RATIO_FLOOR);
    if raw_size > max_expected {
        return Err(corrupt(format!(
            "{path} declares a {raw_size}-byte body, exceeding max zstd expansion bound {max_expected} for {stored_size} stored byte(s)"
        )));
    }
    Ok(())
}

/// The canonical path rules shared by the writer and the reader.
///
/// Paths are UTF-8, use `/`, are relative, and contain no empty segment, `.`,
/// `..`, backslash, NUL or colon. The colon rule also rejects Windows drive
/// letters and alternate data streams.
pub fn validate_path(path: &str) -> Result<(), MediaPackError> {
    if path.is_empty() {
        return Err(MediaPackError::InvalidPath {
            path: path.to_owned(),
            reason: "empty path",
        });
    }
    if path.len() > usize::from(u16::MAX) {
        return Err(MediaPackError::InvalidPath {
            path: path.to_owned(),
            reason: "path is longer than 65535 bytes",
        });
    }
    if path.contains('\0') {
        return Err(MediaPackError::InvalidPath {
            path: path.to_owned(),
            reason: "NUL is not allowed",
        });
    }
    if path.contains('\\') {
        return Err(MediaPackError::InvalidPath {
            path: path.to_owned(),
            reason: "backslashes are not allowed; use /",
        });
    }
    if path.contains(':') {
        return Err(MediaPackError::InvalidPath {
            path: path.to_owned(),
            reason: "colon is not allowed in a relative media path",
        });
    }
    if path.starts_with('/') {
        return Err(MediaPackError::InvalidPath {
            path: path.to_owned(),
            reason: "absolute paths are not allowed",
        });
    }
    for segment in path.split('/') {
        if segment.is_empty() {
            return Err(MediaPackError::InvalidPath {
                path: path.to_owned(),
                reason: "empty path segment",
            });
        }
        if segment == "." || segment == ".." {
            return Err(MediaPackError::InvalidPath {
                path: path.to_owned(),
                reason: "dot and dot-dot segments are not allowed",
            });
        }
    }
    Ok(())
}

fn lower_path(path: &str) -> String {
    path.to_lowercase()
}

fn align_up(value: u64, alignment: u64) -> Result<u64, MediaPackError> {
    let mask = alignment - 1;
    value
        .checked_add(mask)
        .map(|rounded| rounded & !mask)
        .ok_or_else(|| corrupt("media pack offset overflow"))
}

fn is_aligned(value: u64, alignment: u64) -> bool {
    value & (alignment - 1) == 0
}

fn has_extension(path: &str) -> bool {
    Path::new(path).extension().is_some()
}

/// Lenient lookup-name normalisation: the pack itself is strict, but callers
/// may pass surrounding whitespace (the game's asset layer already trims it).
fn lookup_name(name: &str) -> Option<&str> {
    let name = name.trim();
    validate_path(name).ok()?;
    Some(name)
}

/// One file recorded in the pack index.
#[derive(Debug, Clone)]
struct Entry {
    path: String,
    offset: u64,
    /// Bytes occupied by the stored (possibly compressed) body.
    size: u64,
    /// Bytes after decoding, used for allocation and validation.
    raw_size: u64,
    crc: u32,
    codec: BodyCodec,
}

#[derive(Debug, Clone, Copy)]
struct Header {
    version: u16,
    count: u32,
    index_offset: u64,
    index_size: u64,
}

impl Header {
    fn encode(self) -> [u8; HEADER_SIZE as usize] {
        let mut bytes = [0u8; HEADER_SIZE as usize];
        bytes[0..8].copy_from_slice(&MAGIC);
        bytes[8..10].copy_from_slice(&VERSION.to_le_bytes());
        bytes[10..12].copy_from_slice(&0u16.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.count.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.index_offset.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.index_size.to_le_bytes());
        bytes
    }

    fn decode(bytes: &[u8; HEADER_SIZE as usize], file_len: u64) -> Result<Self, MediaPackError> {
        let version = u16::from_le_bytes([bytes[8], bytes[9]]);
        let magic = [
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ];
        match (version, magic) {
            (1, MAGIC_V1) | (2, MAGIC) => {}
            (1 | 2, _) => return Err(corrupt("bad magic for the declared version")),
            _ => {
                return Err(corrupt(format!(
                    "unsupported version {version}, only versions 1 and {VERSION} are readable"
                )))
            }
        }
        let flags = u16::from_le_bytes([bytes[10], bytes[11]]);
        if flags != 0 {
            return Err(corrupt(format!("unsupported header flags 0x{flags:04X}")));
        }
        let count = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let index_offset = u64::from_le_bytes([
            bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
        ]);
        let index_size = u64::from_le_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
        ]);
        if index_size > MAX_INDEX_BYTES {
            return Err(corrupt(format!(
                "index size {index_size} exceeds the {MAX_INDEX_BYTES}-byte limit"
            )));
        }
        if index_offset < HEADER_SIZE {
            return Err(corrupt(format!(
                "index offset {index_offset} is before the header"
            )));
        }
        if !is_aligned(index_offset, DATA_ALIGNMENT) {
            return Err(corrupt(format!(
                "index offset {index_offset} is not {DATA_ALIGNMENT}-byte aligned"
            )));
        }
        let end = index_offset
            .checked_add(index_size)
            .ok_or_else(|| corrupt("index range overflow"))?;
        if end != file_len {
            return Err(corrupt(format!(
                "index ends at {end}, but the pack is {file_len} bytes"
            )));
        }
        Ok(Self {
            version,
            count,
            index_offset,
            index_size,
        })
    }
}

/// Random-access byte source used by [`MediaPack`].
///
/// The default implementation is a local [`File`]. Hosts whose data lives
/// inside a package (for example Godot's `res://` on Android) provide their own
/// implementation so the pack can be read without copying it to writable
/// storage first.
#[allow(clippy::len_without_is_empty)] // a zero-length pack source is invalid
pub trait PackSource: Send {
    /// Total number of bytes in the source.
    ///
    /// # Errors
    ///
    /// Propagates the host's metadata/read error.
    fn len(&mut self) -> std::io::Result<u64>;

    /// Fills `buf` with bytes starting at absolute `offset`.
    ///
    /// # Errors
    ///
    /// Returns `UnexpectedEof` when the range is shorter than `buf`, or the
    /// host's seek/read error.
    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<()>;
}

impl PackSource for File {
    fn len(&mut self) -> std::io::Result<u64> {
        self.metadata().map(|metadata| metadata.len())
    }

    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            // pread64 does not read or mutate the shared kernel file offset (`f_pos`),
            // preventing races if another handle was created via `dup()`.
            use std::os::unix::fs::FileExt;
            FileExt::read_exact_at(self, buf, offset)
        }
        #[cfg(not(unix))]
        {
            self.seek(SeekFrom::Start(offset))?;
            self.read_exact(buf)
        }
    }
}

/// A random-access reader for one `media.pak`.
///
/// Opening reads only the header and the index. `read` locks the file, seeks to
/// one entry, reads exactly that entry and verifies its CRC on first read.
pub struct MediaPack {
    path: PathBuf,
    source: Mutex<Box<dyn PackSource>>,
    entries: Vec<Entry>,
    by_lower_path: HashMap<String, usize>,
    /// One bit per entry: set after its CRC-32 matches on this read-only pack.
    verified_crc: Box<[AtomicU64]>,
}

impl fmt::Debug for MediaPack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaPack")
            .field("path", &self.path)
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl MediaPack {
    /// Opens a pack and loads its index.
    ///
    /// # Errors
    ///
    /// `Io` when the file cannot be opened or read, `Corrupt` when the header,
    /// index or a path is invalid.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, MediaPackError> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path).map_err(|source| io_error(&path, source))?;
        Self::open_source(path, Box::new(file))
    }

    /// Opens a pack from a caller-provided random-access source.
    ///
    /// `label` is used only in diagnostics and error messages. This is the
    /// entry point for package-internal media such as Godot's Android
    /// `res://android_data/media.pak.blob`.
    ///
    /// # Errors
    ///
    /// `Io` when the source cannot be read, `Corrupt` when the header, index
    /// or a path is invalid.
    pub fn open_source(
        label: impl Into<PathBuf>,
        source: Box<dyn PackSource>,
    ) -> Result<Self, MediaPackError> {
        let path = label.into();
        let mut source = source;
        let file_len = source.len().map_err(|source| io_error(&path, source))?;
        if file_len < HEADER_SIZE {
            return Err(corrupt(format!(
                "file is {file_len} bytes, shorter than the {HEADER_SIZE}-byte header"
            )));
        }
        let mut header_bytes = [0u8; HEADER_SIZE as usize];
        source
            .read_exact_at(0, &mut header_bytes)
            .map_err(|source| io_error(&path, source))?;
        let header = Header::decode(&header_bytes, file_len)?;
        let count = usize::try_from(header.count)
            .map_err(|_| corrupt("entry count does not fit this platform"))?;
        let index_size = usize::try_from(header.index_size)
            .map_err(|_| corrupt("index size does not fit this platform"))?;
        let fixed_size = if header.version == 1 {
            INDEX_FIXED_V1
        } else {
            INDEX_FIXED
        };
        if count > index_size / fixed_size {
            return Err(corrupt(format!(
                "entry count {count} cannot fit in a {}-byte index",
                header.index_size
            )));
        }
        let mut index = vec![0u8; index_size];
        source
            .read_exact_at(header.index_offset, &mut index)
            .map_err(|source| io_error(&path, source))?;
        xor_bytes(&mut index, header.index_offset);
        let entries = parse_index(&index, count, header.index_offset, header.version)?;
        let mut by_lower_path = HashMap::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            by_lower_path.insert(lower_path(&entry.path), index);
        }
        let verified_crc = std::iter::repeat_with(|| AtomicU64::new(0))
            .take(entries.len().div_ceil(64))
            .collect();
        Ok(Self {
            path,
            source: Mutex::new(source),
            entries,
            by_lower_path,
            verified_crc,
        })
    }

    /// Number of indexed files.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when the pack contains no files.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Canonical paths in index order.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.path.as_str())
    }

    /// Reads one file by UTF-8 path.
    ///
    /// Lookup is case-insensitive. When `name` has no extension, the five
    /// media extensions are probed in [`PROBE_EXTENSIONS`] order. A missing
    /// file is `Ok(None)`, while an existing body with a bad CRC is an error.
    ///
    /// # Errors
    ///
    /// `Io` for a failed seek/read, `CrcMismatch` for damaged contents, and
    /// `LockPoisoned` if a previous reader panicked while holding the file.
    pub fn read(&self, name: &str) -> Result<Option<Vec<u8>>, MediaPackError> {
        let Some(name) = lookup_name(name) else {
            return Ok(None);
        };
        let Some(index) = self.find(name) else {
            return Ok(None);
        };
        self.read_entry(index)
    }

    fn find(&self, name: &str) -> Option<usize> {
        if name.is_ascii() && name.len() <= STACK_PROBE_MAX_PATH {
            let mut buf = [0u8; STACK_PROBE_BUF];
            let base_len = name.len();
            for (dst, &src) in buf[..base_len].iter_mut().zip(name.as_bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            if let Ok(lower) = std::str::from_utf8(&buf[..base_len]) {
                if let Some(&index) = self.by_lower_path.get(lower) {
                    return Some(index);
                }
            }
            if !has_extension(name) {
                for extension in PROBE_EXTENSIONS {
                    let ext_bytes = extension.as_bytes();
                    let total_len = base_len + 1 + ext_bytes.len();
                    if total_len > buf.len() {
                        continue;
                    }
                    buf[base_len] = b'.';
                    buf[base_len + 1..total_len].copy_from_slice(ext_bytes);
                    if let Ok(probe) = std::str::from_utf8(&buf[..total_len]) {
                        if let Some(&index) = self.by_lower_path.get(probe) {
                            return Some(index);
                        }
                    }
                }
            }
            return None;
        }

        let mut probe = lower_path(name);
        if let Some(&index) = self.by_lower_path.get(&probe) {
            return Some(index);
        }
        if !has_extension(name) {
            let base_len = probe.len();
            for extension in PROBE_EXTENSIONS {
                probe.truncate(base_len);
                probe.push('.');
                probe.push_str(extension);
                if let Some(&index) = self.by_lower_path.get(&probe) {
                    return Some(index);
                }
            }
        }
        None
    }

    fn read_entry(&self, index: usize) -> Result<Option<Vec<u8>>, MediaPackError> {
        let entry = &self.entries[index];
        // Re-check codec invariants at the point of use before reserving the
        // body buffer (parse_index already enforces them for opened packs).
        if entry.codec == BodyCodec::Store && entry.size != entry.raw_size {
            return Err(corrupt(format!(
                "{} stores {} bytes but declares a {} byte body",
                entry.path, entry.size, entry.raw_size
            )));
        }
        if entry.raw_size > MAX_ENTRY_RAW_BYTES {
            return Err(corrupt(format!(
                "{} declares a {}-byte body, above the {MAX_ENTRY_RAW_BYTES}-byte limit",
                entry.path, entry.raw_size
            )));
        }
        if entry.codec == BodyCodec::Zstd {
            check_zstd_bounds(&entry.path, entry.size, entry.raw_size)?;
        }
        if entry.size > MAX_ENTRY_RAW_BYTES {
            return Err(corrupt(format!(
                "{} stores {} byte(s), above the {MAX_ENTRY_RAW_BYTES}-byte limit",
                entry.path, entry.size
            )));
        }
        let size = usize::try_from(entry.size)
            .map_err(|_| corrupt(format!("{} is too large for this platform", entry.path)))?;
        let mut bytes = vec![0u8; size];
        let mut source = self
            .source
            .lock()
            .map_err(|_| MediaPackError::LockPoisoned)?;
        source
            .read_exact_at(entry.offset, &mut bytes)
            .map_err(|source| io_error(&self.path, source))?;
        drop(source);
        xor_bytes(&mut bytes, entry.offset);
        if entry.codec == BodyCodec::Zstd {
            let capacity = usize::try_from(entry.raw_size)
                .map_err(|_| corrupt(format!("{} is too large for this platform", entry.path)))?;
            // Decode with an explicit output cap: a small damaged frame can
            // otherwise expand without bound before the length check runs.
            bytes = rusty_zstd::decompress_with_limit(
                &bytes,
                rusty_zstd::DecompressOptions::default(),
                capacity,
            )
            .map_err(|error| {
                corrupt(format!("{} has an invalid zstd body: {error}", entry.path))
            })?;
            if bytes.len() != capacity {
                return Err(corrupt(format!(
                    "{} decoded to {} bytes, expected {capacity}",
                    entry.path,
                    bytes.len()
                )));
            }
        } else if entry.size != entry.raw_size {
            return Err(corrupt(format!(
                "{} stores {} bytes but declares a {} byte body",
                entry.path, entry.size, entry.raw_size
            )));
        }
        let word = index / 64;
        let mask = 1u64 << (index % 64);
        if self.verified_crc[word].load(Ordering::Relaxed) & mask == 0 {
            let actual = crc32(&bytes);
            if actual != entry.crc {
                return Err(MediaPackError::CrcMismatch {
                    path: entry.path.clone(),
                    expected: entry.crc,
                    actual,
                });
            }
            self.verified_crc[word].fetch_or(mask, Ordering::Relaxed);
        }
        Ok(Some(bytes))
    }
}

fn parse_index(
    index: &[u8],
    count: usize,
    index_offset: u64,
    version: u16,
) -> Result<Vec<Entry>, MediaPackError> {
    let mut entries = Vec::with_capacity(count);
    let mut seen = HashSet::with_capacity(count);
    let mut cursor = 0usize;
    let fixed_size = if version == 1 {
        INDEX_FIXED_V1
    } else {
        INDEX_FIXED
    };
    for number in 0..count {
        if index.len().saturating_sub(cursor) < fixed_size {
            return Err(corrupt(format!(
                "entry {number} is truncated at index byte {cursor}"
            )));
        }
        let path_len = usize::from(u16::from_le_bytes([index[cursor], index[cursor + 1]]));
        cursor += 2;
        let offset = read_u64(index, cursor)?;
        cursor += 8;
        let size = read_u64(index, cursor)?;
        cursor += 8;
        let (raw_size, crc, codec) = if version == 1 {
            let crc = read_u32(index, cursor)?;
            cursor += 4;
            (size, crc, BodyCodec::Store)
        } else {
            let raw_size = read_u64(index, cursor)?;
            cursor += 8;
            let crc = read_u32(index, cursor)?;
            cursor += 4;
            let codec = BodyCodec::from_u8(index[cursor])?;
            cursor += 1;
            let flags = index[cursor];
            cursor += 1;
            if flags != 0 {
                return Err(corrupt(format!(
                    "entry {number} uses unsupported index flags 0x{flags:02X}"
                )));
            }
            (raw_size, crc, codec)
        };
        let end = cursor
            .checked_add(path_len)
            .ok_or_else(|| corrupt("index path range overflow"))?;
        if end > index.len() {
            return Err(corrupt(format!(
                "entry {number} path is truncated at index byte {cursor}"
            )));
        }
        let path = std::str::from_utf8(&index[cursor..end])
            .map_err(|_| corrupt(format!("entry {number} path is not UTF-8")))?
            .to_owned();
        cursor = end;
        validate_path(&path)?;
        if version == 1 && codec != BodyCodec::Store {
            return Err(corrupt(format!("{path} declares compression in a v1 pack")));
        }
        if codec == BodyCodec::Store && raw_size != size {
            return Err(corrupt(format!(
                "{path} stores {size} bytes but declares a {raw_size} byte body"
            )));
        }
        if raw_size > MAX_ENTRY_RAW_BYTES {
            return Err(corrupt(format!(
                "{path} declares a {raw_size}-byte body, above the {MAX_ENTRY_RAW_BYTES}-byte limit"
            )));
        }
        if codec == BodyCodec::Zstd {
            check_zstd_bounds(&path, size, raw_size)?;
        }
        if !seen.insert(lower_path(&path)) {
            return Err(MediaPackError::DuplicatePath { path });
        }
        if offset < HEADER_SIZE {
            return Err(corrupt(format!(
                "{path} starts at {offset}, inside the header"
            )));
        }
        if !is_aligned(offset, DATA_ALIGNMENT) {
            return Err(corrupt(format!(
                "{path} starts at unaligned offset {offset}"
            )));
        }
        let body_end = offset
            .checked_add(size)
            .ok_or_else(|| corrupt(format!("{path} body range overflows")))?;
        if body_end > index_offset {
            return Err(corrupt(format!(
                "{path} body ends at {body_end}, past the index at {index_offset}"
            )));
        }
        entries.push(Entry {
            path,
            offset,
            size,
            raw_size,
            crc,
            codec,
        });
    }
    if cursor != index.len() {
        return Err(corrupt(format!(
            "index has {} trailing byte(s)",
            index.len() - cursor
        )));
    }
    Ok(entries)
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, MediaPackError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| corrupt("truncated u32 in index"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, MediaPackError> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or_else(|| corrupt("truncated u64 in index"))?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// Summary returned by [`MediaPackWriter::write`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackStats {
    /// Number of files written.
    pub files: usize,
    /// Number of bodies stored with zstd.
    pub compressed_files: usize,
    /// Sum of the source file sizes.
    pub bytes: u64,
    /// Size of the finished pack, including header, padding and index.
    pub output_bytes: u64,
}

/// Builds a pack from source files.
///
/// Additions are sorted by canonical path at write time, so adding the same
/// files in a different order produces byte-identical output.
#[derive(Debug, Clone)]
pub struct MediaPackWriter {
    files: Vec<SourceFile>,
    compression: CompressionPolicy,
    zstd_level: i32,
}

#[derive(Debug, Clone)]
struct SourceFile {
    path: String,
    source: PathBuf,
}

impl Default for MediaPackWriter {
    fn default() -> Self {
        Self::new()
    }
}

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn unique_temp_path(output: &Path) -> Result<PathBuf, MediaPackError> {
    let Some(file_name) = output.file_name() else {
        return Err(io_error(
            output,
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no file name"),
        ));
    };
    let parent = match output.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let nonce = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut name = std::ffi::OsString::from(".");
    name.push(file_name);
    name.push(format!(".{}.{nanos}.{nonce}.tmp", std::process::id()));
    Ok(parent.join(name))
}

impl MediaPackWriter {
    /// An empty builder.
    #[must_use]
    pub fn new() -> Self {
        Self {
            files: Vec::new(),
            compression: CompressionPolicy::Auto,
            zstd_level: DEFAULT_ZSTD_LEVEL,
        }
    }

    /// Selects whether bodies may be zstd-compressed.
    pub fn set_compression(&mut self, compression: CompressionPolicy) {
        self.compression = compression;
    }

    /// Sets the zstd compression level used by [`CompressionPolicy::Auto`].
    pub fn set_zstd_level(&mut self, level: i32) {
        self.zstd_level = level;
    }

    /// Adds one file under its pack-relative canonical path.
    ///
    /// Duplicate paths are rejected case-insensitively. The source must exist
    /// when the pack is written; checking here also catches most typos early.
    ///
    /// # Errors
    ///
    /// `InvalidPath`, `DuplicatePath`, or `Source` when the file is absent, not
    /// a regular file, or above the entry size limit.
    pub fn add_file(
        &mut self,
        path: impl Into<String>,
        source: impl Into<PathBuf>,
    ) -> Result<(), MediaPackError> {
        let path = path.into();
        validate_path(&path)?;
        let lower = lower_path(&path);
        if self
            .files
            .iter()
            .any(|existing| lower_path(&existing.path) == lower)
        {
            return Err(MediaPackError::DuplicatePath { path });
        }
        let source = source.into();
        check_source(&source, MAX_ENTRY_RAW_BYTES)?;
        self.files.push(SourceFile { path, source });
        Ok(())
    }

    /// Number of files added.
    #[must_use]
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// True when no files were added.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Writes the whole pack.
    ///
    /// # Errors
    ///
    /// `Source` when a source disappeared, is not a regular file, or exceeds
    /// the entry size limit, and `Io` when the destination cannot be created
    /// or written.
    pub fn write(&self, output: impl AsRef<Path>) -> Result<PackStats, MediaPackError> {
        let output = output.as_ref();
        let mut files = self.files.clone();
        files.sort_by(|left, right| left.path.cmp(&right.path));
        if files.len() > u32::MAX as usize {
            return Err(corrupt("more than 4,294,967,295 files"));
        }
        let temp = unique_temp_path(output)?;
        let result = (|| -> Result<PackStats, MediaPackError> {
            let mut out = OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .open(&temp)
                .map_err(|source| io_error(&temp, source))?;
            out.write_all(&[0u8; HEADER_SIZE as usize])
                .map_err(|source| io_error(&temp, source))?;

            let mut entries = Vec::with_capacity(files.len());
            let mut offset = HEADER_SIZE;
            let mut source_bytes = 0u64;
            let mut compressed_files = 0usize;
            for file in &files {
                let bytes = read_source_bounded(&file.source, MAX_ENTRY_RAW_BYTES)?;
                let raw_size = u64::try_from(bytes.len())
                    .map_err(|_| corrupt(format!("{} is too large", file.path)))?;
                source_bytes = source_bytes
                    .checked_add(raw_size)
                    .ok_or_else(|| corrupt("total source size overflow"))?;
                let crc = crc32(&bytes);
                let (codec, mut stored) =
                    match self.compression {
                        CompressionPolicy::Store => (BodyCodec::Store, bytes),
                        CompressionPolicy::Auto if bytes.len() >= ZSTD_MIN_BYTES => {
                            let compressed = rusty_zstd::compress(&bytes, self.zstd_level)
                                .map_err(|error| MediaPackError::Source {
                                    path: file.source.clone(),
                                    detail: format!("zstd compression failed: {error}"),
                                })?;
                            if compressed.len() < bytes.len() {
                                compressed_files += 1;
                                (BodyCodec::Zstd, compressed)
                            } else {
                                (BodyCodec::Store, bytes)
                            }
                        }
                        CompressionPolicy::Auto => (BodyCodec::Store, bytes),
                    };
                let size = u64::try_from(stored.len())
                    .map_err(|_| corrupt(format!("{} is too large", file.path)))?;
                out.seek(SeekFrom::Start(offset))
                    .map_err(|source| io_error(&temp, source))?;
                xor_bytes(&mut stored, offset);
                out.write_all(&stored)
                    .map_err(|source| io_error(&temp, source))?;
                entries.push(Entry {
                    path: file.path.clone(),
                    offset,
                    size,
                    raw_size,
                    crc,
                    codec,
                });
                let body_end = offset
                    .checked_add(size)
                    .ok_or_else(|| corrupt("data offset overflow"))?;
                let next = align_up(body_end, DATA_ALIGNMENT)?;
                if next > body_end {
                    let padding = usize::try_from(next - body_end)
                        .map_err(|_| corrupt("padding does not fit this platform"))?;
                    out.write_all(&[0u8; DATA_ALIGNMENT as usize][..padding])
                        .map_err(|source| io_error(&temp, source))?;
                }
                offset = next;
            }

            let index_offset = align_up(offset, DATA_ALIGNMENT)?;
            if index_offset > offset {
                let padding = usize::try_from(index_offset - offset)
                    .map_err(|_| corrupt("index padding does not fit this platform"))?;
                out.write_all(&[0u8; DATA_ALIGNMENT as usize][..padding])
                    .map_err(|source| io_error(&temp, source))?;
            }
            let mut index = encode_index(&entries)?;
            if index.len() as u64 > MAX_INDEX_BYTES {
                return Err(corrupt(format!(
                    "index would be {} byte(s), above the {MAX_INDEX_BYTES}-byte limit",
                    index.len()
                )));
            }
            let index_size = u64::try_from(index.len())
                .map_err(|_| corrupt("index size does not fit in u64"))?;
            xor_bytes(&mut index, index_offset);
            out.seek(SeekFrom::Start(index_offset))
                .map_err(|source| io_error(&temp, source))?;
            out.write_all(&index)
                .map_err(|source| io_error(&temp, source))?;

            let count = u32::try_from(entries.len())
                .map_err(|_| corrupt("more than 4,294,967,295 files"))?;
            let header = Header {
                version: VERSION,
                count,
                index_offset,
                index_size,
            };
            out.seek(SeekFrom::Start(0))
                .map_err(|source| io_error(&temp, source))?;
            out.write_all(&header.encode())
                .map_err(|source| io_error(&temp, source))?;
            out.sync_all().map_err(|source| io_error(&temp, source))?;
            // Close the handle before renaming so Windows does not reject the swap.
            drop(out);
            std::fs::rename(&temp, output).map_err(|source| io_error(output, source))?;
            #[cfg(unix)]
            sync_parent_dir(output);
            Ok(PackStats {
                files: entries.len(),
                compressed_files,
                bytes: source_bytes,
                output_bytes: index_offset
                    .checked_add(index_size)
                    .ok_or_else(|| corrupt("output size overflow"))?,
            })
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) {
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if let Ok(handle) = std::fs::File::open(dir) {
        // Best-effort directory entry durability after rename; filesystems
        // that reject directory fsync must not turn a completed pack into an error.
        let _ = handle.sync_all();
    }
}

/// Open one source handle and validate metadata from that same handle.
fn check_source(path: &Path, limit: u64) -> Result<File, MediaPackError> {
    let file = File::open(path).map_err(|error| MediaPackError::Source {
        path: path.to_path_buf(),
        detail: format!("cannot open: {error}"),
    })?;
    let metadata = file.metadata().map_err(|error| MediaPackError::Source {
        path: path.to_path_buf(),
        detail: format!("cannot read metadata: {error}"),
    })?;
    if !metadata.is_file() {
        return Err(MediaPackError::Source {
            path: path.to_path_buf(),
            detail: "not an existing regular file".to_owned(),
        });
    }
    let len = metadata.len();
    if len > limit {
        return Err(MediaPackError::Source {
            path: path.to_path_buf(),
            detail: format!("{len} byte(s) is above the {limit}-byte entry limit"),
        });
    }
    Ok(file)
}

fn read_to_end_bounded(
    reader: impl Read,
    limit: u64,
    path: &Path,
) -> Result<Vec<u8>, MediaPackError> {
    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| MediaPackError::Source {
            path: path.to_path_buf(),
            detail: format!("cannot read source body: {error}"),
        })?;
    let len = u64::try_from(bytes.len()).map_err(|_| corrupt("source size does not fit in u64"))?;
    if len > limit {
        return Err(MediaPackError::Source {
            path: path.to_path_buf(),
            detail: format!("{len} byte(s) read is above the {limit}-byte entry limit"),
        });
    }
    Ok(bytes)
}

/// Read one source through a single open handle, bounded at `limit` bytes.
fn read_source_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, MediaPackError> {
    let file = check_source(path, limit)?;
    read_to_end_bounded(file, limit, path)
}

fn encode_index(entries: &[Entry]) -> Result<Vec<u8>, MediaPackError> {
    let mut size = 0usize;
    for entry in entries {
        size = size
            .checked_add(INDEX_FIXED)
            .and_then(|value| value.checked_add(entry.path.len()))
            .ok_or_else(|| corrupt("index size overflow"))?;
    }
    let mut index = Vec::with_capacity(size);
    for entry in entries {
        let path = entry.path.as_bytes();
        let path_len = u16::try_from(path.len()).map_err(|_| MediaPackError::InvalidPath {
            path: entry.path.clone(),
            reason: "path is longer than 65535 bytes",
        })?;
        index.extend_from_slice(&path_len.to_le_bytes());
        index.extend_from_slice(&entry.offset.to_le_bytes());
        index.extend_from_slice(&entry.size.to_le_bytes());
        index.extend_from_slice(&entry.raw_size.to_le_bytes());
        index.extend_from_slice(&entry.crc.to_le_bytes());
        index.push(entry.codec as u8);
        index.push(0);
        index.extend_from_slice(path);
    }
    Ok(index)
}

/// XOR one byte range with the fixed offset-indexed stream.
fn xor_bytes(bytes: &mut [u8], absolute_offset: u64) {
    let mut done = 0usize;
    while done < bytes.len() {
        let absolute = absolute_offset.wrapping_add(done as u64);
        let block = absolute / STREAM_BLOCK;
        let within = usize::try_from(absolute % STREAM_BLOCK).unwrap_or(0);
        let stream = stream_block(block);
        let take = (STREAM_BLOCK as usize - within).min(bytes.len() - done);
        let mut dst_chunks = bytes[done..done + take].chunks_exact_mut(8);
        let mut src_chunks = stream[within..within + take].chunks_exact(8);
        for (dst, src) in dst_chunks.by_ref().zip(src_chunks.by_ref()) {
            let a = u64::from_ne_bytes([
                dst[0], dst[1], dst[2], dst[3], dst[4], dst[5], dst[6], dst[7],
            ]);
            let b = u64::from_ne_bytes([
                src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
            ]);
            dst.copy_from_slice(&(a ^ b).to_ne_bytes());
        }
        for (dst, &src) in dst_chunks
            .into_remainder()
            .iter_mut()
            .zip(src_chunks.remainder())
        {
            *dst ^= src;
        }
        done += take;
    }
}

fn stream_block(block: u64) -> [u8; STREAM_BLOCK as usize] {
    let mut state = block.wrapping_mul(GOLDEN);
    for word in SEED.chunks_exact(8) {
        let seed_word = u64::from_le_bytes([
            word[0], word[1], word[2], word[3], word[4], word[5], word[6], word[7],
        ]);
        state = state.wrapping_add(seed_word).wrapping_mul(GOLDEN);
        state ^= state >> 29;
    }
    let mut out = [0u8; STREAM_BLOCK as usize];
    for chunk in out.chunks_exact_mut(8) {
        state = state.wrapping_add(GOLDEN);
        let mut value = state;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^= value >> 31;
        chunk.copy_from_slice(&value.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_rules_reject_escapes_and_noncanonical_names() {
        for path in [
            "",
            "/absolute.png",
            "../escape.png",
            "Picture/../../escape.png",
            "Picture\\escape.png",
            "C:/Windows/system32/x.png",
            "Picture//x.png",
            "Picture/./x.png",
            "Picture/x.png\0",
            "Picture/",
        ] {
            assert!(
                validate_path(path).is_err(),
                "{path:?} should have been rejected"
            );
        }
        validate_path("Picture/妹 テスト.png").expect("UTF-8 relative path");
    }

    #[test]
    fn stream_is_offset_stable_and_not_a_repeating_block() {
        let original = (0u8..128).collect::<Vec<_>>();
        let mut whole = original.clone();
        xor_bytes(&mut whole, 37);
        for start in 0..whole.len() {
            let end = (start + 23).min(whole.len());
            let mut part = original[start..end].to_vec();
            xor_bytes(&mut part, 37 + start as u64);
            assert_eq!(part, whole[start..end], "range starting at {start}");
        }
        assert_ne!(whole[0..32], whole[32..64]);
    }

    #[test]
    fn zstd_entries_round_trip_and_only_compress_when_smaller() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-scratch/media-pack-zstd");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch dir");
        let source = root.join("compressible.bin");
        std::fs::write(&source, vec![b'A'; 4096]).expect("source");
        let destination = root.join("packed.pak");

        let mut writer = MediaPackWriter::new();
        writer
            .add_file("Picture/compressible.bin", &source)
            .expect("add");
        let stats = writer.write(&destination).expect("write pack");
        assert_eq!(stats.files, 1);
        assert_eq!(stats.compressed_files, 1);
        assert!(stats.output_bytes < stats.bytes / 4);

        let reader = MediaPack::open(&destination).expect("open pack");
        assert_eq!(
            reader
                .read("Picture/compressible.bin")
                .expect("read")
                .expect("present"),
            vec![b'A'; 4096]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn writer_bounded_stream_reads_enforce_exact_limit_without_truncation() {
        let path = Path::new("bounded-source.bin");
        let limit = 64 * 1024u64;
        let exact: Vec<u8> = (0..limit as usize).map(|i| (i % 251) as u8).collect();

        let at_limit = read_to_end_bounded(&exact[..], limit, path).expect("limit bytes allowed");
        assert_eq!(at_limit, exact);
        let below = read_to_end_bounded(&exact[..exact.len() - 1], limit, path)
            .expect("below-limit bytes allowed");
        assert_eq!(below, exact[..exact.len() - 1]);

        let mut over = exact.clone();
        over.extend_from_slice(&[0xAA; 100]);
        match read_to_end_bounded(&over[..], limit, path) {
            Err(MediaPackError::Source { detail, .. }) => {
                assert!(detail.contains("limit"), "{detail}");
            }
            other => panic!("expected Source limit error, got {other:?}"),
        }
    }

    #[test]
    fn writer_rejects_oversized_sparse_sources_and_round_trips_small_entries() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-scratch/media-pack-writer-bounded-source");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch dir");

        let sparse = root.join("oversized-sparse.bin");
        let sparse_file = File::create(&sparse).expect("create sparse source");
        sparse_file
            .set_len(MAX_ENTRY_RAW_BYTES + 1)
            .expect("extend sparse source");
        drop(sparse_file);

        let mut rejected_at_add = MediaPackWriter::new();
        match rejected_at_add.add_file("Picture/oversized.bin", &sparse) {
            Err(MediaPackError::Source { detail, .. }) => {
                assert!(detail.contains("limit"), "{detail}");
            }
            other => panic!("expected add_file limit rejection, got {other:?}"),
        }

        let grown = root.join("grown-after-add.bin");
        std::fs::write(&grown, b"small before growth").expect("write small source");
        let mut rejected_at_write = MediaPackWriter::new();
        rejected_at_write
            .add_file("Picture/grown.bin", &grown)
            .expect("add small source");
        let grown_handle = OpenOptions::new()
            .write(true)
            .open(&grown)
            .expect("reopen source to extend");
        grown_handle
            .set_len(MAX_ENTRY_RAW_BYTES + 1)
            .expect("grow source after add_file");
        drop(grown_handle);
        let rejected_destination = root.join("rejected.pak");
        match rejected_at_write.write(&rejected_destination) {
            Err(MediaPackError::Source { detail, .. }) => {
                assert!(detail.contains("limit"), "{detail}");
            }
            other => panic!("expected write limit rejection, got {other:?}"),
        }
        assert!(!rejected_destination.exists());
        let leftover_temps = std::fs::read_dir(&root)
            .expect("read scratch dir")
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftover_temps, 0);

        let small = root.join("small.bin");
        let compressible = root.join("compressible.bin");
        let small_body = b"small uncompressed payload".to_vec();
        let compressible_body = vec![b'A'; 4096];
        std::fs::write(&small, &small_body).expect("write small body");
        std::fs::write(&compressible, &compressible_body).expect("write compressible body");
        let destination = root.join("valid.pak");
        let mut writer = MediaPackWriter::new();
        writer
            .add_file("Picture/small.bin", &small)
            .expect("add small");
        writer
            .add_file("Picture/compressible.bin", &compressible)
            .expect("add compressible");
        let stats = writer.write(&destination).expect("write valid pack");
        assert_eq!(stats.files, 2);
        assert_eq!(
            stats.bytes,
            (small_body.len() + compressible_body.len()) as u64
        );
        let pack = MediaPack::open(&destination).expect("open valid pack");
        assert_eq!(
            pack.read("Picture/small.bin")
                .expect("read small")
                .as_deref(),
            Some(small_body.as_slice())
        );
        assert_eq!(
            pack.read("Picture/compressible.bin")
                .expect("read compressible")
                .as_deref(),
            Some(compressible_body.as_slice())
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn version_one_packs_remain_readable() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-scratch/media-pack-v1");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch dir");
        let path = root.join("v1.pak");
        write_v1_fixture(&path, "Picture/legacy.bin", b"version one body");

        let reader = MediaPack::open(&path).expect("open v1 pack");
        assert_eq!(
            reader
                .read("Picture/legacy.bin")
                .expect("read")
                .expect("present"),
            b"version one body"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn host_provided_source_reads_without_a_local_file() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-scratch/media-pack-host-source");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch dir");
        let source = root.join("picture.bin");
        std::fs::write(&source, b"host source body").expect("source");
        let destination = root.join("packed.pak");
        let mut writer = MediaPackWriter::new();
        writer.add_file("Picture/host.bin", &source).expect("add");
        writer.write(&destination).expect("write pack");
        let bytes = std::fs::read(&destination).expect("read pack");
        let _ = std::fs::remove_dir_all(&root);

        let reader = MediaPack::open_source(
            "res://android_data/media.pak.blob",
            Box::new(CursorSource(std::io::Cursor::new(bytes))),
        )
        .expect("open host source");
        assert_eq!(
            reader
                .read("Picture/host.bin")
                .expect("read")
                .expect("present"),
            b"host source body"
        );
    }

    fn header_bytes(index_offset: u64, index_size: u64) -> [u8; HEADER_SIZE as usize] {
        let mut bytes = [0u8; HEADER_SIZE as usize];
        bytes[0..8].copy_from_slice(&MAGIC);
        bytes[8..10].copy_from_slice(&VERSION.to_le_bytes());
        bytes[12..16].copy_from_slice(&0u32.to_le_bytes());
        bytes[16..24].copy_from_slice(&index_offset.to_le_bytes());
        bytes[24..32].copy_from_slice(&index_size.to_le_bytes());
        bytes
    }

    #[test]
    fn oversized_index_is_rejected_from_the_header() {
        let index_offset = HEADER_SIZE;
        let index_size = MAX_INDEX_BYTES + DATA_ALIGNMENT;
        let bytes = header_bytes(index_offset, index_size);
        let file_len = index_offset + index_size;
        let error = Header::decode(&bytes, file_len).expect_err("oversized index must fail");
        assert!(matches!(error, MediaPackError::Corrupt { .. }));
    }

    #[test]
    fn implausible_decoded_size_is_rejected_while_parsing_the_index() {
        let path = "Picture/oversized.png";
        let mut index = Vec::new();
        index.extend_from_slice(
            &u16::try_from(path.len())
                .expect("path length")
                .to_le_bytes(),
        );
        index.extend_from_slice(&32u64.to_le_bytes());
        index.extend_from_slice(&64u64.to_le_bytes());
        index.extend_from_slice(&(MAX_ENTRY_RAW_BYTES + 1).to_le_bytes());
        index.extend_from_slice(&0u32.to_le_bytes());
        index.push(BodyCodec::Zstd as u8);
        index.push(0);
        index.extend_from_slice(path.as_bytes());

        let error = parse_index(&index, 1, 1024, VERSION).expect_err("raw size must be bounded");
        assert!(matches!(error, MediaPackError::Corrupt { .. }));
    }

    struct CursorSource(std::io::Cursor<Vec<u8>>);

    impl PackSource for CursorSource {
        fn len(&mut self) -> std::io::Result<u64> {
            Ok(self.0.get_ref().len() as u64)
        }

        fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            self.0.set_position(offset);
            self.0.read_exact(buf)
        }
    }

    fn write_v1_fixture(path: &Path, relative: &str, body: &[u8]) {
        let offset = HEADER_SIZE;
        let index_offset = align_up(offset + body.len() as u64, DATA_ALIGNMENT).expect("align");
        let mut packed = vec![0u8; index_offset as usize];
        packed[0..8].copy_from_slice(&MAGIC_V1);
        packed[8..10].copy_from_slice(&1u16.to_le_bytes());
        packed[12..16].copy_from_slice(&1u32.to_le_bytes());
        packed[16..24].copy_from_slice(&index_offset.to_le_bytes());

        let body_start = offset as usize;
        packed[body_start..body_start + body.len()].copy_from_slice(body);
        xor_bytes(&mut packed[body_start..body_start + body.len()], offset);

        let mut index = Vec::new();
        index.extend_from_slice(&(relative.len() as u16).to_le_bytes());
        index.extend_from_slice(&offset.to_le_bytes());
        index.extend_from_slice(&(body.len() as u64).to_le_bytes());
        index.extend_from_slice(&crc32(body).to_le_bytes());
        index.extend_from_slice(relative.as_bytes());
        packed[24..32].copy_from_slice(&(index.len() as u64).to_le_bytes());
        xor_bytes(&mut index, index_offset);
        packed.extend_from_slice(&index);
        std::fs::write(path, packed).expect("write v1 fixture");
    }

    fn store_index(stored_size: u64, raw_size: u64) -> Vec<u8> {
        let path = "Picture/store.png";
        let mut index = Vec::new();
        index.extend_from_slice(
            &u16::try_from(path.len())
                .expect("path length")
                .to_le_bytes(),
        );
        index.extend_from_slice(&32u64.to_le_bytes());
        index.extend_from_slice(&stored_size.to_le_bytes());
        index.extend_from_slice(&raw_size.to_le_bytes());
        index.extend_from_slice(&0u32.to_le_bytes());
        index.push(BodyCodec::Store as u8);
        index.push(0);
        index.extend_from_slice(path.as_bytes());
        index
    }

    #[test]
    fn store_entries_must_declare_matching_stored_and_raw_sizes() {
        for (stored, raw) in [(64u64, 128u64), (128u64, 64u64)] {
            let index = store_index(stored, raw);
            let error = parse_index(&index, 1, 1024, VERSION)
                .expect_err("a Store mismatch must be rejected while parsing the index");
            assert!(matches!(error, MediaPackError::Corrupt { .. }));
        }
        let index = store_index(64, 64);
        let entries = parse_index(&index, 1, 1024, VERSION).expect("matching Store entry");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].size, 64);
        assert_eq!(entries[0].raw_size, 64);
    }

    #[test]
    fn unique_temp_path_handles_bare_filename() {
        let temp = unique_temp_path(Path::new("media.pak")).expect("temp path");
        assert_eq!(temp.parent(), Some(Path::new(".")));
        let name = temp
            .file_name()
            .and_then(|s| s.to_str())
            .expect("utf-8 temp name");
        assert!(name.starts_with(".media.pak."));
        assert!(name.ends_with(".tmp"));
    }

    #[test]
    fn write_replaces_existing_pack_atomically_and_preserves_on_error() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-scratch/media-pack-atomic");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch dir");
        let source = root.join("item.bin");
        let destination = root.join("media.pak");

        // Write initial pack.
        std::fs::write(&source, b"first").expect("write first source");
        let mut writer = MediaPackWriter::new();
        writer.add_file("Picture/item.bin", &source).expect("add");
        writer.write(&destination).expect("initial write");

        // Overwrite existing pack atomically.
        std::fs::write(&source, b"second").expect("write second source");
        let mut writer = MediaPackWriter::new();
        writer.add_file("Picture/item.bin", &source).expect("add");
        writer.write(&destination).expect("overwrite");
        let reader = MediaPack::open(&destination).expect("reopen overwritten");
        assert_eq!(
            reader
                .read("Picture/item.bin")
                .expect("read")
                .expect("present"),
            b"second"
        );
        let original_bytes = std::fs::read(&destination).expect("read original");

        // Delete source before write to trigger an error mid-write.
        std::fs::remove_file(&source).expect("remove source");
        assert!(writer.write(&destination).is_err());

        // Existing pack must remain intact and no temp files left behind.
        assert_eq!(
            std::fs::read(&destination).expect("read after failure"),
            original_bytes
        );
        let leftover_temps = std::fs::read_dir(&root)
            .expect("read dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftover_temps, 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    fn xor_bytes_reference(bytes: &mut [u8], absolute_offset: u64) {
        let mut done = 0usize;
        while done < bytes.len() {
            let absolute = absolute_offset.wrapping_add(done as u64);
            let block = absolute / STREAM_BLOCK;
            let within = usize::try_from(absolute % STREAM_BLOCK).unwrap_or(0);
            let stream = stream_block(block);
            let take = (STREAM_BLOCK as usize - within).min(bytes.len() - done);
            for index in 0..take {
                bytes[done + index] ^= stream[within + index];
            }
            done += take;
        }
    }

    #[test]
    fn xor_bytes_matches_bytewise_reference_across_unaligned_offsets_and_lengths() {
        let offsets = [
            0u64,
            1,
            3,
            7,
            8,
            9,
            15,
            16,
            31,
            32,
            37,
            56,
            57,
            63,
            64,
            65,
            127,
            128,
            u64::MAX - 10,
        ];
        let lengths = [
            0usize, 1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 63, 64, 65, 127, 128, 137, 257,
        ];
        for &offset in &offsets {
            for &len in &lengths {
                let original: Vec<u8> = (0..len)
                    .map(|i| ((i.wrapping_mul(31) ^ (offset as usize)) & 0xFF) as u8)
                    .collect();
                let mut fast = original.clone();
                let mut reference = original.clone();
                xor_bytes(&mut fast, offset);
                xor_bytes_reference(&mut reference, offset);
                assert_eq!(fast, reference, "offset={offset} len={len}");
                xor_bytes(&mut fast, offset);
                assert_eq!(fast, original, "round-trip offset={offset} len={len}");
            }
        }
    }

    #[test]
    fn find_probes_stack_and_fallback_paths() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-scratch/media-pack-find-probe");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch dir");

        let boundary_stem = format!("Picture/{}", "a".repeat(STACK_PROBE_MAX_PATH - 8));
        assert_eq!(boundary_stem.len(), STACK_PROBE_MAX_PATH);
        let boundary_path = format!("{boundary_stem}.jpeg");

        let long_stem = format!("Picture/{}", "b".repeat(STACK_PROBE_MAX_PATH + 20));
        let long_path = format!("{long_stem}.webp");

        let items: Vec<(String, &[u8])> = vec![
            ("Picture/Hero.png".into(), b"hero-png"),
            ("Picture/Hero.jpg".into(), b"hero-jpg"),
            ("Picture/Photo.jpg".into(), b"photo-jpg"),
            ("Picture/Tile.bmp".into(), b"tile-bmp"),
            ("Picture/Banner.jpeg".into(), b"banner-jpeg"),
            ("Picture/Sprite.webp".into(), b"sprite-webp"),
            (boundary_path.clone(), b"boundary-body"),
            (long_path.clone(), b"long-body"),
            ("Picture/テスト.png".into(), b"cjk-body"),
            ("Picture/ÜBER.jpg".into(), b"unicode-case-body"),
        ];

        let mut writer = MediaPackWriter::new();
        writer.set_compression(CompressionPolicy::Store);
        for (idx, (virtual_path, body)) in items.iter().enumerate() {
            let src = root.join(format!("f_{idx}.bin"));
            std::fs::write(&src, body).expect("write source");
            writer.add_file(virtual_path, &src).expect("add");
        }
        let destination = root.join("probe.pak");
        writer.write(&destination).expect("write pack");
        let bytes = std::fs::read(&destination).expect("read pack bytes");
        let _ = std::fs::remove_dir_all(&root);

        let pack = MediaPack::open_source(
            "probe.pak",
            Box::new(CursorSource(std::io::Cursor::new(bytes))),
        )
        .expect("open pack");

        // Stack-buffer exact and case-insensitive matches.
        assert_eq!(
            pack.read("  PICTURE/HERO.PNG  ").expect("read").as_deref(),
            Some(b"hero-png".as_slice())
        );
        assert_eq!(
            pack.read("picture/hero.jpg").expect("read").as_deref(),
            Some(b"hero-jpg".as_slice())
        );

        // Extensionless probing follows PROBE_EXTENSIONS priority order.
        assert_eq!(
            pack.read("PICTURE/HERO").expect("read").as_deref(),
            Some(b"hero-png".as_slice())
        );
        assert_eq!(
            pack.read("picture/photo").expect("read").as_deref(),
            Some(b"photo-jpg".as_slice())
        );
        assert_eq!(
            pack.read("Picture/Tile").expect("read").as_deref(),
            Some(b"tile-bmp".as_slice())
        );
        assert_eq!(
            pack.read("Picture/Banner").expect("read").as_deref(),
            Some(b"banner-jpeg".as_slice())
        );
        assert_eq!(
            pack.read("Picture/Sprite").expect("read").as_deref(),
            Some(b"sprite-webp".as_slice())
        );
        assert_eq!(pack.read("Picture/Missing").expect("read"), None);
        assert_eq!(pack.read("Picture/Missing.png").expect("read"), None);

        // Exact stack boundary (500-byte stem + 5-byte ".jpeg" fits inside 512 bytes).
        assert_eq!(
            pack.read(&boundary_stem.to_ascii_uppercase())
                .expect("read")
                .as_deref(),
            Some(b"boundary-body".as_slice())
        );
        assert_eq!(
            pack.read(&boundary_path.to_ascii_uppercase())
                .expect("read")
                .as_deref(),
            Some(b"boundary-body".as_slice())
        );

        // >500-byte ASCII path exercises the heap fallback path.
        assert_eq!(
            pack.read(&long_stem.to_ascii_uppercase())
                .expect("read")
                .as_deref(),
            Some(b"long-body".as_slice())
        );
        assert_eq!(
            pack.read(&long_path.to_ascii_uppercase())
                .expect("read")
                .as_deref(),
            Some(b"long-body".as_slice())
        );

        // Non-ASCII paths exercise Unicode lowercase fallback.
        assert_eq!(
            pack.read("picture/テスト").expect("read").as_deref(),
            Some(b"cjk-body".as_slice())
        );
        assert_eq!(
            pack.read("PICTURE/テスト.PNG").expect("read").as_deref(),
            Some(b"cjk-body".as_slice())
        );
        assert_eq!(
            pack.read("picture/über").expect("read").as_deref(),
            Some(b"unicode-case-body".as_slice())
        );
        assert_eq!(
            pack.read("picture/über.jpg").expect("read").as_deref(),
            Some(b"unicode-case-body".as_slice())
        );
    }

    struct SharedSource(std::sync::Arc<Mutex<Vec<u8>>>);

    impl PackSource for SharedSource {
        fn len(&mut self) -> std::io::Result<u64> {
            Ok(self.0.lock().expect("lock").len() as u64)
        }

        fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            let guard = self.0.lock().expect("lock");
            let start = usize::try_from(offset)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "offset"))?;
            let end = start.checked_add(buf.len()).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "overflow")
            })?;
            let slice = guard
                .get(start..end)
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof"))?;
            buf.copy_from_slice(slice);
            Ok(())
        }
    }

    #[test]
    fn verified_crc_bitset_tracks_entries_across_words_and_skips_recheck() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-scratch/media-pack-crc-bitset");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch dir");

        let mut writer = MediaPackWriter::new();
        writer.set_compression(CompressionPolicy::Store);
        // 70 entries span two 64-bit words in verified_crc.
        for idx in 0..70usize {
            let src = root.join(format!("entry_{idx:03}.bin"));
            std::fs::write(&src, format!("payload-{idx:03}")).expect("write source");
            writer
                .add_file(format!("Picture/entry_{idx:03}.bin"), &src)
                .expect("add");
        }
        let destination = root.join("crc.pak");
        writer.write(&destination).expect("write pack");
        let bytes = std::fs::read(&destination).expect("read pack bytes");
        let _ = std::fs::remove_dir_all(&root);

        let backing = std::sync::Arc::new(Mutex::new(bytes));
        let pack = MediaPack::open_source(
            "crc.pak",
            Box::new(SharedSource(std::sync::Arc::clone(&backing))),
        )
        .expect("open pack");
        assert_eq!(pack.verified_crc.len(), 2);
        assert_eq!(pack.verified_crc[0].load(Ordering::Relaxed), 0);
        assert_eq!(pack.verified_crc[1].load(Ordering::Relaxed), 0);

        // Corrupt entry 1 before its first read: CRC must fail and bit must stay clear.
        let bad_offset = pack.entries[1].offset as usize;
        backing.lock().expect("lock")[bad_offset] ^= 0xFF;
        assert!(matches!(
            pack.read("Picture/entry_001.bin"),
            Err(MediaPackError::CrcMismatch { .. })
        ));
        assert_eq!(
            pack.verified_crc[0].load(Ordering::Relaxed) & (1u64 << 1),
            0
        );
        assert!(matches!(
            pack.read("Picture/entry_001.bin"),
            Err(MediaPackError::CrcMismatch { .. })
        ));

        // Verify entry 0 (word 0) and entry 65 (word 1, bit 1).
        assert_eq!(
            pack.read("Picture/entry_000.bin")
                .expect("read 0")
                .as_deref(),
            Some(b"payload-000".as_slice())
        );
        assert_ne!(pack.verified_crc[0].load(Ordering::Relaxed) & 1u64, 0);
        assert_eq!(
            pack.read("Picture/entry_065.bin")
                .expect("read 65")
                .as_deref(),
            Some(b"payload-065".as_slice())
        );
        assert_ne!(
            pack.verified_crc[1].load(Ordering::Relaxed) & (1u64 << 1),
            0
        );

        // Flip a byte in entry 65 after verification: cached bit skips CRC recomputation.
        let cached_offset = pack.entries[65].offset as usize;
        backing.lock().expect("lock")[cached_offset] ^= 0x01;
        let second = pack
            .read("Picture/entry_065.bin")
            .expect("verified bit skips CRC recheck")
            .expect("present");
        assert_ne!(second, b"payload-065");

        // Unverified entry 66 still checks CRC on its first read.
        let unverified_offset = pack.entries[66].offset as usize;
        backing.lock().expect("lock")[unverified_offset] ^= 0xFF;
        assert!(matches!(
            pack.read("Picture/entry_066.bin"),
            Err(MediaPackError::CrcMismatch { .. })
        ));
    }

    fn zstd_index(stored_size: u64, raw_size: u64) -> Vec<u8> {
        let path = "Picture/zstd.png";
        let mut index = Vec::new();
        index.extend_from_slice(
            &u16::try_from(path.len())
                .expect("path length")
                .to_le_bytes(),
        );
        index.extend_from_slice(&32u64.to_le_bytes());
        index.extend_from_slice(&stored_size.to_le_bytes());
        index.extend_from_slice(&raw_size.to_le_bytes());
        index.extend_from_slice(&0u32.to_le_bytes());
        index.push(BodyCodec::Zstd as u8);
        index.push(0);
        index.extend_from_slice(path.as_bytes());
        index
    }

    #[test]
    fn zstd_entries_reject_invalid_sizes_and_extreme_expansion_ratios() {
        // stored_size > raw_size must be rejected.
        let index = zstd_index(512, 256);
        let error = parse_index(&index, 1, 1024, VERSION)
            .expect_err("zstd stored_size > raw_size must be rejected");
        assert!(matches!(error, MediaPackError::Corrupt { .. }));

        // Empty zstd body must be rejected.
        let index = zstd_index(0, 256);
        let error =
            parse_index(&index, 1, 1024, VERSION).expect_err("empty zstd body must be rejected");
        assert!(matches!(error, MediaPackError::Corrupt { .. }));

        // Below ZSTD_MIN_BYTES must be rejected.
        let index = zstd_index(32, (ZSTD_MIN_BYTES - 1) as u64);
        let error =
            parse_index(&index, 1, 1024, VERSION).expect_err("tiny zstd raw_size must be rejected");
        assert!(matches!(error, MediaPackError::Corrupt { .. }));

        // Small compressible asset expanding to <= 1 MiB floor stays valid.
        let index = zstd_index(64, ZSTD_RATIO_FLOOR);
        assert!(parse_index(&index, 1, 1024, VERSION).is_ok());

        // Expanding past the 1 MiB floor for a tiny stream must be rejected.
        let index = zstd_index(64, ZSTD_RATIO_FLOOR + 1);
        let error = parse_index(&index, 1, 1024, VERSION)
            .expect_err("zstd expansion above floor must be rejected");
        assert!(matches!(error, MediaPackError::Corrupt { .. }));

        // Above the floor, expansion at exactly 512x passes and 512x + 1 fails.
        let stored = 4096u64;
        let max_raw = stored * MAX_ZSTD_EXPANSION_RATIO;
        assert!(parse_index(&zstd_index(stored, max_raw), 1, 8192, VERSION).is_ok());
        let error = parse_index(&zstd_index(stored, max_raw + 1), 1, 8192, VERSION)
            .expect_err("zstd expansion above ratio cap must be rejected");
        assert!(matches!(error, MediaPackError::Corrupt { .. }));
    }

    #[test]
    fn zstd_read_entry_rechecks_bounds_before_allocating() {
        let cases = [
            (512u64, 256u64),
            (0u64, 256u64),
            (64u64, ZSTD_RATIO_FLOOR + 1),
            (64u64, MAX_ENTRY_RAW_BYTES + 1),
        ];
        for (stored_size, raw_size) in cases {
            let mut by_lower_path = HashMap::new();
            by_lower_path.insert("picture/bad.bin".to_owned(), 0);
            let pack = MediaPack {
                path: PathBuf::from("synthetic.pak"),
                source: Mutex::new(Box::new(CursorSource(std::io::Cursor::new(Vec::new())))),
                entries: vec![Entry {
                    path: "Picture/bad.bin".to_owned(),
                    offset: HEADER_SIZE,
                    size: stored_size,
                    raw_size,
                    crc: 0,
                    codec: BodyCodec::Zstd,
                }],
                by_lower_path,
                verified_crc: Box::new([AtomicU64::new(0)]),
            };
            let error = pack
                .read_entry(0)
                .expect_err("read_entry must reject invalid zstd bounds before allocating");
            assert!(matches!(error, MediaPackError::Corrupt { .. }));
        }
    }

    #[test]
    fn media_pack_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<MediaPack>();
    }
}
