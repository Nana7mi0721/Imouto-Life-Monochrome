mod m12;
use m12::{save_fixture::synthetic_valid_save, Fixture};
use std::{fs, process::Command};
use wolf_shell::platform::paths::{migrate_legacy_saves, SaveDirLock, SaveLocation, SaveMigration};

#[test]
fn lease_survives_a_contender_and_releases_after_process_exit() {
    const CHILD: &str = "WOLF_M12_LEASE_TEST_DIR";
    if let Some(path) = std::env::var_os(CHILD) {
        let _lock = SaveDirLock::acquire(std::path::Path::new(&path)).unwrap();
        std::process::exit(22);
    }
    let env = Fixture::new("leases");
    let exe = std::env::current_exe().unwrap();
    let status = Command::new(exe)
        .args([
            "--exact",
            "lease_survives_a_contender_and_releases_after_process_exit",
        ])
        .env(CHILD, env.save())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(22));
    let _a = SaveDirLock::acquire(&env.save()).unwrap();
    let _b = SaveDirLock::acquire(&env.0.join("other")).unwrap();
    assert!(SaveDirLock::acquire(&env.save()).is_err());
    let file = env.0.join("file");
    fs::write(&file, b"blocked").unwrap();
    assert!(SaveDirLock::acquire(&file)
        .unwrap_err()
        .contains("--save-dir"));
}

#[test]
fn upgrade_resumes_a_partial_copy_and_never_replaces_later_progress() {
    let env = Fixture::new("upgrade");
    let target = env.0.join("user/Save");
    let _lock = SaveDirLock::acquire(&target).unwrap();
    let names = [
        "System.sav",
        "SaveData01.sav",
        "SaveData02.sav",
        "SaveData03.sav",
        "SaveData04.sav",
    ];
    for name in names {
        fs::write(env.save().join(name), synthetic_valid_save(name)).unwrap();
    }
    let migrate = || migrate_legacy_saves(&env.0, &target, SaveLocation::User);
    fs::create_dir(target.join(names[2])).unwrap();
    assert!(migrate().is_err());
    assert!(target.join(".imouto-migration-pending").exists());
    assert_eq!(
        fs::read(target.join(names[1])).unwrap(),
        synthetic_valid_save(names[1])
    );
    fs::remove_dir(target.join(names[2])).unwrap();
    assert!(matches!(
        migrate().unwrap(),
        SaveMigration::Migrated { files: 3, .. }
    ));
    for name in names {
        assert_eq!(
            fs::read(target.join(name)).unwrap(),
            fs::read(env.save().join(name)).unwrap()
        );
    }
    fs::write(target.join(names[1]), b"new progress").unwrap();
    assert_eq!(migrate().unwrap(), SaveMigration::None);
    assert_eq!(fs::read(target.join(names[1])).unwrap(), b"new progress");
}

#[test]
fn conflicting_saves_and_an_invalid_source_are_never_merged() {
    let env = Fixture::new("conflict");
    let target = env.0.join("user/Save");
    let _lock = SaveDirLock::acquire(&target).unwrap();
    let migrate = || migrate_legacy_saves(&env.0, &target, SaveLocation::User);
    assert_eq!(migrate().unwrap(), SaveMigration::None);
    fs::write(env.save().join("System.sav"), synthetic_valid_save("old")).unwrap();
    fs::write(env.save().join("SaveData01.sav"), b"bad").unwrap();
    assert!(migrate().is_err());
    assert!(!target.join("System.sav").exists());
    fs::write(target.join("System.sav"), synthetic_valid_save("current")).unwrap();
    assert!(matches!(migrate().unwrap(), SaveMigration::Conflict { .. }));
    assert_eq!(
        fs::read(target.join("System.sav")).unwrap(),
        synthetic_valid_save("current")
    );
    assert_eq!(
        fs::read(env.save().join("System.sav")).unwrap(),
        synthetic_valid_save("old")
    );
}

#[test]
fn a_pristine_system_template_does_not_block_settings_or_slot_only_migration() {
    let Some(data) = std::env::var_os("WOLF_DATA_ROOT").map(std::path::PathBuf::from) else {
        eprintln!("skipping: no data");
        return;
    };
    let template = data.join("Save/System.sav");
    if !template.is_file() {
        eprintln!("skipping: no retail template");
        return;
    }
    let env = Fixture::new("upgrade-settings");
    let mut game =
        wolf_game::Game::with_overlays_and_save_dir_and_media(&data, Vec::new(), env.save(), None)
            .unwrap();
    game.prime_engine();
    game.boot().unwrap();
    game.vm.vars.set_sys(52, 130);
    game.save_system_settings().unwrap();
    let settings = fs::read(env.save().join("System.sav")).unwrap();
    let stock = fs::read(&template).unwrap();
    assert_ne!(settings, stock);
    let slots = [
        "SaveData01.sav",
        "SaveData02.sav",
        "SaveData03.sav",
        "SaveData04.sav",
    ];
    for name in slots {
        game.save_to(&env.save().join(name)).unwrap();
    }
    for include_settings in [true, false] {
        let target = env
            .0
            .join(if include_settings { "user" } else { "slots" })
            .join("Save");
        let _lock = SaveDirLock::acquire(&target).unwrap();
        fs::copy(&template, target.join("System.sav")).unwrap();
        if !include_settings {
            fs::remove_file(env.save().join("System.sav")).unwrap();
        }
        let migrate = || migrate_legacy_saves(&env.0, &target, SaveLocation::User).unwrap();
        let count = if include_settings { 5 } else { 4 };
        assert!(matches!(migrate(), SaveMigration::Migrated { files, .. } if files == count));
        assert_eq!(migrate(), SaveMigration::None);
        let system = fs::read(target.join("System.sav")).unwrap();
        assert_eq!(&system, if include_settings { &settings } else { &stock });
        for name in slots {
            assert_eq!(
                fs::read(target.join(name)).unwrap(),
                fs::read(env.save().join(name)).unwrap()
            );
        }
    }
}
