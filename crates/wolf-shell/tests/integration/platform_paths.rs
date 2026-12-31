use std::fs;
use std::path::{Path, PathBuf};
use wolf_shell::cli::LaunchOptions;
use wolf_shell::platform::paths::{
    PathEnvironment, PathLayout, SaveDirLock, SaveLocation, INSTALL_MARKER,
};

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../work/out")
            .join(format!("m12-paths-{}-{name}", std::process::id()));
        fs::create_dir_all(&root).expect("isolated path fixture");
        Self(root)
    }

    fn env(&self) -> PathEnvironment {
        PathEnvironment {
            exe_dir: self.0.join("中文 路径"),
            cwd: self.0.join("empty cwd"),
            app_data: Some(self.0.join("Roaming")),
            local_app_data: Some(self.0.join("Local")),
            home: Some(self.0.join("home")),
            ..Default::default()
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn data(dir: &Path) {
    fs::create_dir_all(dir.join("BasicData")).unwrap();
    fs::write(dir.join("BasicData/CommonEvent.dat"), b"sentinel").unwrap();
}

#[test]
fn portable_resources_and_saves_follow_executable_even_from_another_data_tree() {
    let root = Fixture::new("portable");
    let mut env = root.env();
    let bundled = env.exe_dir.join("Data");
    data(&bundled);
    data(&root.0.join("other/Data"));
    fs::create_dir(&env.cwd).unwrap();
    for cwd in [env.exe_dir.clone(), env.cwd.clone(), root.0.join("other")] {
        env.cwd = cwd;
        let paths = env
            .resolve(PathLayout::Windows, &LaunchOptions::default())
            .unwrap();
        assert_eq!(paths.data_root, bundled);
        assert_eq!(paths.save_location, SaveLocation::Portable);
        assert_eq!(paths.save_dir, bundled.join("Save"));
        assert_eq!(paths.backup_parent, bundled);
        assert_eq!(
            paths.config_dir,
            root.0.join("Roaming/ImoutoLifeMonochrome")
        );
        assert_eq!(paths.log_dir, paths.config_dir);
        assert_eq!(
            paths.cache_dir,
            root.0.join("Local/ImoutoLifeMonochrome/Cache")
        );
        assert_eq!(paths.temp_dir, paths.cache_dir.join("tmp"));
    }
    assert!(!bundled.join("Save").exists());
}

#[test]
fn explicit_overrides_win_without_silent_fallback() {
    let root = Fixture::new("override");
    let mut env = root.env();
    let mut opts = LaunchOptions::default();
    data(&env.exe_dir.join("Data"));
    data(&env.cwd.join("env"));
    data(&env.cwd.join("cli"));
    env.data_override = Some("env".into());
    let paths = env.resolve(PathLayout::Windows, &opts).unwrap();
    assert_eq!(paths.data_root, env.cwd.join("env"));
    opts.data_root = Some("cli".into());
    opts.save_dir = Some("isolated/Save".into());
    opts.config_dir = Some("settings".into());
    let paths = env.resolve(PathLayout::Windows, &opts).unwrap();
    assert_eq!(paths.data_root, env.cwd.join("cli"));
    assert_eq!(paths.save_location, SaveLocation::Override);
    assert_eq!(paths.save_dir, env.cwd.join("isolated/Save"));
    assert_eq!(paths.config_dir, env.cwd.join("settings"));
    assert_eq!(paths.legacy_config, None);
    opts.data_root = Some("missing".into());
    let error = env.resolve(PathLayout::Windows, &opts).unwrap_err();
    assert!(error.contains("missing") && error.contains("--data-root"));
}

#[test]
fn cwd_fallback_is_only_enabled_for_development() {
    let root = Fixture::new("dev");
    let mut env = root.env();
    data(&env.cwd.join("work/Data"));
    let opts = LaunchOptions::default();
    let error = env.resolve(PathLayout::Windows, &opts).unwrap_err();
    assert!(error.contains("--data-root") && error.contains("CommonEvent.dat"));
    env.development = true;
    assert_eq!(
        env.data_root(PathLayout::Windows, &opts),
        env.cwd.join("work/Data")
    );
    data(&env.cwd.join("Data"));
    assert_eq!(
        env.data_root(PathLayout::Windows, &opts),
        env.cwd.join("Data")
    );
    data(&env.exe_dir.join("Data"));
    assert_eq!(
        env.data_root(PathLayout::Windows, &opts),
        env.exe_dir.join("Data")
    );
}

#[test]
fn windows_marker_moves_writes_to_the_current_user() {
    let root = Fixture::new("nsis");
    let mut env = root.env();
    data(&env.exe_dir.join("Data"));
    fs::write(env.exe_dir.join(INSTALL_MARKER), b"").unwrap();
    let opts = LaunchOptions::default();
    let paths = env.resolve(PathLayout::Windows, &opts).unwrap();
    assert_eq!(
        paths.save_dir,
        root.0.join("Local/ImoutoLifeMonochrome/Save")
    );
    assert_eq!(paths.save_location, SaveLocation::User);
    assert_eq!(
        paths.backup_parent,
        root.0.join("Local/ImoutoLifeMonochrome")
    );
    assert_eq!(
        paths.legacy_config,
        Some(
            root.0
                .join("Roaming/Godot/app_userdata/妹！生活 ～单色～/frontend.cfg")
        )
    );
    env.local_app_data = None;
    assert!(env
        .resolve(PathLayout::Windows, &opts)
        .unwrap_err()
        .contains("--save-dir"));
}

#[test]
fn mac_bundle_and_xdg_keep_writes_out_of_resources() {
    let root = Fixture::new("desktop");
    let mut env = root.env();
    let opts = LaunchOptions::default();
    env.exe_dir = root.0.join("Example.app/Contents/MacOS");
    let bundle = root.0.join("Example.app/Contents/Resources/Data");
    data(&bundle);
    let paths = env.resolve(PathLayout::Macos, &opts).unwrap();
    assert_eq!(paths.data_root, bundle);
    assert_eq!(
        paths.save_dir,
        root.0
            .join("home/Library/Application Support/ImoutoLifeMonochrome/Save")
    );
    assert_eq!(paths.config_dir, paths.backup_parent);
    env.exe_dir = root.0.join("usr/bin");
    let shared = root.0.join("usr/share/ImoutoLifeMonochrome/Data");
    data(&shared);
    let paths = env.resolve(PathLayout::Xdg, &opts).unwrap();
    assert_eq!(paths.data_root, shared);
    assert_eq!(
        paths.save_dir,
        root.0.join("home/.local/share/ImoutoLifeMonochrome/Save")
    );
    assert_eq!(
        paths.config_dir,
        root.0.join("home/.config/ImoutoLifeMonochrome")
    );
    env.xdg_data = Some(root.0.join("local"));
    env.xdg_config = Some(root.0.join("prefs"));
    env.xdg_cache = Some(root.0.join("cache"));
    let paths = env.resolve(PathLayout::Xdg, &opts).unwrap();
    assert_eq!(
        paths.save_dir,
        root.0.join("local/ImoutoLifeMonochrome/Save")
    );
    assert_eq!(paths.config_dir, root.0.join("prefs/ImoutoLifeMonochrome"));
    assert_eq!(paths.cache_dir, root.0.join("cache/ImoutoLifeMonochrome"));
    assert_eq!(
        paths.legacy_config,
        Some(
            root.0
                .join("local/godot/app_userdata/妹！生活 ～单色～/frontend.cfg")
        )
    );
}

#[test]
fn mobile_hosts_keep_their_shared_save_and_private_config_roots() {
    use wolf_shell::android_entry::android_launch_options;
    use wolf_shell::android_staging::AndroidUserPaths;
    use wolf_shell::ios_entry::build_ios_launch_options;

    let root = Fixture::new("mobile");
    let env = root.env();
    let home = env.home.as_ref().unwrap();
    let data_root = root.0.join("Example.app/Data");
    data(&data_root);
    let opts = build_ios_launch_options(data_root, home);
    let paths = env.resolve(PathLayout::Ios, &opts).unwrap();
    assert_eq!(paths.save_dir, home.join("Documents/Save"));
    assert_eq!(
        paths.config_dir,
        home.join("Library/Application Support/ImoutoLife")
    );
    assert_eq!(
        paths.legacy_config,
        Some(home.join("Documents/frontend.cfg"))
    );
    assert_eq!(paths.save_location, SaveLocation::Sandbox);

    let android = AndroidUserPaths::from_files_dir(home.join("files"));
    data(&android.data_dir);
    let opts = android_launch_options(&android);
    let paths = env.resolve(PathLayout::Android, &opts).unwrap();
    assert_eq!(paths.save_dir, home.join("files/Save"));
    assert_eq!(paths.config_dir, home.join("files"));
    assert_eq!(paths.cache_dir, home.join("cache"));
    assert_eq!(paths.temp_dir, home.join("files"));
    assert_eq!(paths.legacy_config, None);
}

#[test]
fn save_directory_lock_rejects_second_writer_and_releases_on_drop() {
    let root = Fixture::new("lock");
    let save = root.0.join("Save");
    let first = SaveDirLock::acquire(&save).unwrap();
    let error = SaveDirLock::acquire(&save).unwrap_err();
    assert!(error.contains("另一个游戏实例"));
    drop(first);
    let second = SaveDirLock::acquire(&save).unwrap();
    drop(second);
    assert!(save.join(".imouto-instance.lock").is_file());
}

#[cfg(windows)]
#[test]
fn windows_session_uses_its_own_package_and_migrates_before_loading() {
    use std::{env, process::Command};
    use wolf_shell::{config::FrontendConfig, session::ShellSession};

    const MODE: &str = "WOLF_M12_PATH_TEST_MODE";
    if let Ok(mode) = env::var(MODE) {
        let exe_dir = env::current_exe().unwrap().parent().unwrap().to_owned();
        let data = exe_dir.join("Data");
        let mut opts = LaunchOptions {
            no_audio: true,
            ..Default::default()
        };
        if mode == "unwritable" {
            let err = ShellSession::open(&opts, false).err().unwrap();
            assert!(err.contains("--save-dir") && err.contains("Save"));
            return;
        }
        let local = exe_dir.join("Local/ImoutoLifeMonochrome/Save");
        let save = match mode.as_str() {
            "installed" => local,
            "override" => {
                let path = exe_dir.join("custom/Save");
                opts.save_dir = Some(path.clone());
                opts.data_root = Some(data.clone());
                path
            }
            _ => data.join("Save"),
        };
        let mut session = ShellSession::open(&opts, false).unwrap();
        assert_eq!(session.data_root, data);
        assert_eq!(session.save_dir, save);
        let config = exe_dir.join("Roaming/ImoutoLifeMonochrome/frontend.cfg");
        let migrated = FrontendConfig::load(&config).unwrap();
        assert!(migrated.migrated_from_godot && migrated.show_fps_title);
        if mode == "installed" {
            assert_eq!(
                fs::read(save.join("SaveData01.sav")).unwrap(),
                fs::read(data.join("Save/SaveData01.sav")).unwrap()
            );
            assert!(save.join(".imouto-save-migration-v1").is_file());
        }
        session.game.prime_engine();
        session.game.save_to(&save.join("SaveData01.sav")).unwrap();
        session.shutdown_clean();
        assert!(save.join("SaveData01.sav").is_file());
        return;
    }

    let Some(root) = env::var_os("WOLF_DATA_ROOT").map(PathBuf::from) else {
        eprintln!("skipping: no data");
        return;
    };
    if !root.join("Save/System.sav").is_file() {
        eprintln!("skipping: no retail template");
        return;
    }
    let fixture = Fixture::new("child");
    let package = fixture.0.join("中文 路径");
    let save = package.join("Data/Save");
    let empty = fixture.0.join("empty");
    let other = fixture.0.join("other");
    fs::create_dir_all(&empty).unwrap();
    fs::create_dir_all(&save).unwrap();
    data(&other.join("Data"));
    for sub in ["BasicData", "MapData"] {
        let dest = package.join("Data").join(sub);
        fs::create_dir_all(&dest).unwrap();
        for file in fs::read_dir(root.join(sub)).unwrap().flatten() {
            if file.path().is_file() {
                fs::copy(file.path(), dest.join(file.file_name())).unwrap();
            }
        }
    }
    let system = save.join("System.sav");
    fs::copy(root.join("Save/System.sav"), &system).unwrap();
    let exe = package.join("path-test.exe");
    fs::copy(env::current_exe().unwrap(), &exe).unwrap();
    let legacy = package.join("Roaming/Godot/app_userdata/妹！生活 ～单色～/frontend.cfg");
    FrontendConfig {
        show_fps_title: true,
        ..Default::default()
    }
    .save_atomic(&legacy)
    .unwrap();
    let launch = |cwd: &Path, mode: &str| {
        let mut child = Command::new(&exe);
        child
            .current_dir(cwd)
            .env(MODE, mode)
            .env(
                "LOCALAPPDATA",
                std::path::absolute(package.join("Local")).unwrap(),
            )
            .env(
                "APPDATA",
                std::path::absolute(package.join("Roaming")).unwrap(),
            )
            .env_remove("WOLF_DATA_ROOT")
            .args([
                "--exact",
                "platform_paths::windows_session_uses_its_own_package_and_migrates_before_loading",
            ]);
        if mode == "override" {
            child.env("WOLF_DATA_ROOT", other.join("Data"));
        }
        assert!(child.status().unwrap().success(), "mode={mode}");
    };
    fs::create_dir_all(package.join("Local")).unwrap();
    for cwd in [&package, &empty, &other] {
        launch(cwd, "portable");
    }
    launch(&empty, "override");
    let lock = save.join(".imouto-instance.lock");
    let original = fs::metadata(&lock).unwrap().permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&lock, readonly.clone()).unwrap();
    launch(&other, "unwritable");
    fs::write(package.join(INSTALL_MARKER), b"").unwrap();
    fs::set_permissions(&system, readonly).unwrap();
    let old_slot = fs::read(save.join("SaveData01.sav")).unwrap();
    launch(&other, "installed");
    fs::set_permissions(&system, original.clone()).unwrap();
    fs::set_permissions(&lock, original).unwrap();
    assert_eq!(old_slot, fs::read(save.join("SaveData01.sav")).unwrap());
    assert!(legacy.is_file());
    assert!(!other.join("Data/Save").exists());
}
