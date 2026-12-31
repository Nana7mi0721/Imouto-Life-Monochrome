use crate::m12;
use m12::{save_fixture::synthetic_valid_save, Fixture};
use std::fs;
use wolf_save::SaveFile;
use wolf_shell::save_transfer::{
    import_save_zip, import_single_sav, preview_save_zip, preview_single_sav, write_zip_entries,
    SaveTarget,
};

#[test]
fn zip_and_single_previews_partition_slots_without_disk_changes() {
    let env = Fixture::new("preview");
    let save = env.save();
    for n in ["System.sav", "SaveData01.sav", "SaveData02.sav"] {
        fs::write(save.join(n), synthetic_valid_save(n)).unwrap();
    }
    let zip = env.0.join("partial.zip");
    let input = env.0.join("slot.sav");
    fs::write(&input, synthetic_valid_save("input")).unwrap();
    fs::write(
        &zip,
        write_zip_entries(&[
            ("SaveData03.sav".into(), synthetic_valid_save("3")),
            ("SaveData02.sav".into(), synthetic_valid_save("2")),
        ])
        .unwrap(),
    )
    .unwrap();
    let p = preview_save_zip(&save, &zip).unwrap();
    assert_eq!(p.added_files, ["SaveData03.sav"]);
    assert_eq!(p.overwritten_files, ["SaveData02.sav"]);
    assert_eq!(p.retained_files, ["System.sav"]);
    assert_eq!(p.removed_files, ["SaveData01.sav"]);
    assert!(p.compatibility_warning);
    let p = preview_single_sav(&save, SaveTarget::Slot(2), &input).unwrap();
    assert_eq!(p.retained_files, ["System.sav", "SaveData01.sav"]);
    assert!(p.removed_files.is_empty());
    assert_eq!(fs::read_dir(&save).unwrap().count(), 3);
    assert_eq!(fs::read_dir(&env.0).unwrap().count(), 3);
}

#[test]
fn foreign_title_truncation_and_unconfirmed_bad_checksum_never_write() {
    let env = Fixture::new("reject");
    let save = env.save();
    let input = env.0.join("source.sav");
    let zip = env.0.join("source.zip");
    let mut bytes = synthetic_valid_save("valid");
    let mut foreign = SaveFile::parse(&bytes).unwrap();
    foreign.name = "A different game".into();
    bytes[2] ^= 1;
    for data in [
        foreign.to_bytes().unwrap(),
        bytes[..50].to_vec(),
        bytes.clone(),
    ] {
        fs::write(&input, &data).unwrap();
        fs::write(
            &zip,
            write_zip_entries(&[("System.sav".into(), data)]).unwrap(),
        )
        .unwrap();
        assert!(import_single_sav(&save, SaveTarget::System, &input).is_err());
        assert!(import_save_zip(&save, &zip).is_err());
        assert_eq!(fs::read_dir(&save).unwrap().count(), 0);
    }
    assert_eq!(
        preview_save_zip(&save, &zip)
            .unwrap()
            .checksum_warning_files,
        ["System.sav"]
    );
}

#[test]
fn retail_system_and_generated_progress_are_not_interchangeable() {
    let Some(data) = std::env::var_os("WOLF_DATA_ROOT").map(std::path::PathBuf::from) else {
        eprintln!("skipping: no data");
        return;
    };
    let system = data.join("Save/System.sav");
    if !system.is_file() {
        eprintln!("skipping: no system template");
        return;
    }
    let env = Fixture::new("retail");
    let save = env.save();
    let verify = |path: &std::path::Path, target| preview_single_sav(&save, target, path);
    assert!(
        !verify(&system, SaveTarget::System)
            .unwrap()
            .compatibility_warning
    );
    assert!(verify(&system, SaveTarget::Slot(1)).is_err());
    let mut game =
        wolf_game::Game::with_overlays_and_save_dir_and_media(&data, Vec::new(), &save, None)
            .unwrap();
    game.prime_engine();
    game.boot().unwrap();
    let progress = env.0.join("progress.sav");
    game.save_to(&progress).unwrap();
    assert!(
        !verify(&progress, SaveTarget::Slot(1))
            .unwrap()
            .compatibility_warning
    );
    assert!(verify(&progress, SaveTarget::System).is_err());
}
