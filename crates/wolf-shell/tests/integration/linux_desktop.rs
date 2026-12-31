use std::fs;
use std::path::{Path, PathBuf};

use wolf_shell::cli::LaunchOptions;
use wolf_shell::platform::paths::{PathEnvironment, PathLayout, SaveDirLock, SaveLocation};

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../work/out")
            .join(format!("{name}-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn environment(root: &Fixture) -> PathEnvironment {
    PathEnvironment {
        exe_dir: root.0.join("安装目录/单色 生活"),
        cwd: root.0.join("其他 工作目录"),
        home: Some(root.0.join("用户 目录")),
        ..Default::default()
    }
}

fn data(root: &std::path::Path) {
    fs::create_dir_all(root.join("BasicData")).unwrap();
    fs::write(root.join("BasicData/CommonEvent.dat"), b"fixture").unwrap();
}

#[test]
fn portable_and_appdir_launches_keep_resources_fixed_across_working_directories() {
    let root = Fixture::new("linux-cwd");
    let mut env = environment(&root);
    let bundled = env.exe_dir.join("Data");
    data(&bundled);
    data(&env.cwd.join("Data"));
    let opts = LaunchOptions::default();
    let expected = env.resolve(PathLayout::Xdg, &opts).unwrap();
    for cwd in [env.exe_dir.clone(), env.cwd.clone(), root.0.clone()] {
        env.cwd = cwd;
        let paths = env.resolve(PathLayout::Xdg, &opts).unwrap();
        assert_eq!(paths, expected);
        assert_eq!(paths.data_root, bundled);
        assert_eq!(paths.save_location, SaveLocation::User);
        assert!(!paths.save_dir.starts_with(&env.exe_dir));
        assert!(!paths.config_dir.starts_with(&env.exe_dir));
        assert!(!paths.cache_dir.starts_with(&env.exe_dir));
    }
    assert!(!bundled.join("Save").exists());
}

#[test]
fn xdg_overrides_separate_save_config_cache_and_recovery_materials() {
    let root = Fixture::new("linux-xdg");
    let mut env = environment(&root);
    data(&env.exe_dir.join("Data"));
    env.xdg_data = Some(root.0.join("XDG 用户数据"));
    env.xdg_config = Some(root.0.join("XDG 设置"));
    env.xdg_cache = Some(root.0.join("XDG 缓存"));
    let paths = env
        .resolve(PathLayout::Xdg, &LaunchOptions::default())
        .unwrap();
    assert_eq!(
        paths.save_dir,
        env.xdg_data
            .as_ref()
            .unwrap()
            .join("ImoutoLifeMonochrome/Save")
    );
    assert_eq!(paths.backup_parent, paths.save_dir.parent().unwrap());
    assert_eq!(
        paths.config_dir,
        env.xdg_config
            .as_ref()
            .unwrap()
            .join("ImoutoLifeMonochrome")
    );
    assert_eq!(paths.log_dir, paths.config_dir);
    assert_eq!(
        paths.cache_dir,
        env.xdg_cache.as_ref().unwrap().join("ImoutoLifeMonochrome")
    );
    assert_eq!(paths.temp_dir, paths.cache_dir.join("tmp"));
    let lease = SaveDirLock::acquire(&paths.save_dir).unwrap();
    assert!(SaveDirLock::acquire(&paths.save_dir).is_err());
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(paths.config_dir.join("frontend.cfg"), b"settings").unwrap();
    assert!(!env.exe_dir.join("frontend.cfg").exists());
    assert!(!env.exe_dir.join("Data/Save").exists());
    drop(lease);
    assert!(SaveDirLock::acquire(&paths.save_dir).is_ok());
}

#[test]
fn shared_install_layout_reads_usr_share_and_writes_only_under_home() {
    let root = Fixture::new("linux-shared");
    let mut env = environment(&root);
    env.exe_dir = root.0.join("AppDir/usr/bin");
    let bundled = root.0.join("AppDir/usr/share/ImoutoLifeMonochrome/Data");
    data(&bundled);
    let paths = env
        .resolve(PathLayout::Xdg, &LaunchOptions::default())
        .unwrap();
    let home = env.home.as_ref().unwrap();
    assert_eq!(paths.data_root, bundled);
    assert_eq!(
        paths.save_dir,
        home.join(".local/share/ImoutoLifeMonochrome/Save")
    );
    assert_eq!(paths.config_dir, home.join(".config/ImoutoLifeMonochrome"));
    assert_eq!(paths.cache_dir, home.join(".cache/ImoutoLifeMonochrome"));
    assert!(!bundled.join("Save").exists());
}

#[test]
fn missing_home_requires_explicit_writable_paths_without_package_fallback() {
    let root = Fixture::new("linux-missing-home");
    let mut env = environment(&root);
    env.home = None;
    data(&env.exe_dir.join("Data"));
    let mut opts = LaunchOptions::default();
    assert!(env
        .resolve(PathLayout::Xdg, &opts)
        .unwrap_err()
        .contains("--save-dir"));
    opts.save_dir = Some("隔离用户/Save".into());
    opts.config_dir = Some("隔离设置".into());
    let paths = env.resolve(PathLayout::Xdg, &opts).unwrap();
    assert_eq!(paths.save_location, SaveLocation::Override);
    assert_eq!(paths.save_dir, env.cwd.join("隔离用户/Save"));
    assert_eq!(paths.config_dir, env.cwd.join("隔离设置"));
    assert_eq!(paths.cache_dir, paths.config_dir.join("Cache"));
    assert!(!env.exe_dir.join("Data/Save").exists());
}
