//! DXArchive **version 6** (old-generation) reader.
//!
//! WOLF RPG Editor 2.xx games ship their assets in the pre-2016 DXArchive
//! layout. It differs from the modern v8 container this module otherwise reads
//! in almost every way:
//!
//! * the 48-byte `DARC_HEAD_VER6` is itself XOR-obfuscated (the v8 header is
//!   plaintext), so even the magic is hidden;
//! * the XOR key is one fixed twelve-byte archive-wide stream, derived by
//!   `KeyCreate` from the built-in "Wolf RPG v2.20" key string -- there is no
//!   per-file CRC key;
//! * the file-head record is 64 bytes and the directory record 32, and file
//!   bodies are addressed relative to `DataStartAddress` while the file and
//!   directory tables are addressed relative to the name table.
//!
//! The reference implementation is
//! `docs/vendor/uberwolf-ref/DXLib/DXArchiveVer6.cpp` (`Decode` at line 1343,
//! `DecodeArchive` at line 1758). The body decompressor is byte-for-byte the
//! same LZ77 variant as v8, so it reuses `super::lz`; only the container and the
//! key differ.

use crate::bytes::Reader;
use crate::error::{Error, Result};

use super::lz;
use super::{ArchiveEntry, NO_COMPRESSION};

/// `DXA_HEAD_VER6`: the two ASCII bytes `DX`, little-endian once decrypted.
const DXA_HEAD: u16 = 0x5844;

/// Size of the plaintext `DARC_HEAD_VER6` that starts every v6 archive.
pub(super) const HEAD_SIZE_VER6: usize = 48;

/// `DARC_FILEHEAD_VER6` is eight `u64`s (name, attributes, three times, three
/// data fields).
pub(super) const FILE_HEAD_SIZE_VER6: usize = 64;

/// `DARC_DIRECTORY_VER6` is four `u64`s.
pub(super) const DIRECTORY_SIZE_VER6: usize = 32;

/// `DXA_KEYSTR_LENGTH_VER6`: the XOR key is twelve bytes wide.
const KEY_LEN: usize = 12;

/// `FILE_ATTRIBUTE_DIRECTORY`: marks a directory file-head.
const ATTRIBUTE_DIRECTORY: u64 = 0x0010;

/// Deepest directory nesting accepted, as a guard against a cyclic tree.
const MAX_DEPTH: usize = 32;

/// The fixed "Wolf RPG v2.20" key string used by old-generation archives.
///
/// This is the `DEFAULT_CRYPT_MODES` entry for WOLF RPG v2.20; `KeyCreate`
/// transforms it into the twelve-byte XOR stream
/// `c7 05 ca 7d 8d e3 de f1 d9 0c 85 f4`.
const KEY_SRC_V220: [u8; KEY_LEN] = [
    0x38, 0x50, 0x40, 0x28, 0x72, 0x4f, 0x21, 0x70, 0x3b, 0x73, 0x35, 0x38,
];

/// Decoded `DARC_HEAD_VER6`, the fields that survive header decryption.
#[derive(Debug, Clone, Copy)]
pub(super) struct HeadVer6 {
    /// Archive version (6 for the archives this reader targets, 6..=8 valid).
    pub(super) version: u16,
    /// `DARC_HEAD_VER6.HeadSize`: the size of the name/file/directory tables.
    pub(super) head_size: u32,
    /// Offset of the first file body; file addresses are relative to this.
    pub(super) data_start: u64,
    /// Offset of the head region (the "NameP" table base).
    pub(super) file_name_table_start: u64,
    /// Offset of the file table inside the head region.
    pub(super) file_table_start: u64,
    /// Offset of the directory table inside the head region.
    pub(super) directory_table_start: u64,
    /// Code page of the stored names, 932 (Shift-JIS) for WOLF archives.
    pub(super) code_page: u32,
}

/// A parsed v6 archive: the header plus the twelve-byte archive-wide key.
#[derive(Debug, Clone)]
pub(super) struct Ver6 {
    pub(super) head: HeadVer6,
    key: [u8; KEY_LEN],
}

/// Parse a v6 archive and walk its directory tree.
pub(super) fn open(data: &[u8]) -> Result<(Ver6, Vec<ArchiveEntry>)> {
    let key = key_create(&KEY_SRC_V220);
    let head = parse_header(data, &key)?;
    let head_bytes = read_head_region(data, &head, &key)?;
    let entries = Tables {
        head: &head_bytes,
        file_table: super::size_of(head.file_table_start)?,
        directory_table: super::size_of(head.directory_table_start)?,
    }
    .walk_all(&head)?;
    Ok((Ver6 { head, key }, entries))
}

/// Decrypt and parse the 48-byte v6 header.
fn parse_header(data: &[u8], key: &[u8; KEY_LEN]) -> Result<HeadVer6> {
    const WHAT: &str = "DXArchive v6 head";
    let mut raw = super::slice_of(data, 0, HEAD_SIZE_VER6, WHAT)?.to_vec();
    key_conv(&mut raw, key, 0);

    let mut reader = Reader::new(&raw);
    let head = reader.u16()?;
    if head != DXA_HEAD {
        return Err(Error::magic(
            WHAT,
            0,
            &head.to_le_bytes(),
            &DXA_HEAD.to_le_bytes(),
        ));
    }
    let version = reader.u16()?;
    if !(6..=8).contains(&version) {
        return Err(Error::field(
            WHAT,
            2,
            format!("unsupported old-generation archive version 0x{version:04X}"),
        ));
    }
    let head_size = reader.u32()?;
    let data_start = reader.u64()?;
    let file_name_table_start = reader.u64()?;
    let file_table_start = reader.u64()?;
    let directory_table_start = reader.u64()?;
    let code_page = reader.u32()?;

    let directory_end = directory_table_start
        .checked_add(DIRECTORY_SIZE_VER6 as u64)
        .ok_or_else(|| Error::field(WHAT, 32, "directory table offset overflows u64"))?;
    if directory_end > u64::from(head_size) {
        return Err(Error::field(
            WHAT,
            32,
            format!(
                "DirectoryTableStartAddress {directory_table_start} plus the 32-byte root directory exceeds HeadSize {head_size}"
            ),
        ));
    }

    Ok(HeadVer6 {
        version,
        head_size,
        data_start,
        file_name_table_start,
        file_table_start,
        directory_table_start,
        code_page,
    })
}

/// Decrypt the head region: the file-name, file and directory tables live in
/// `HeadSize` bytes starting at `FileNameTableStartAddress`, XORed from
/// position zero. Unlike v8 there is no Huffman/LZ stage on the head.
fn read_head_region(data: &[u8], head: &HeadVer6, key: &[u8; KEY_LEN]) -> Result<Vec<u8>> {
    const WHAT: &str = "DXArchive v6 head region";
    let start = super::size_of(head.file_name_table_start)?;
    let len = usize::try_from(head.head_size)
        .map_err(|_| Error::field(WHAT, 0, "head size does not fit this platform"))?;
    if len > super::MAX_HEAD_BYTES {
        return Err(Error::field(
            WHAT,
            start,
            format!(
                "head size {len} exceeds the {}-byte limit",
                super::MAX_HEAD_BYTES
            ),
        ));
    }
    let mut bytes = super::slice_of(data, start, len, WHAT)?.to_vec();
    key_conv(&mut bytes, key, 0);
    Ok(bytes)
}

impl Ver6 {
    /// Decompress one entry, returning its exact original bytes.
    ///
    /// The body is XOR-decrypted from position `entry.size` (the *plaintext*
    /// size, not the archive offset) and then, when the file-head records a
    /// press size, run through the shared LZ decoder. Unpressed bodies are the
    /// decrypted bytes verbatim.
    pub(super) fn read(&self, data: &[u8], entry: &ArchiveEntry) -> Result<Vec<u8>> {
        const WHAT: &str = "DXArchive v6 file data";
        let dest = super::size_of(entry.size)?;
        if dest == 0 {
            return Ok(Vec::new());
        }
        super::check_entry_size(dest, WHAT, entry.data_offset)?;
        let offset = super::size_of(entry.data_offset)?;
        if entry.press_size != NO_COMPRESSION {
            let press_size = super::size_of(entry.press_size)?;
            super::check_entry_expansion(dest, press_size, WHAT, entry.data_offset)?;
            let mut coded = super::slice_of(data, offset, press_size, WHAT)?.to_vec();
            key_conv(&mut coded, &self.key, entry.size);
            return super::expect_size(
                lz::decode(&coded, dest, WHAT)?,
                dest,
                WHAT,
                entry.data_offset,
            );
        }
        let mut raw = super::slice_of(data, offset, dest, WHAT)?.to_vec();
        key_conv(&mut raw, &self.key, entry.size);
        Ok(raw)
    }
}

/// The name-table, file-table and directory-table segments of the head region.
struct Tables<'a> {
    head: &'a [u8],
    file_table: usize,
    directory_table: usize,
}

/// One `DARC_DIRECTORY_VER6` record.
///
/// Only the two fields the tree walk needs are kept; `DirectoryAddress` and
/// `ParentDirectoryAddress` are read (and discarded) to validate the record.
struct Directory {
    file_head_num: u64,
    file_head_address: u64,
}

/// One `DARC_FILEHEAD_VER6` record.
struct FileHead {
    name_address: u64,
    attributes: u64,
    data_address: u64,
    data_size: u64,
    press_data_size: u64,
}

impl<'a> Tables<'a> {
    /// One `DARC_DIRECTORY_VER6`, at `offset` inside the directory table.
    fn directory(&self, offset: u64) -> Result<Directory> {
        const WHAT: &str = "DXArchive v6 directory table";
        let at = self
            .directory_table
            .checked_add(super::size_of(offset)?)
            .ok_or_else(|| {
                Error::field(
                    WHAT,
                    self.directory_table,
                    "directory offset overflows usize",
                )
            })?;
        let mut reader = Reader::new(super::slice_of(self.head, at, DIRECTORY_SIZE_VER6, WHAT)?);
        let _directory_address = reader.u64()?;
        let _parent_directory_address = reader.u64()?;
        let file_head_num = reader.u64()?;
        let file_head_address = reader.u64()?;
        Ok(Directory {
            file_head_num,
            file_head_address,
        })
    }

    /// One `DARC_FILEHEAD_VER6`, at `offset` inside the file table.
    fn file_head(&self, offset: u64) -> Result<FileHead> {
        const WHAT: &str = "DXArchive v6 file table";
        let at = self
            .file_table
            .checked_add(super::size_of(offset)?)
            .ok_or_else(|| {
                Error::field(WHAT, self.file_table, "file head offset overflows usize")
            })?;
        let mut reader = Reader::new(super::slice_of(self.head, at, FILE_HEAD_SIZE_VER6, WHAT)?);
        let name_address = reader.u64()?;
        let attributes = reader.u64()?;
        reader.skip(24)?; // DARC_FILETIME: create, last access, last write.
        Ok(FileHead {
            name_address,
            attributes,
            data_address: reader.u64()?,
            data_size: reader.u64()?,
            press_data_size: reader.u64()?,
        })
    }

    /// The original-case name of a name-table entry.
    ///
    /// The record is: `u16 pack`, `u16 parity`, `pack*4` bytes of uppercased
    /// name, then the NUL-terminated original-case CP932 name.
    fn name(&self, address: u64) -> Result<String> {
        const WHAT: &str = "DXArchive v6 name table";
        let at = super::size_of(address)?;
        let rest = super::slice_of(self.head, at, self.head.len().saturating_sub(at), WHAT)?;
        let mut reader = Reader::new(rest);
        let pack = reader.u16()?;
        let parity = reader.u16()?;
        let upper_len = usize::from(pack)
            .checked_mul(4)
            .ok_or_else(|| Error::field(WHAT, at, "name pack count overflows usize"))?;
        let upper_block = reader.take(upper_len)?;
        let upper_end = upper_block
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(upper_block.len());
        let sum = upper_block[..upper_end]
            .iter()
            .fold(0u16, |acc, &byte| acc.wrapping_add(u16::from(byte)));
        if sum != parity {
            return Err(Error::field(
                WHAT,
                at,
                format!("name parity {parity:#06X} does not match the summed bytes {sum:#06X}"),
            ));
        }
        let tail = &rest[reader.pos()..];
        let end = tail
            .iter()
            .position(|&byte| byte == 0)
            .ok_or_else(|| Error::field(WHAT, at, "file name is not NUL terminated"))?;
        let name = super::decode_cp932(&tail[..end]);
        super::validate_entry_name(&name, WHAT, at)?;
        Ok(name)
    }

    /// Walk the whole tree starting at the archive root (directory offset 0).
    fn walk_all(&self, head: &HeadVer6) -> Result<Vec<ArchiveEntry>> {
        let mut out = Vec::new();
        let mut state = super::WalkState::new();
        self.walk(0, "", 0, head.data_start, &mut state, &mut out)?;
        Ok(out)
    }

    /// Walk one directory and everything below it, appending files to `out`.
    fn walk(
        &self,
        dir_offset: u64,
        prefix: &str,
        depth: usize,
        data_start: u64,
        state: &mut super::WalkState,
        out: &mut Vec<ArchiveEntry>,
    ) -> Result<()> {
        const WHAT: &str = "DXArchive v6 directory tree";
        if depth > MAX_DEPTH {
            return Err(Error::field(
                WHAT,
                self.directory_table,
                "directory nesting is too deep",
            ));
        }
        let directory = self.directory(dir_offset)?;
        state.enter(dir_offset, directory.file_head_num, WHAT, self.file_table)?;

        for index in 0..directory.file_head_num {
            let slot = index
                .checked_mul(FILE_HEAD_SIZE_VER6 as u64)
                .and_then(|step| directory.file_head_address.checked_add(step))
                .ok_or_else(|| {
                    Error::field(WHAT, self.file_table, "file head index overflows u64")
                })?;
            let file = self.file_head(slot)?;
            let name = self.name(file.name_address)?;

            if file.attributes & ATTRIBUTE_DIRECTORY != 0 {
                let mut child = String::with_capacity(prefix.len() + name.len() + 1);
                child.push_str(prefix);
                child.push_str(&name);
                child.push('/');
                self.walk(file.data_address, &child, depth + 1, data_start, state, out)?;
                continue;
            }

            let data_offset = data_start.checked_add(file.data_address).ok_or_else(|| {
                Error::field(WHAT, self.file_table, "file body offset overflows u64")
            })?;
            let directory_path = prefix.strip_suffix('/').unwrap_or(prefix);
            out.push(ArchiveEntry {
                name,
                directory: directory_path.to_string(),
                data_offset,
                size: file.data_size,
                press_size: file.press_data_size,
                huff_press_size: NO_COMPRESSION,
                is_compressed: file.press_data_size != NO_COMPRESSION,
                upper_name: Vec::new(),
                ancestor_names: Vec::new(),
            });
        }
        Ok(())
    }
}

/// Derive the twelve-byte v6 XOR key from a key source (`KeyCreate`).
///
/// The source is copied (and, when short, repeated) to twelve bytes, then each
/// byte is scrambled by a fixed invert/rotate/XOR step.
fn key_create(source: &[u8]) -> [u8; KEY_LEN] {
    let mut key = [0u8; KEY_LEN];
    if source.is_empty() {
        key = [0xAA; KEY_LEN];
    } else if source.len() > KEY_LEN {
        key.copy_from_slice(&source[..KEY_LEN]);
    } else {
        let mut index = 0;
        while index + source.len() <= KEY_LEN {
            key[index..index + source.len()].copy_from_slice(source);
            index += source.len();
        }
        if index < KEY_LEN {
            let remainder = KEY_LEN - index;
            key[index..].copy_from_slice(&source[..remainder]);
        }
    }

    key[0] = !key[0];
    key[1] = key[1].rotate_left(4);
    key[2] ^= 0x8a;
    key[3] = !key[3].rotate_left(4);
    key[4] = !key[4];
    key[5] ^= 0xac;
    key[6] = !key[6];
    key[7] = !key[7].rotate_left(5);
    key[8] = key[8].rotate_left(3);
    key[9] ^= 0x7f;
    key[10] = key[10].rotate_left(4) ^ 0xd6;
    key[11] ^= 0xcc;
    key
}

/// XOR `data` with the twelve-byte v6 key, resuming the cycle at `position`.
fn key_conv(data: &mut [u8], key: &[u8; KEY_LEN], position: u64) {
    let mut index = (position % KEY_LEN as u64) as usize;
    for byte in data.iter_mut() {
        *byte ^= key[index];
        index += 1;
        if index == KEY_LEN {
            index = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_name(table: &mut Vec<u8>, name: &str) -> u64 {
        let upper: Vec<u8> = name.bytes().map(|byte| byte.to_ascii_uppercase()).collect();
        let pack = upper.len().div_ceil(4);
        let mut padded = vec![0u8; pack * 4];
        padded[..upper.len()].copy_from_slice(&upper);
        let parity = upper
            .iter()
            .fold(0u16, |acc, &byte| acc.wrapping_add(u16::from(byte)));
        let at = table.len() as u64;
        table.extend_from_slice(&(pack as u16).to_le_bytes());
        table.extend_from_slice(&parity.to_le_bytes());
        table.extend_from_slice(&padded);
        table.extend_from_slice(name.as_bytes());
        table.push(0);
        at
    }

    fn push_file_head(
        heads: &mut Vec<u8>,
        name_address: u64,
        attributes: u64,
        data_address: u64,
        data_size: u64,
    ) {
        heads.extend_from_slice(&name_address.to_le_bytes());
        heads.extend_from_slice(&attributes.to_le_bytes());
        heads.extend_from_slice(&[0u8; 24]); // DARC_FILETIME
        heads.extend_from_slice(&data_address.to_le_bytes());
        heads.extend_from_slice(&data_size.to_le_bytes());
        heads.extend_from_slice(&NO_COMPRESSION.to_le_bytes());
    }

    fn push_directory(dirs: &mut Vec<u8>, file_head_num: u64, file_head_address: u64) {
        dirs.extend_from_slice(&NO_COMPRESSION.to_le_bytes()); // directory_address
        dirs.extend_from_slice(&0u64.to_le_bytes()); // parent_directory_address
        dirs.extend_from_slice(&file_head_num.to_le_bytes());
        dirs.extend_from_slice(&file_head_address.to_le_bytes());
    }

    /// Assemble and encrypt a v6 archive from its raw tables and one stored body.
    fn assemble_v6(names: &[u8], heads: &[u8], dirs: &[u8], body: &[u8]) -> Vec<u8> {
        let key = key_create(&KEY_SRC_V220);
        let file_table_start = names.len() as u64;
        let directory_table_start = (names.len() + heads.len()) as u64;
        let head_size = (directory_table_start + dirs.len() as u64) as u32;
        let data_start = HEAD_SIZE_VER6 as u64 + u64::from(head_size);

        let mut header = Vec::with_capacity(HEAD_SIZE_VER6);
        header.extend_from_slice(&DXA_HEAD.to_le_bytes());
        header.extend_from_slice(&6u16.to_le_bytes());
        header.extend_from_slice(&head_size.to_le_bytes());
        header.extend_from_slice(&data_start.to_le_bytes());
        header.extend_from_slice(&(HEAD_SIZE_VER6 as u64).to_le_bytes());
        header.extend_from_slice(&file_table_start.to_le_bytes());
        header.extend_from_slice(&directory_table_start.to_le_bytes());
        header.extend_from_slice(&932u64.to_le_bytes());
        assert_eq!(header.len(), HEAD_SIZE_VER6);
        key_conv(&mut header, &key, 0);

        let mut head = Vec::new();
        head.extend_from_slice(names);
        head.extend_from_slice(heads);
        head.extend_from_slice(dirs);
        key_conv(&mut head, &key, 0);

        let mut stored = body.to_vec();
        key_conv(&mut stored, &key, body.len() as u64);

        let mut out = header;
        out.extend_from_slice(&head);
        out.extend_from_slice(&stored);
        out
    }

    /// Root holds directory "A" whose one child is `leaf_name`.
    fn nested_archive(leaf_name: &str) -> Vec<u8> {
        let mut names = Vec::new();
        let mut heads = Vec::new();
        let mut dirs = Vec::new();
        let dir = push_name(&mut names, "A");
        let leaf = push_name(&mut names, leaf_name);
        push_file_head(&mut heads, dir, ATTRIBUTE_DIRECTORY, 32, 0);
        push_file_head(&mut heads, leaf, 0, 0, 5);
        push_directory(&mut dirs, 1, 0);
        push_directory(&mut dirs, 1, 64);
        assemble_v6(&names, &heads, &dirs, b"hello")
    }

    #[test]
    fn key_create_derives_the_measured_v220_key() {
        assert_eq!(
            key_create(&KEY_SRC_V220),
            [0xC7, 0x05, 0xCA, 0x7D, 0x8D, 0xE3, 0xDE, 0xF1, 0xD9, 0x0C, 0x85, 0xF4]
        );
    }

    #[test]
    fn key_conv_is_a_twelve_byte_cycle_at_position() {
        let key = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let mut data = [0u8; 14];
        key_conv(&mut data, &key, 10);
        assert_eq!(data, [11, 12, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    }

    #[test]
    fn a_nested_v6_archive_walks_and_decodes_its_leaf() {
        let bytes = nested_archive("leaf.txt");
        let (state, entries) = open(&bytes).expect("open v6 archive");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "leaf.txt");
        assert_eq!(entries[0].directory, "A");
        assert_eq!(
            state.read(&bytes, &entries[0]).expect("read leaf"),
            b"hello"
        );
    }

    #[test]
    fn a_diamond_directory_dag_is_rejected() {
        let mut names = Vec::new();
        let mut heads = Vec::new();
        let mut dirs = Vec::new();
        let a = push_name(&mut names, "A");
        let b = push_name(&mut names, "B");
        let leaf = push_name(&mut names, "leaf.txt");
        push_file_head(&mut heads, a, ATTRIBUTE_DIRECTORY, 32, 0);
        push_file_head(&mut heads, b, ATTRIBUTE_DIRECTORY, 32, 0);
        push_file_head(&mut heads, leaf, 0, 0, 5);
        push_directory(&mut dirs, 2, 0);
        push_directory(&mut dirs, 1, 128);
        let bytes = assemble_v6(&names, &heads, &dirs, b"hello");
        let error = open(&bytes).expect_err("diamond DAG must be rejected");
        match error {
            Error::Field { msg, .. } => assert!(msg.contains("more than once"), "{msg}"),
            other => panic!("expected a field error, got {other:?}"),
        }
    }

    #[test]
    fn a_self_referencing_v6_directory_is_rejected() {
        let mut names = Vec::new();
        let mut heads = Vec::new();
        let mut dirs = Vec::new();
        let loop_name = push_name(&mut names, "loop");
        push_file_head(&mut heads, loop_name, ATTRIBUTE_DIRECTORY, 0, 0);
        push_directory(&mut dirs, 1, 0);
        let bytes = assemble_v6(&names, &heads, &dirs, b"");
        assert!(open(&bytes).is_err());
    }

    #[test]
    fn v6_entry_names_with_separators_or_dot_segments_are_rejected() {
        for name in ["../evil.png", "dir/file.png", "C:evil.png", ".."] {
            let bytes = nested_archive(name);
            let error = open(&bytes).expect_err("unsafe name must be rejected");
            assert!(
                matches!(error, Error::Field { .. }),
                "name {name:?}: got {error:?}"
            );
        }
    }

    #[test]
    fn a_v6_archive_cannot_claim_more_entries_than_the_limit() {
        let mut names = Vec::new();
        let mut heads = Vec::new();
        let mut dirs = Vec::new();
        let leaf = push_name(&mut names, "leaf.txt");
        push_file_head(&mut heads, leaf, 0, 0, 1);
        push_directory(&mut dirs, crate::dxarchive::MAX_ENTRIES as u64 + 1, 0);
        let bytes = assemble_v6(&names, &heads, &dirs, b"x");
        let error = open(&bytes).expect_err("entry cap must reject");
        match error {
            Error::Field { msg, .. } => assert!(msg.contains("entries"), "{msg}"),
            other => panic!("expected a field error, got {other:?}"),
        }
    }

    #[test]
    fn v6_entry_exceeding_max_entry_bytes_is_rejected_before_allocating() {
        let mut names = Vec::new();
        let mut heads = Vec::new();
        let mut dirs = Vec::new();
        let bomb = push_name(&mut names, "bomb.bin");
        heads.extend_from_slice(&bomb.to_le_bytes());
        heads.extend_from_slice(&0u64.to_le_bytes());
        heads.extend_from_slice(&[0u8; 24]);
        heads.extend_from_slice(&0u64.to_le_bytes());
        heads.extend_from_slice(&(1024u64 * 1024 * 1024).to_le_bytes()); // 1 GiB
        heads.extend_from_slice(&16u64.to_le_bytes()); // compressed
        push_directory(&mut dirs, 1, 0);

        let bytes = assemble_v6(&names, &heads, &dirs, &[0u8; 16]);
        let archive = crate::dxarchive::DxArchive::open(&bytes).expect("open crafted v6 archive");
        let err = archive
            .read(&archive.entries()[0])
            .expect_err("1 GiB v6 entry must be rejected");
        match err {
            Error::Field { msg, .. } => assert!(msg.contains("limit"), "{msg}"),
            other => panic!("expected field error, got {other:?}"),
        }
    }

    #[test]
    fn v6_compressed_entry_exceeding_expansion_ratio_is_rejected() {
        let mut names = Vec::new();
        let mut heads = Vec::new();
        let mut dirs = Vec::new();
        let bomb = push_name(&mut names, "ratio.bin");
        heads.extend_from_slice(&bomb.to_le_bytes());
        heads.extend_from_slice(&0u64.to_le_bytes());
        heads.extend_from_slice(&[0u8; 24]);
        heads.extend_from_slice(&0u64.to_le_bytes());
        heads.extend_from_slice(&(2u64 * 1024 * 1024).to_le_bytes()); // 2 MiB
        heads.extend_from_slice(&16u64.to_le_bytes()); // 16 compressed bytes
        push_directory(&mut dirs, 1, 0);

        let bytes = assemble_v6(&names, &heads, &dirs, &[0u8; 16]);
        let archive = crate::dxarchive::DxArchive::open(&bytes).expect("open crafted v6 archive");
        let err = archive
            .read(&archive.entries()[0])
            .expect_err("excessive v6 expansion ratio must be rejected");
        match err {
            Error::Field { msg, .. } => assert!(msg.contains("expansion bound"), "{msg}"),
            other => panic!("expected field error, got {other:?}"),
        }
    }

    #[test]
    fn oversized_v6_head_size_is_rejected_before_allocating() {
        let key = key_create(&KEY_SRC_V220);
        let head_size = (super::super::MAX_HEAD_BYTES as u32) + (DIRECTORY_SIZE_VER6 as u32);
        let dir_start = super::super::MAX_HEAD_BYTES as u64;
        let data_start = HEAD_SIZE_VER6 as u64 + u64::from(head_size);
        let mut header = Vec::with_capacity(HEAD_SIZE_VER6);
        header.extend_from_slice(&DXA_HEAD.to_le_bytes());
        header.extend_from_slice(&6u16.to_le_bytes());
        header.extend_from_slice(&head_size.to_le_bytes());
        header.extend_from_slice(&data_start.to_le_bytes());
        header.extend_from_slice(&(HEAD_SIZE_VER6 as u64).to_le_bytes());
        header.extend_from_slice(&0u64.to_le_bytes());
        header.extend_from_slice(&dir_start.to_le_bytes());
        header.extend_from_slice(&932u64.to_le_bytes());
        assert_eq!(header.len(), HEAD_SIZE_VER6);
        key_conv(&mut header, &key, 0);

        let err = open(&header).expect_err("oversized v6 head must be rejected");
        match err {
            Error::Field { msg, .. } => assert!(msg.contains("limit"), "{msg}"),
            other => panic!("expected field error, got {other:?}"),
        }
    }
}
