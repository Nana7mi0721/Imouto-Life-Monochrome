use crate::m12;

use m12::{save_fixture::synthetic_valid_save, Fixture};
use std::{fs, path::Path, sync::Arc};
use wolf_shell::{
    android_staging::{
        AndroidUserPaths, DirAssetSource, StagingPlan, StagingProgress, GAME_DAT_REL,
        SYSTEM_SAVE_REL,
    },
    platform::paths::SaveDirLock,
};

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn setup(label: &str) -> (Fixture, AndroidUserPaths) {
    let env = Fixture::new(&format!("android-staging-{label}"));
    let paths = AndroidUserPaths::from_files_dir(&env.0);
    let assets = env.0.join("assets");
    write(&assets.join(GAME_DAT_REL), b"updated");
    write(&assets.join(SYSTEM_SAVE_REL), b"retail");
    (env, paths)
}

fn stage(paths: &AndroidUserPaths) -> StagingProgress {
    let source = DirAssetSource::new(paths.files_dir.join("assets"));
    StagingPlan::new(paths.clone(), "current", Arc::new(source))
        .start()
        .wait()
}

fn prepare_upgrade(paths: &AndroidUserPaths, stamp: &str) {
    write(&paths.game_dat_path(), b"original");
    write(&paths.staging_stamp, stamp.as_bytes());
    write(&paths.data_dir.join("leftover.tmp"), b"untouched");
    write(&paths.config_file, b"preferences");
}

fn assert_blocked(paths: &AndroidUserPaths) {
    let result = stage(paths);
    assert!(
        !paths.system_save_path().try_exists().unwrap(),
        "{result:?}"
    );
    assert!(result.completed && result.error.is_some(), "{result:?}");
    assert_eq!(result.done_files, 0);
    assert!(!paths.staging_stamp.try_exists().unwrap());
    assert_eq!(fs::read(paths.game_dat_path()).unwrap(), b"original");
    assert_eq!(
        fs::read(paths.data_dir.join("leftover.tmp")).unwrap(),
        b"untouched"
    );
    assert_eq!(fs::read(&paths.config_file).unwrap(), b"preferences");
}

#[test]
fn lone_previous_save_is_never_replaced_by_a_seed_even_on_retry() {
    let (env, paths) = setup("previous");
    prepare_upgrade(&paths, "old");
    let previous = synthetic_valid_save("previous");
    let backup = env.save().join("System.sav.prev");
    write(&backup, &previous);
    for _ in 0..2 {
        assert_blocked(&paths);
        assert_eq!(fs::read(&backup).unwrap(), previous);
    }
}

#[test]
fn matching_stamp_cannot_hide_a_damaged_previous_save() {
    let (env, paths) = setup("damaged");
    prepare_upgrade(&paths, "current");
    let backup = env.save().join("System.sav.prev");
    write(&backup, b"truncated");
    assert_blocked(&paths);
    assert_eq!(fs::read(backup).unwrap(), b"truncated");
}

#[test]
fn interrupted_save_import_and_migration_artifacts_are_preserved() {
    for (i, name) in [
        "System.sav.42.1.tmp",
        "SYSTEM.SAV.42.1.swap.tmp",
        "System.sav.recovery",
        ".imouto-import-v1",
        ".imouto-import-v1.42.1.tmp",
        ".imouto-import-committed-v1.42.1.tmp",
        ".imouto-migration-pending",
        ".imouto-save-migration-v1",
    ]
    .into_iter()
    .enumerate()
    {
        let (env, paths) = setup(&format!("artifact-{i}"));
        prepare_upgrade(&paths, "old");
        let file = env.save().join(name);
        write(&file, b"partial");
        assert_blocked(&paths);
        assert_eq!(fs::read(file).unwrap(), b"partial", "{name}");
    }
}

#[test]
fn interrupted_upgrade_preserves_all_slots_and_backups_until_system_is_restored() {
    let (env, paths) = setup("upgrade");
    prepare_upgrade(&paths, "old");
    let previous = synthetic_valid_save("old system");
    let system = synthetic_valid_save("current system");
    let backup = env.0.join("Save-backup-20260101-010203/System.sav");
    write(&backup, &previous);
    for slot in 1..=4 {
        write(
            &env.save().join(format!("SaveData{slot:02}.sav")),
            &[slot; 8],
        );
    }
    assert_blocked(&paths);
    let prev = env.save().join("System.sav.prev");
    write(&prev, &previous);
    write(&paths.system_save_path(), &system);
    let blocker = paths.data_dir.join("MapData");
    write(&blocker, b"blocked");
    write(&env.0.join("assets/MapData/Title.mps"), b"map");
    let interrupted = stage(&paths);
    assert!(interrupted.error.is_some());
    assert_eq!(interrupted.done_files, 1);
    assert!(!paths.staging_stamp.try_exists().unwrap());
    fs::remove_file(blocker).unwrap();
    let retry = stage(&paths);
    assert!(retry.is_ok(), "{retry:?}");
    assert!(paths.is_up_to_date("current"));
    assert_eq!(fs::read(paths.game_dat_path()).unwrap(), b"updated");
    assert_eq!(fs::read(paths.system_save_path()).unwrap(), system);
    assert_eq!(fs::read(prev).unwrap(), previous);
    assert_eq!(fs::read(backup).unwrap(), previous);
    assert_eq!(fs::read(&paths.config_file).unwrap(), b"preferences");
    for slot in 1..=4 {
        assert_eq!(
            fs::read(env.save().join(format!("SaveData{slot:02}.sav"))).unwrap(),
            [slot; 8]
        );
    }
}

#[test]
fn verified_import_rollback_runs_under_the_lease_before_seed_checks() {
    let (env, paths) = setup("rollback");
    prepare_upgrade(&paths, "old");
    let name = "Save-backup-20260101-010203";
    let backup = env.0.join(name).join("System.sav");
    let system = synthetic_valid_save("verified");
    write(&backup, &system);
    let prev = env.save().join("System.sav.prev");
    write(&prev, b"older");
    let body = format!(
        "{name}\n\nSystem.sav {} {:08x}\n",
        system.len(),
        crc32fast::hash(&system)
    );
    let journal = env.save().join(".imouto-import-v1");
    let record = format!("{:08x}\n{body}", crc32fast::hash(body.as_bytes()));
    write(&journal, record.as_bytes());
    let lease = SaveDirLock::acquire(&env.save()).unwrap();
    assert!(stage(&paths).error.is_some());
    assert_eq!(fs::read(&journal).unwrap(), record.as_bytes());
    assert!(!paths.system_save_path().try_exists().unwrap());
    drop(lease);

    write(&backup, b"wrong");
    assert_blocked(&paths);
    assert_eq!(fs::read(&journal).unwrap(), record.as_bytes());
    assert_eq!(fs::read(&backup).unwrap(), b"wrong");
    assert_eq!(fs::read(&prev).unwrap(), b"older");

    write(&backup, &system);
    let result = stage(&paths);
    assert!(result.is_ok(), "{result:?}");
    assert!(!journal.try_exists().unwrap());
    assert_eq!(fs::read(paths.system_save_path()).unwrap(), system);
    assert_eq!(fs::read(backup).unwrap(), system);
    assert_eq!(fs::read(prev).unwrap(), b"older");
}

#[test]
fn empty_install_seeds_once_and_preserves_the_players_system_on_relaunch() {
    let (env, paths) = setup("empty");
    fs::remove_dir(env.save()).unwrap();
    assert!(!paths.save_dir.try_exists().unwrap());
    let first = stage(&paths);
    assert!(first.is_ok(), "{first:?}");
    assert!(paths.save_dir.join(".imouto-instance.lock").is_file());
    assert_eq!(fs::read(paths.system_save_path()).unwrap(), b"retail");
    assert!(paths.is_up_to_date("current"));
    let system = synthetic_valid_save("player");
    write(&paths.system_save_path(), &system);
    assert!(stage(&paths).skipped_up_to_date);
    assert_eq!(fs::read(paths.system_save_path()).unwrap(), system);
}

#[cfg(any(unix, windows))]
#[test]
fn import_rollback_cannot_replace_a_linked_system_save_or_read_a_linked_backup() {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file as symlink;

    for linked_backup in [false, true] {
        let (env, paths) = setup(&format!("linked-{linked_backup}"));
        prepare_upgrade(&paths, "current");
        let name = "Save-backup-20260101-010203";
        let backup = env.0.join(name).join("System.sav");
        let system = synthetic_valid_save("verified");
        let target = env.0.join("original.sav");
        write(&target, &system);
        fs::create_dir(backup.parent().unwrap()).unwrap();
        let link = if linked_backup {
            backup.clone()
        } else {
            write(&backup, &system);
            paths.system_save_path()
        };
        if let Err(err) = symlink(&target, &link) {
            #[cfg(windows)]
            if err.raw_os_error() == Some(1314) {
                eprintln!("skipping: symbolic link privilege unavailable");
                return;
            }
            panic!("{err}");
        }
        let body = format!(
            "{name}\n\nSystem.sav {} {:08x}\n",
            system.len(),
            crc32fast::hash(&system)
        );
        let journal = env.save().join(".imouto-import-v1");
        let record = format!("{:08x}\n{body}", crc32fast::hash(body.as_bytes()));
        write(&journal, record.as_bytes());
        let result = stage(&paths);
        assert!(link.is_symlink(), "link replaced: {result:?}");
        assert!(result.completed && result.error.is_some(), "{result:?}");
        assert_eq!(result.done_files, 0);
        assert!(!paths.staging_stamp.try_exists().unwrap());
        assert_eq!(fs::read(&journal).unwrap(), record.as_bytes());
        assert_eq!(fs::read(&target).unwrap(), system);
        assert_eq!(fs::read(&backup).unwrap(), system);
        assert_eq!(fs::read(paths.game_dat_path()).unwrap(), b"original");
    }
}

#[cfg(any(unix, windows))]
#[test]
fn a_linked_save_directory_cannot_supply_the_system_save_or_receive_the_seed() {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_dir as symlink;

    let (env, paths) = setup("linked-save-dir");
    prepare_upgrade(&paths, "current");
    let target = env.0.join("other");
    fs::create_dir(&target).unwrap();
    fs::remove_dir(env.save()).unwrap();
    if let Err(err) = symlink(&target, env.save()) {
        #[cfg(windows)]
        if err.raw_os_error() == Some(1314) {
            eprintln!("skipping: symbolic link privilege unavailable");
            return;
        }
        panic!("{err}");
    }
    let system = target.join("System.sav");
    write(&system, b"other system");
    assert!(!paths.is_up_to_date("current"));
    assert!(stage(&paths).error.is_some());
    assert_eq!(fs::read(&system).unwrap(), b"other system");
    fs::remove_file(&system).unwrap();
    assert!(stage(&paths).error.is_some());
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    assert_eq!(fs::read(paths.game_dat_path()).unwrap(), b"original");
}
