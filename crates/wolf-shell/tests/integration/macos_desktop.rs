use crate::m12;

use std::fs;
use std::path::Path;

use m12::{save_fixture::synthetic_valid_save, Fixture};
use winit::keyboard::{Key, KeyCode, ModifiersState};
use wolf_format::commonevent::CommonEventData;
use wolf_save::SaveFile;
use wolf_shell::app::{finish_macos_exit, handle_macos_key_press, AppExitError};
use wolf_shell::cli::{EntryMode, LaunchOptions};
use wolf_shell::config::{FrontendConfig, CONFIG_FILENAME};
use wolf_shell::flight_recorder::FLIGHT_LOG_FILENAME;
use wolf_shell::input::{keycode_to_raw_wolf_code, keycode_to_wolf_bit};
use wolf_shell::lifecycle::ExitReason;
use wolf_shell::platform::macos::{command_for_press, DesktopCommand, MacosPlatform};
use wolf_shell::platform::paths::{PathEnvironment, RuntimePaths, SaveDirLock, SaveLocation};
use wolf_shell::platform::PlatformServices;
use wolf_shell::session::ShellSession;
use wolf_shell::ui_state::{ModalKind, ModalState, OverlayState, BG_RESUME_FILENAME};

fn bundle(root: &Path) -> PathEnvironment {
    let contents = root.join("应用程序/单色 生活.app/Contents");
    let env = PathEnvironment {
        exe_dir: contents.join("MacOS"),
        cwd: root.join("其他 工作目录"),
        home: Some(root.join("用户/小明")),
        ..Default::default()
    };
    let basic = contents.join("Resources/Data/BasicData");
    fs::create_dir_all(&basic).unwrap();
    fs::write(basic.join("CommonEvent.dat"), b"bundle").unwrap();
    fs::create_dir_all(env.cwd.join("Data")).unwrap();
    fs::write(env.cwd.join("Data/CommonEvent.dat"), b"unrelated").unwrap();
    env
}

#[test]
fn finder_and_terminal_launches_use_the_same_bundle_and_user_directories() {
    let root = Fixture::new("macos-bundle");
    let mut env = bundle(&root.0);
    let resolve = |env: &PathEnvironment| {
        env.resolve(MacosPlatform::PATH_LAYOUT, &LaunchOptions::default())
            .unwrap()
    };
    let paths = resolve(&env);
    let library = root.0.join("用户/小明/Library");
    let support = library.join("Application Support/ImoutoLifeMonochrome");
    assert_eq!(
        paths.data_root,
        root.0
            .join("应用程序/单色 生活.app/Contents/Resources/Data")
    );
    assert_eq!(paths.save_location, SaveLocation::User);
    assert_eq!(paths.save_dir, support.join("Save"));
    assert_eq!(paths.backup_parent, support);
    assert_eq!(paths.config_dir, support);
    assert_eq!(paths.log_dir, support);
    assert_eq!(paths.cache_dir, library.join("Caches/ImoutoLifeMonochrome"));
    assert_eq!(paths.temp_dir, paths.cache_dir.join("tmp"));
    env.cwd = env.exe_dir.clone();
    assert_eq!(resolve(&env), paths);
    env.cwd = root.0.clone();
    assert_eq!(resolve(&env), paths);
    assert!(!paths.data_root.join("Save").exists());
}

#[test]
fn missing_home_requires_an_explicit_save_location_and_honors_overrides() {
    let root = Fixture::new("macos-overrides");
    let mut env = bundle(&root.0);
    env.home = None;
    let layout = MacosPlatform::PATH_LAYOUT;
    let mut opts = LaunchOptions::default();
    assert!(env
        .resolve(layout, &opts)
        .unwrap_err()
        .contains("--save-dir"));
    opts.save_dir = Some(root.save());
    let paths = env.resolve(layout, &opts).unwrap();
    assert_eq!(paths.save_location, SaveLocation::Override);
    assert_eq!(paths.save_dir, root.save());
    assert_eq!(paths.config_dir, root.save());
    assert_eq!(paths.legacy_config, None);
    opts.data_root = Some("Data".into());
    opts.config_dir = Some("配置".into());
    let paths = env.resolve(layout, &opts).unwrap();
    assert_eq!(paths.data_root, env.cwd.join("Data"));
    assert_eq!(paths.config_dir, env.cwd.join("配置"));
    assert_eq!(paths.log_dir, paths.config_dir);
    assert_eq!(paths.cache_dir, paths.config_dir.join("Cache"));
    assert_eq!(paths.save_dir, root.save());
}

#[test]
fn only_command_alone_claims_the_shortcuts_and_repeats_stay_consumed() {
    let overlay = OverlayState::new();
    let cmd = ModifiersState::SUPER;
    for (key, action) in [
        (",", DesktopCommand::OpenSettings),
        ("q", DesktopCommand::Quit),
        ("Q", DesktopCommand::Quit),
    ] {
        let key = Key::Character(key.into());
        assert_eq!(command_for_press(&key, cmd, false, &overlay), Some(action));
        assert_eq!(
            command_for_press(&key, cmd, true, &overlay),
            Some(DesktopCommand::Consume)
        );
        for mods in [
            ModifiersState::empty(),
            ModifiersState::CONTROL,
            ModifiersState::ALT,
            cmd | ModifiersState::SHIFT,
            cmd | ModifiersState::ALT,
            cmd | ModifiersState::CONTROL,
        ] {
            assert_eq!(command_for_press(&key, mods, false, &overlay), None);
        }
    }
    assert_eq!(
        command_for_press(&Key::Character("a".into()), cmd, false, &overlay),
        None
    );
}

#[test]
fn settings_respect_modal_priority_and_never_toggle_closed() {
    let mut overlay = OverlayState::new();
    let press = |key: &str, overlay: &OverlayState| {
        command_for_press(
            &Key::Character(key.into()),
            ModifiersState::SUPER,
            false,
            overlay,
        )
    };
    overlay.backlog.open_with(&[]);
    assert_eq!(press(",", &overlay), Some(DesktopCommand::OpenSettings));
    overlay.backlog.close();
    overlay.quick_settings.open();
    assert_eq!(press(",", &overlay), Some(DesktopCommand::Consume));
    overlay.quick_settings.close();
    overlay.modal = Some(ModalState::new(ModalKind::ConfirmDeleteSave { slot: 1 }));
    assert_eq!(press(",", &overlay), Some(DesktopCommand::Consume));
    assert_eq!(press("q", &overlay), Some(DesktopCommand::Quit));
}

fn open_session(paths: &RuntimePaths) -> ShellSession {
    use CommonEventData as Ce;
    let mut bytes = Ce::MAGIC.to_vec();
    bytes.push(0x55);
    bytes.extend(Ce::MAGIC_TYPE);
    bytes.push(0xc9);
    bytes.extend(1u32.to_le_bytes());
    bytes.push(Ce::EVENT_START);
    bytes.extend(wolf_game::TITLE_EVENT.to_le_bytes());
    bytes.extend([0; 11 + 4 + 4]);
    bytes.extend(Ce::UNKNOWN_4);
    bytes.extend([0; 4]);
    bytes.push(Ce::SEP_1);
    bytes.extend([0; 5 * 4]);
    bytes.push(Ce::SEP_2);
    bytes.extend([0; 4 + 4 * Ce::SELF_VARIABLE_SLOTS]);
    bytes.push(Ce::SEP_3);
    bytes.extend(Ce::UNKNOWN_4);
    bytes.push(Ce::SEP_4);
    bytes.extend([0; 8]);
    bytes.extend([Ce::SEP_4, Ce::FOOTER]);
    fs::write(paths.data_root.join("BasicData/CommonEvent.dat"), bytes).unwrap();
    let opts = LaunchOptions {
        data_root: Some(paths.data_root.clone()),
        save_dir: Some(paths.save_dir.clone()),
        config_dir: Some(paths.config_dir.clone()),
        entry: EntryMode::Menu,
        no_audio: true,
        ..Default::default()
    };
    ShellSession::open(&opts, false).unwrap()
}

#[test]
fn commands_preempt_rebound_confirm_and_preserve_settings_selection() {
    let root = Fixture::new("macos-keys");
    let paths = bundle(&root.0)
        .resolve(MacosPlatform::PATH_LAYOUT, &LaunchOptions::default())
        .unwrap();
    let mut session = open_session(&paths);
    let mut exits = 0;
    let mut press = |session: &mut ShellSession, key: &str, repeat| {
        handle_macos_key_press(
            session,
            &Key::Character(key.into()),
            ModifiersState::SUPER,
            repeat,
            || exits += 1,
        )
    };
    let bind_confirm = |session: &mut ShellSession, code| {
        let raw = keycode_to_raw_wolf_code(code).unwrap();
        session.game.vm.vars.set_sys(52, raw);
        let bindings = session.game.live_settings().key_config;
        session.input.set_key_config(bindings);
        assert_ne!(keycode_to_wolf_bit(code, &bindings) & wolf_game::key::OK, 0);
    };
    bind_confirm(&mut session, KeyCode::Comma);
    session.open_backlog();
    assert!(press(&mut session, ",", false));
    assert!(session.overlay.quick_settings.open);
    assert!(!session.overlay.backlog.open);
    session.overlay.quick_settings.move_cursor(1);
    let settings = session.overlay.quick_settings.clone();
    assert!(press(&mut session, ",", true));
    assert!(press(&mut session, ",", false));
    assert_eq!(session.overlay.quick_settings, settings);

    session.overlay.quick_settings.close();
    session.overlay.modal = Some(ModalState::new(ModalKind::ConfirmDeleteSave { slot: 1 }));
    let modal = session.overlay.modal.clone();
    assert!(press(&mut session, ",", false));
    assert!(!session.overlay.quick_settings.open);
    bind_confirm(&mut session, KeyCode::KeyQ);
    assert!(press(&mut session, "q", true));
    assert!(press(&mut session, "q", false));
    assert_eq!(exits, 1);
    assert_eq!(session.overlay.modal, modal);
    let frame = session.input.consume_logic_frame_input();
    assert!(frame.raw_keys.is_empty());
    assert_eq!(frame.key_bits, 0);
    finish_macos_exit(&mut session, &mut None, None);
}

#[test]
fn native_exit_persists_dirty_settings_and_releases_the_save_lock_once() {
    let root = Fixture::new("macos-quit");
    let paths = bundle(&root.0)
        .resolve(MacosPlatform::PATH_LAYOUT, &LaunchOptions::default())
        .unwrap();
    let mut template = SaveFile::parse(&synthetic_valid_save("macos")).unwrap();
    // Keyboard bindings and volume words require save versions >= 101 and >= 106.
    template.file_version = 106;
    let original = template.to_bytes_rebuilt().unwrap();
    let bundled_save = paths.data_root.join("Save/System.sav");
    fs::create_dir_all(bundled_save.parent().unwrap()).unwrap();
    fs::write(&bundled_save, &original).unwrap();
    let mut session = open_session(&paths);
    assert!(SaveDirLock::acquire(&paths.save_dir).is_err());
    let bg = paths.save_dir.join(BG_RESUME_FILENAME);
    fs::write(&bg, b"temporary").unwrap();
    session.config.show_fps_title = true;
    session.game.vm.vars.set_sys(52, 151);
    session.game.vm.vars.set_sys(100, 73);
    assert!(session.game.settings_dirty());
    finish_macos_exit(&mut session, &mut None, None);
    assert!(session.is_shutdown());
    assert!(!bg.exists());
    let _lease = SaveDirLock::acquire(&paths.save_dir).unwrap();
    let config = FrontendConfig::load(&paths.config_dir.join(CONFIG_FILENAME)).unwrap();
    assert!(config.show_fps_title);
    let save = SaveFile::parse(&fs::read(paths.save_dir.join("System.sav")).unwrap()).unwrap();
    assert!(save.checksum_ok());
    assert_eq!(save.part2.vars64_69[0], 151);
    assert_eq!(save.part2.vars72_74[0], 73);
    assert_eq!(fs::read(bundled_save).unwrap(), original);
    finish_macos_exit(&mut session, &mut None, None);
    session.shutdown_clean();
    let log = fs::read_to_string(paths.log_dir.join(FLIGHT_LOG_FILENAME)).unwrap();
    assert_eq!(log.matches("shutdown reason=quit_requested").count(), 1);
    assert_eq!(log.matches("[clean_exit]").count(), 1);
}

#[test]
fn exiting_after_a_renderer_error_keeps_the_original_shutdown_reason() {
    let root = Fixture::new("macos-init-error");
    let paths = bundle(&root.0)
        .resolve(MacosPlatform::PATH_LAYOUT, &LaunchOptions::default())
        .unwrap();
    let mut session = open_session(&paths);
    let error = AppExitError::new(ExitReason::RendererInitError, "synthetic");
    finish_macos_exit(&mut session, &mut None, Some(&error));
    finish_macos_exit(&mut session, &mut None, None);
    let log = fs::read_to_string(paths.log_dir.join(FLIGHT_LOG_FILENAME)).unwrap();
    assert!(log.contains("shutdown reason=renderer_init_error"));
    assert_eq!(log.matches("shutdown reason=").count(), 1);
}
