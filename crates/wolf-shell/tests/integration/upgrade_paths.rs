use crate::m12;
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
            "upgrade_paths::lease_survives_a_contender_and_releases_after_process_exit",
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
fn a_prior_template_only_install_does_not_hide_an_in_place_windows_upgrade() {
    use wolf_shell::{
        cli::LaunchOptions,
        platform::paths::{PathEnvironment, PathLayout, INSTALL_MARKER},
    };

    let fixture = Fixture::new("windows-legacy");
    let install = fixture.0.join("自定义 目录/妹！生活 ～单色～ Godot");
    let data = install.join("Data");
    let old = data.join("Save");
    fs::create_dir_all(&old).unwrap();
    fs::write(data.join("CommonEvent.dat"), b"fixture").unwrap();
    fs::write(install.join(INSTALL_MARKER), b"").unwrap();
    let paths = PathEnvironment {
        exe_dir: install,
        local_app_data: Some(fixture.0.join("Local")),
        ..Default::default()
    }
    .resolve(PathLayout::Windows, &LaunchOptions::default())
    .unwrap();
    assert_eq!(paths.data_root, data);
    assert_eq!(paths.save_location, SaveLocation::User);
    let target = &paths.save_dir;
    let _lock = SaveDirLock::acquire(target).unwrap();
    let marker = target.join(".imouto-save-migration-v1");
    fs::write(&marker, b"System.sav 155615 0c5ac986\n").unwrap();
    let backup = data.join("Save-backup-1");
    fs::create_dir(&backup).unwrap();
    fs::write(backup.join("System.sav"), b"backup").unwrap();
    let names = ["System.sav", "SaveData01.sav"];
    for name in names {
        fs::write(old.join(name), synthetic_valid_save(name)).unwrap();
    }
    let migrate = || migrate_legacy_saves(&data, target, paths.save_location).unwrap();
    assert_eq!(
        migrate(),
        SaveMigration::Migrated {
            source: old.clone(),
            files: 2
        }
    );
    for name in names {
        assert_eq!(
            fs::read(old.join(name)).unwrap(),
            synthetic_valid_save(name)
        );
        assert_eq!(
            fs::read(target.join(name)).unwrap(),
            synthetic_valid_save(name)
        );
    }
    assert_eq!(fs::read(backup.join("System.sav")).unwrap(), b"backup");
    fs::write(target.join("SaveData01.sav"), b"later").unwrap();
    assert_eq!(migrate(), SaveMigration::None);
    assert_eq!(fs::read(target.join("SaveData01.sav")).unwrap(), b"later");
}

#[test]
fn a_partial_legacy_source_must_not_be_marked_complete() {
    let fixture = Fixture::new("partial-source");
    let source = fixture.save();
    let target = fixture.0.join("user/Save");
    let _lock = SaveDirLock::acquire(&target).unwrap();
    let pending = source.join(".imouto-migration-pending");
    fs::write(&pending, b"partial").unwrap();
    fs::write(source.join("System.sav"), synthetic_valid_save("old")).unwrap();
    assert!(migrate_legacy_saves(&fixture.0, &target, SaveLocation::User).is_err());
    assert_eq!(fs::read(pending).unwrap(), b"partial");
    assert!(!target.join("System.sav").exists());
    assert!(!target.join(".imouto-save-migration-v1").exists());
}

#[test]
fn simultaneous_completed_and_pending_records_require_recovery() {
    let fixture = Fixture::new("migration-records");
    let target = fixture.0.join("user/Save");
    let _lock = SaveDirLock::acquire(&target).unwrap();
    let marker = target.join(".imouto-save-migration-v1");
    let pending = target.join(".imouto-migration-pending");
    fs::write(&marker, b"previous migration").unwrap();
    fs::write(&pending, b"interrupted").unwrap();
    assert!(migrate_legacy_saves(&fixture.0, &target, SaveLocation::User).is_err());
    assert_eq!(fs::read(marker).unwrap(), b"previous migration");
    assert_eq!(fs::read(pending).unwrap(), b"interrupted");
}

#[test]
fn template_marker_and_matching_pending_plan_are_preserved_together() {
    let fixture = Fixture::new("matching-pending");
    let target = fixture.0.join("user/Save");
    let _lock = SaveDirLock::acquire(&target).unwrap();
    let bytes = synthetic_valid_save("slot");
    let plan = format!(
        "SaveData01.sav {} {:08x}\n",
        bytes.len(),
        crc32fast::hash(&bytes)
    );
    let marker = target.join(".imouto-save-migration-v1");
    let pending = target.join(".imouto-migration-pending");
    let template = b"System.sav 155615 0c5ac986\n";
    fs::write(&marker, template).unwrap();
    fs::write(&pending, &plan).unwrap();
    fs::write(fixture.save().join("SaveData01.sav"), &bytes).unwrap();
    assert!(migrate_legacy_saves(&fixture.0, &target, SaveLocation::User).is_err());
    assert_eq!(fs::read(marker).unwrap(), template);
    assert_eq!(fs::read(pending).unwrap(), plan.as_bytes());
    assert!(!target.join("SaveData01.sav").exists());
}

#[test]
fn template_marker_allows_slot_only_migration_but_not_conflict_overwrite() {
    let fixture = Fixture::new("slot-marker");
    let target = fixture.0.join("user/Save");
    let _lock = SaveDirLock::acquire(&target).unwrap();
    let marker = target.join(".imouto-save-migration-v1");
    let template = b"System.sav 155615 0c5ac986\n";
    let slot = target.join("SaveData01.sav");
    let old = synthetic_valid_save("old slot");
    let new = synthetic_valid_save("current slot");
    fs::write(&marker, template).unwrap();
    fs::write(&slot, &new).unwrap();
    fs::write(fixture.save().join("SaveData01.sav"), &old).unwrap();
    let migrate = || migrate_legacy_saves(&fixture.0, &target, SaveLocation::User).unwrap();
    assert!(matches!(migrate(), SaveMigration::Conflict { .. }));
    assert_eq!(fs::read(&slot).unwrap(), new);
    assert_eq!(fs::read(&marker).unwrap(), template);
    fs::remove_file(&slot).unwrap();
    assert!(matches!(
        migrate(),
        SaveMigration::Migrated { files: 1, .. }
    ));
    assert_eq!(fs::read(&slot).unwrap(), old);
    let completed = fs::read(&marker).unwrap();
    assert!(completed.starts_with(b"SaveData01.sav "));
    fs::write(&slot, &new).unwrap();
    assert_eq!(migrate(), SaveMigration::None);
    assert_eq!(fs::read(&slot).unwrap(), new);
    assert_eq!(fs::read(marker).unwrap(), completed);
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
