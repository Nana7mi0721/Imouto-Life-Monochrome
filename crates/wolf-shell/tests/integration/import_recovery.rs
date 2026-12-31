use crate::m12;
use m12::{save_fixture::synthetic_valid_save, Fixture};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};
use wolf_shell::{
    cli::LaunchOptions,
    save_transfer::write_zip_entries,
    session::ShellSession,
    ui_state::{ModalDecision, ModalKind, ModalState},
};

fn options(env: &Fixture) -> Option<LaunchOptions> {
    let data = std::env::var_os("WOLF_DATA_ROOT")
        .map(PathBuf::from)
        .unwrap_or_default();
    if !data.join("Save/System.sav").is_file() {
        eprintln!("skipping: no system template");
        return None;
    }
    Some(LaunchOptions {
        data_root: Some(data),
        save_dir: Some(env.save()),
        config_dir: Some(env.0.join("Config")),
        no_audio: true,
        ..Default::default()
    })
}

#[test]
fn a_headless_reader_must_obtain_the_lease_before_deleting_a_slot() {
    let env = Fixture::new("reader");
    let Some(opts) = options(&env) else { return };
    let mut playing = ShellSession::open(&opts, false).unwrap();
    let path = env.save().join("SaveData01.sav");
    let old = synthetic_valid_save("held");
    fs::write(&path, &old).unwrap();
    let mut reader = ShellSession::open(&opts, true).unwrap();
    let delete = |reader: &mut ShellSession| {
        reader.overlay.modal = Some(ModalState::new(ModalKind::ConfirmDeleteSave { slot: 1 }));
        reader.handle_modal_decision(ModalDecision::Confirm);
    };
    delete(&mut reader);
    assert_eq!(fs::read(&path).unwrap(), old);
    playing.shutdown_clean();
    delete(&mut reader);
    assert!(!path.exists());
}

#[test]
fn single_import_needs_a_second_confirmation_and_freezes_the_reviewed_payload() {
    let env = Fixture::new("confirm");
    let Some(opts) = options(&env) else { return };
    let mut session = ShellSession::open(&opts, false).unwrap();
    let incoming = env.0.join("source.sav");
    let mut bytes = synthetic_valid_save("approved");
    bytes[2] ^= 1;
    fs::write(&incoming, &bytes).unwrap();
    for cancel in [true, false] {
        session.begin_save_import_from_path(incoming.clone());
        assert!(matches!(
            session.overlay.modal.as_ref().unwrap().kind,
            ModalKind::SelectSavImportTarget { .. }
        ));
        session.handle_modal_decision(ModalDecision::Confirm);
        let modal = session.overlay.modal.as_ref().unwrap();
        assert_eq!(modal.confirm_selected(), ModalDecision::Cancel);
        assert_eq!(modal.button_labels()[0], "仍要导入");
        assert!(modal.body().contains("校验和异常"));
        let dest = env.save().join("SaveData01.sav");
        assert!(!dest.exists());
        if cancel {
            session.handle_modal_decision(ModalDecision::Cancel);
            assert!(!dest.exists());
        } else {
            fs::write(&incoming, synthetic_valid_save("swapped")).unwrap();
            session.handle_modal_decision(ModalDecision::Confirm);
            let deadline = Instant::now() + Duration::from_secs(5);
            while session.has_pending_save_import() && Instant::now() < deadline {
                session.poll_pending_save_import();
                std::thread::yield_now();
            }
            assert!(!session.has_pending_save_import());
            assert_eq!(fs::read(dest).unwrap(), bytes);
        }
    }
}

#[test]
fn imported_system_survives_suspend_and_immediate_shutdown() {
    for wait in [false, true] {
        let env = Fixture::new("save-settings");
        let Some(opts) = options(&env) else { return };
        let bytes = fs::read(opts.data_root.as_ref().unwrap().join("Save/System.sav")).unwrap();
        let path = env.save().join("System.sav");
        fs::write(&path, &bytes).unwrap();
        let mut session = ShellSession::open(&opts, false).unwrap();
        assert!(ShellSession::open(&opts, false).is_err());
        session.game.vm.vars.set_sys(52, 130);
        assert!(session.game.settings_dirty());
        let zip = env.0.join("import.zip");
        fs::write(
            &zip,
            write_zip_entries(&[("System.sav".into(), bytes.clone())]).unwrap(),
        )
        .unwrap();
        session.begin_save_import_from_path(zip.clone());
        assert!(session
            .overlay
            .modal
            .as_ref()
            .unwrap()
            .body()
            .contains("Save-backup-"));
        session.handle_modal_decision(ModalDecision::Confirm);
        assert!(session.has_pending_save_import());
        session.begin_save_import_from_path(zip);
        assert!(session.overlay.modal.is_none());
        session.on_focus_lost(true);
        session.persist_dirty_settings();
        if wait {
            let deadline = Instant::now() + Duration::from_secs(5);
            while session.has_pending_save_import() && Instant::now() < deadline {
                session.poll_pending_save_import();
                std::thread::yield_now();
            }
            assert!(matches!(
                session.overlay.modal.as_ref().unwrap().kind,
                ModalKind::SaveTransferDone { .. }
            ));
            assert!(!session.game.settings_dirty());
        }
        session.shutdown_clean();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(
            fs::read_dir(&env.0)
                .unwrap()
                .flatten()
                .filter(|f| f.file_name().to_string_lossy().starts_with("Save-backup-"))
                .count(),
            1
        );
        assert!(ShellSession::open(&opts, false).is_ok());
    }
}

#[test]
fn startup_requires_a_verified_rollback_before_reading_the_system_save() {
    let env = Fixture::new("startup-rollback");
    let Some(opts) = options(&env) else { return };
    let backup_name = "Save-backup-20260101-010203";
    let backup = env.0.join(backup_name);
    fs::create_dir(&backup).unwrap();
    let old = fs::read(opts.data_root.as_ref().unwrap().join("Save/System.sav")).unwrap();
    let body = format!(
        "{backup_name}\nSaveData02.sav\nSystem.sav {} {:08x}\n",
        old.len(),
        crc32fast::hash(&old)
    );
    let journal = env.save().join(".imouto-import-v1");
    fs::write(
        &journal,
        format!("{:08x}\n{body}", crc32fast::hash(body.as_bytes())),
    )
    .unwrap();
    let system = env.save().join("System.sav");
    let added = env.save().join("SaveData02.sav");
    fs::write(&system, b"incomplete").unwrap();
    fs::write(&added, b"new slot").unwrap();
    let error = ShellSession::open(&opts, false).err().unwrap();
    assert!(error.contains(backup_name));
    assert!(journal.is_file() && added.is_file());
    assert_eq!(fs::read(&system).unwrap(), b"incomplete");
    fs::write(backup.join("System.sav"), &old).unwrap();
    assert!(ShellSession::open(&opts, true).is_err());
    assert!(journal.is_file());
    let mut session = ShellSession::open(&opts, false).unwrap();
    assert!(!journal.exists() && !added.exists());
    assert_eq!(fs::read(&system).unwrap(), old);
    assert_eq!(fs::read(backup.join("System.sav")).unwrap(), old);
    session.shutdown_clean();
    assert_eq!(fs::read(&system).unwrap(), old);
}
