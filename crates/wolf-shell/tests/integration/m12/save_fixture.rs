/// Builds a minimal, offline, structurally valid encrypted WOLF `.sav` fixture.
pub fn synthetic_valid_save(label: &str) -> Vec<u8> {
    let mut name_raw = b"Imouto! Life ~Monochrome~ zh-CN Ver.".to_vec();
    name_raw.push(0);

    let mut plain = vec![0u8; wolf_save::HEADER_LEN];
    plain[0] = crc32fast::hash(label.as_bytes()) as u8;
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
    let parsed = wolf_save::SaveFile::parse(&encrypted).expect("synthetic save must parse");
    assert!(parsed.checksum_ok());
    encrypted
}
