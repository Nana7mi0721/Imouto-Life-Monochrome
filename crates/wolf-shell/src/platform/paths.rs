//! Runtime paths are resolved before any save, configuration or log writes.

use crate::save_transfer::{self, write_bytes_atomic};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use super::{
    harmony, linux, macos, windows, CurrentPlatform, PlatformServices, APP_CONFIG_DIR_NAME,
};
use crate::cli::LaunchOptions;
use crate::config::CONFIG_FILENAME;
use crate::ios_entry;

pub const INSTALL_MARKER: &str = ".imouto-installed";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathLayout {
    Windows,
    Macos,
    Xdg,
    Android,
    Ios,
    Harmony,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveLocation {
    Portable,
    User,
    Sandbox,
    Override,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimePaths {
    pub data_root: PathBuf,
    pub save_dir: PathBuf,
    pub save_location: SaveLocation,
    pub backup_parent: PathBuf,
    pub config_dir: PathBuf,
    pub log_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub temp_dir: PathBuf,
    pub legacy_config: Option<PathBuf>,
}

/// Outcome of the one-time migration from a package-local desktop save folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SaveMigration {
    None,
    Migrated { source: PathBuf, files: usize },
    Conflict { source: PathBuf, target: PathBuf },
}

/// The lock file must keep its directory entry even after close. Unlinking it
/// lets another process lock a different inode while a writer still owns this one.
#[derive(Debug)]
pub struct SaveDirLock {
    _file: File,
}

impl SaveDirLock {
    pub fn acquire(save_dir: &Path) -> Result<Self, String> {
        let blocked = || {
            format!(
                "存档目录正在被另一个游戏实例使用：{}。请关闭另一实例后重试。",
                save_dir.display()
            )
        };
        let io_error = |err| {
            format!(
                "无法锁定存档目录 {}，请确认位置可写或用 --save-dir 指定其他目录：{err}",
                save_dir.display()
            )
        };
        fs::create_dir_all(save_dir).map_err(io_error)?;
        let path = save_dir.join(".imouto-instance.lock");
        if path.is_symlink() {
            return Err(format!("存档锁文件不能是链接：{}", path.display()));
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut opts, 0);
        let file = opts.open(path).map_err(|err| {
            #[cfg(windows)]
            if err.raw_os_error() == Some(32) {
                return blocked();
            }
            io_error(err)
        })?;
        #[cfg(unix)]
        rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive).map_err(
            |err| {
                if err == rustix::io::Errno::WOULDBLOCK {
                    blocked()
                } else {
                    io_error(err.into())
                }
            },
        )?;
        Ok(Self { _file: file })
    }
}

#[must_use]
pub fn backup_parent(save_dir: &Path) -> &Path {
    match save_dir.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
        Some(parent) => parent,
        None => save_dir,
    }
}

#[derive(Clone, Debug, Default)]
pub struct PathEnvironment {
    pub exe_dir: PathBuf,
    pub cwd: PathBuf,
    pub development: bool,
    pub data_override: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub app_data: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub xdg_data: Option<PathBuf>,
    pub xdg_config: Option<PathBuf>,
    pub xdg_cache: Option<PathBuf>,
    pub harmony_sandbox: Option<harmony::HarmonySandbox>,
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

const MIGRATION_MARKER: &str = ".imouto-save-migration-v1";
const MIGRATION_PENDING: &str = ".imouto-migration-pending";
// A v1 record for the stock template alone must not suppress a later upgrade.
const TEMPLATE_ONLY_V1: &[u8] = b"System.sav 155615 0c5ac986\n";

/// The caller holds the destination lease until startup finishes. A pending
/// inventory may only be resumed with the same source and identical copied files.
pub fn migrate_legacy_saves(
    data_root: &Path,
    save_dir: &Path,
    save_location: SaveLocation,
) -> Result<SaveMigration, String> {
    migrate_with_writer(data_root, save_dir, save_location, write_bytes_atomic)
}

fn migrate_with_writer(
    data_root: &Path,
    save_dir: &Path,
    save_location: SaveLocation,
    mut copy_save: impl FnMut(&Path, &[u8]) -> Result<(), String>,
) -> Result<SaveMigration, String> {
    if save_location != SaveLocation::User {
        return Ok(SaveMigration::None);
    }
    let source = data_root.join("Save");
    let marker = save_dir.join(MIGRATION_MARKER);
    let pending = save_dir.join(MIGRATION_PENDING);
    let interrupted = pending.try_exists().map_err(|e| e.to_string())?;
    let template_marker = marker.is_file();
    if template_marker {
        if interrupted {
            return Err(format!(
                "同时发现已完成和中断的迁移记录，请先备份并核对 {}。",
                save_dir.display()
            ));
        }
        let size = fs::metadata(&marker).map_err(|e| e.to_string())?.len();
        if size != TEMPLATE_ONLY_V1.len() as u64
            || fs::read(&marker).map_err(|e| e.to_string())? != TEMPLATE_ONLY_V1
        {
            return Ok(SaveMigration::None);
        }
    }
    if source == save_dir || !source.try_exists().map_err(|e| e.to_string())? {
        return if interrupted {
            Err(format!(
                "迁移中断，找不到旧存档目录 {}，请还原后重试。",
                source.display()
            ))
        } else {
            Ok(SaveMigration::None)
        };
    }
    if source
        .join(MIGRATION_PENDING)
        .try_exists()
        .map_err(|e| e.to_string())?
    {
        return Err(format!(
            "旧目录 {} 有未完成的迁移，请先备份并核对存档。",
            source.display()
        ));
    }
    if save_transfer::recovery_pending(&source)? {
        return Err(format!(
            "旧目录 {} 有未完成的导入，请先用 --save-dir 打开该目录恢复。",
            source.display()
        ));
    }
    let entries = save_transfer::save_inventory(&source)?;
    if entries.is_empty() && !interrupted {
        return Ok(SaveMigration::None);
    }
    let plan = entries
        .iter()
        .map(|entry| entry.record())
        .collect::<String>();
    if interrupted && fs::read(&pending).map_err(|e| e.to_string())? != plan.as_bytes() {
        return Err(format!(
            "迁移中断后旧存档内容发生变化，请核对 {} 和 {}。",
            source.display(),
            save_dir.display()
        ));
    }

    let template_only = matches!(entries.as_slice(), [entry] if entry.is_retail_system());
    if template_only && !interrupted && save_dir.join(&entries[0].name).is_file() {
        return Ok(SaveMigration::None);
    }
    let mut expected: Vec<_> = entries.iter().map(|e| e.canonical()).collect();
    let current = save_transfer::save_inventory(save_dir)?;
    if template_only && !interrupted && !current.is_empty() {
        return Ok(SaveMigration::None);
    }
    // A slot-only source must keep the destination's pristine system template.
    let seed = current
        .iter()
        .find(|e| e.is_retail_system() && e.disk_name == e.name);
    if let Some(seed) = seed {
        if !expected.iter().any(|e| e.name == seed.name) {
            expected.insert(0, seed.clone());
        }
    }
    let only_seed = current.len() == 1 && seed.is_some();
    let conflict = || SaveMigration::Conflict {
        source: source.clone(),
        target: save_dir.to_owned(),
    };
    if !only_seed
        && (current.iter().any(|old| !expected.contains(old))
            || (!interrupted && !current.is_empty() && current != expected))
    {
        if interrupted {
            return Err(format!(
                "迁移中断后目标存档发生变化，请核对 {}，不会覆盖已有进度。",
                save_dir.display()
            ));
        }
        return Ok(conflict());
    }
    for entry in &entries {
        let bytes = entry.read_verified(&source)?;
        let quality = save_transfer::check_import(&bytes, &entry.name, Some(&entry.name))?;
        if quality.checksum_warning {
            return Err(format!(
                "{} 校验和异常，未自动迁移。请备份旧目录并手动确认导入。",
                entry.name
            ));
        }
        let target = entry.canonical();
        if current.contains(&target) && target.read_verified(save_dir)? != bytes {
            return Ok(conflict());
        }
    }
    fs::create_dir_all(save_dir).map_err(|e| e.to_string())?;
    // A single atomic seed write needs no migration journal or completion marker.
    if !interrupted && !template_only {
        // Retire only a verified seed record before starting a resumable migration.
        if template_marker {
            fs::remove_file(&marker).map_err(|e| e.to_string())?;
        }
        write_bytes_atomic(&pending, plan.as_bytes())?;
    }
    let mut copied = 0;
    for entry in &entries {
        if current.contains(&entry.canonical()) {
            continue;
        }
        let bytes = entry.read_verified(&source)?;
        let dest = save_dir.join(&entry.name);
        if let Some(seed) = seed.filter(|s| only_seed && s.name == entry.name) {
            seed.read_verified(save_dir)?;
        } else if dest.try_exists().map_err(|e| e.to_string())? {
            return Err(format!("迁移目标已存在，请核对 {}", dest.display()));
        }
        copy_save(&dest, &bytes)
            .map_err(|err| format!("迁移未完成，旧存档仍保留在 {}：{err}", source.display()))?;
        if entry.canonical().read_verified(save_dir)? != bytes {
            return Err(format!("迁移校验失败，请保留旧目录 {}", source.display()));
        }
        copied += 1;
    }
    if save_transfer::save_inventory(&source)? != entries
        || save_transfer::save_inventory(save_dir)? != expected
    {
        return Err("迁移期间存档发生变化，请核对旧目录与新目录。".into());
    }
    if template_only {
        if interrupted {
            fs::remove_file(&pending).map_err(|e| e.to_string())?;
        }
        return Ok(SaveMigration::None);
    }
    fs::rename(&pending, &marker)
        .map_err(|e| format!("无法记录存档迁移状态 {}：{e}", marker.display()))?;
    crate::config::sync_parent_dir_best_effort(&marker);
    Ok(SaveMigration::Migrated {
        source,
        files: copied,
    })
}

impl RuntimePaths {
    pub(crate) fn prepare_for_play(&mut self) -> Result<SaveDirLock, String> {
        let mut lease = SaveDirLock::acquire(&self.save_dir)?;
        save_transfer::recover_pending_import(&self.save_dir)?;
        match migrate_legacy_saves(&self.data_root, &self.save_dir, self.save_location)? {
            SaveMigration::None => {}
            SaveMigration::Migrated { files, .. } => {
                eprintln!("[wolf-shell] 已校验迁移 {files} 个存档，旧目录已保留。")
            }
            SaveMigration::Conflict { source, target } => {
                if choose_legacy(&source, &target)? {
                    lease = SaveDirLock::acquire(&source)?;
                    save_transfer::recover_pending_import(&source)?;
                    self.backup_parent = backup_parent(&source).to_owned();
                    self.save_dir = source;
                    self.save_location = SaveLocation::Override;
                }
            }
        }
        if matches!(self.save_location, SaveLocation::Sandbox)
            && CurrentPlatform::PATH_LAYOUT == PathLayout::Ios
        {
            ios_entry::ensure_ios_save_dir_and_seed_system_save(&self.data_root, &self.save_dir)?;
        }
        Ok(lease)
    }
}

#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
fn choose_legacy(source: &Path, target: &Path) -> Result<bool, String> {
    use rfd::{MessageButtons, MessageDialog, MessageDialogResult};
    let description = format!(
        "两个目录都有进度，不会合并。仅在所选目录继续存读档。\n用户目录（是）：{}\n旧版目录（否）：{}",
        target.display(), source.display()
    );
    let result = MessageDialog::new()
        .set_title("选择存档目录")
        .set_description(description)
        .set_buttons(MessageButtons::YesNoCancelCustom(
            "用户目录".into(),
            "旧版目录".into(),
            "退出".into(),
        ))
        .show();
    match result {
        MessageDialogResult::Yes => Ok(false),
        MessageDialogResult::No => Ok(true),
        MessageDialogResult::Custom(label) if label == "用户目录" => Ok(false),
        MessageDialogResult::Custom(label) if label == "旧版目录" => Ok(true),
        _ => Err("已取消存档目录选择，两份进度均已保留。".into()),
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
)))]
fn choose_legacy(_: &Path, _: &Path) -> Result<bool, String> {
    Err("移动端存档目录冲突，未改动进度。".into())
}

impl PathEnvironment {
    pub fn current() -> Result<Self, String> {
        let exe = env::current_exe().map_err(|err| format!("无法定位程序目录：{err}"))?;
        let exe_dir = exe.parent().ok_or("无法定位程序目录")?.to_owned();
        let cwd = env::current_dir().map_err(|err| format!("无法定位工作目录：{err}"))?;
        let absolute = |name| env_path(name).filter(|p| p.is_absolute());
        Ok(Self {
            exe_dir,
            cwd,
            development: cfg!(debug_assertions),
            data_override: env_path("WOLF_DATA_ROOT"),
            home: absolute("HOME"),
            app_data: absolute("APPDATA"),
            local_app_data: absolute("LOCALAPPDATA"),
            xdg_data: absolute("XDG_DATA_HOME"),
            xdg_config: absolute("XDG_CONFIG_HOME"),
            xdg_cache: absolute("XDG_CACHE_HOME"),
            harmony_sandbox: None,
        })
    }

    #[must_use]
    pub fn data_root(&self, layout: PathLayout, opts: &LaunchOptions) -> PathBuf {
        if let Some(root) = opts.data_root.as_ref().or(self.data_override.as_ref()) {
            return self.cwd.join(root);
        }
        let bundled = match layout {
            PathLayout::Macos if self.exe_dir.ends_with("Contents/MacOS") => {
                self.exe_dir.with_file_name("Resources").join("Data")
            }
            PathLayout::Xdg
                if self.exe_dir.ends_with("bin") && !self.exe_dir.join("Data").is_dir() =>
            {
                self.exe_dir
                    .with_file_name("share")
                    .join(APP_CONFIG_DIR_NAME)
                    .join("Data")
            }
            _ => self.exe_dir.join("Data"),
        };
        if self.development && !bundled.is_dir() {
            for root in ["Data", "work/Data"] {
                let candidate = self.cwd.join(root);
                if candidate.is_dir() {
                    return candidate;
                }
            }
        }
        bundled
    }

    fn save_path(
        &self,
        layout: PathLayout,
        opts: &LaunchOptions,
        data_root: &Path,
    ) -> Result<(PathBuf, SaveLocation), String> {
        if let Some(path) = &opts.save_dir {
            let location = if matches!(layout, PathLayout::Ios | PathLayout::Android) {
                SaveLocation::Sandbox
            } else {
                SaveLocation::Override
            };
            return Ok((self.cwd.join(path), location));
        }
        let app_dir = match layout {
            PathLayout::Windows => {
                let marker = self.exe_dir.join(INSTALL_MARKER);
                if !marker
                    .try_exists()
                    .map_err(|err| format!("无法检查安装标记 {}：{err}", marker.display()))?
                {
                    return Ok((data_root.join("Save"), SaveLocation::Portable));
                }
                if !marker.is_file() {
                    return Err(format!("安装标记无效：{}", marker.display()));
                }
                self.local_app_data
                    .as_ref()
                    .map(|dir| dir.join(APP_CONFIG_DIR_NAME))
            }
            PathLayout::Macos => {
                macos::config_dir_from_home(self.home.as_ref().map(|p| p.as_os_str()))
            }
            PathLayout::Xdg => self
                .xdg_data
                .clone()
                .or_else(|| self.home.as_ref().map(|dir| dir.join(".local/share")))
                .map(|dir| dir.join(APP_CONFIG_DIR_NAME)),
            PathLayout::Android | PathLayout::Ios | PathLayout::Harmony => {
                return Err("移动端宿主未提供存档目录".to_owned())
            }
        };
        let dir = app_dir.ok_or("无法定位用户数据目录，请用 --save-dir 指定可写存档目录")?;
        Ok((dir.join("Save"), SaveLocation::User))
    }

    fn config_paths(
        &self,
        layout: PathLayout,
        save_dir: &Path,
    ) -> (Option<PathBuf>, Option<PathBuf>) {
        let home = self.home.as_ref().map(|p| p.as_os_str());
        match layout {
            PathLayout::Windows => {
                let roaming = self.app_data.as_ref().map(|p| p.as_os_str());
                (
                    windows::config_dir_from_appdata(roaming),
                    windows::legacy_godot_config_from_appdata(roaming),
                )
            }
            PathLayout::Macos => (
                macos::config_dir_from_home(home),
                macos::legacy_godot_config_from_home(home),
            ),
            PathLayout::Xdg => (
                linux::config_dir_from_env(self.xdg_config.as_ref().map(|p| p.as_os_str()), home),
                linux::legacy_godot_config_from_env(
                    self.xdg_data.as_ref().map(|p| p.as_os_str()),
                    home,
                ),
            ),
            PathLayout::Android => (save_dir.parent().map(Path::to_owned), None),
            PathLayout::Ios => (
                self.home.as_deref().map(ios_entry::ios_config_dir),
                save_dir
                    .parent()
                    .map(|documents| documents.join(CONFIG_FILENAME)),
            ),
            PathLayout::Harmony => (None, None),
        }
    }

    fn resolve_harmony(&self, opts: &LaunchOptions) -> Result<RuntimePaths, String> {
        const UNAVAILABLE: &str = "HarmonyOS 原生宿主与应用沙箱尚未接入，当前无法启动。";
        let sandbox = self
            .harmony_sandbox
            .as_ref()
            .ok_or_else(|| UNAVAILABLE.to_owned())?;
        if !harmony::is_clean_sandbox_path(&sandbox.files_dir)
            || !harmony::is_clean_sandbox_path(&sandbox.cache_dir)
        {
            return Err(UNAVAILABLE.to_owned());
        }
        let (Some(data_root), Some(save_dir), Some(config_dir)) = (
            opts.data_root.as_ref(),
            opts.save_dir.as_ref(),
            opts.config_dir.as_ref(),
        ) else {
            return Err(UNAVAILABLE.to_owned());
        };
        for path in [data_root, save_dir, config_dir] {
            if !harmony::is_clean_sandbox_path(path) || !path.starts_with(&sandbox.files_dir) {
                return Err(UNAVAILABLE.to_owned());
            }
        }
        let basic = data_root.join("BasicData");
        let events = if basic.is_dir() { &basic } else { data_root }.join("CommonEvent.dat");
        if !events.is_file() {
            return Err(format!(
                "无法加载游戏资源，找不到 {}。请重新解压或安装完整的 Data 目录，或使用 --data-root 指定资源目录。",
                events.display()
            ));
        }
        Ok(RuntimePaths {
            data_root: data_root.clone(),
            backup_parent: backup_parent(save_dir).to_owned(),
            save_dir: save_dir.clone(),
            save_location: SaveLocation::Sandbox,
            log_dir: config_dir.clone(),
            config_dir: config_dir.clone(),
            cache_dir: sandbox.cache_dir.clone(),
            temp_dir: sandbox.cache_dir.join("tmp"),
            legacy_config: None,
        })
    }

    pub fn resolve(
        &self,
        layout: PathLayout,
        opts: &LaunchOptions,
    ) -> Result<RuntimePaths, String> {
        if layout == PathLayout::Harmony {
            return self.resolve_harmony(opts);
        }
        let data_root = self.data_root(layout, opts);
        let basic = data_root.join("BasicData");
        let events = if basic.is_dir() { &basic } else { &data_root }.join("CommonEvent.dat");
        if !events.is_file() {
            return Err(format!(
                "无法加载游戏资源，找不到 {}。请重新解压或安装完整的 Data 目录，或使用 --data-root 指定资源目录。",
                events.display()
            ));
        }
        let (save_dir, save_location) = self.save_path(layout, opts, &data_root)?;
        let (default_config, mut legacy_config) = self.config_paths(layout, &save_dir);
        let config_dir = if let Some(path) = &opts.config_dir {
            if layout != PathLayout::Ios {
                legacy_config = None;
            }
            self.cwd.join(path)
        } else {
            default_config.unwrap_or_else(|| save_dir.clone())
        };
        let cache_dir = match layout {
            PathLayout::Android => config_dir.parent().map(|base| base.join("cache")),
            PathLayout::Ios => self.home.as_ref().map(|dir| dir.join("Library/Caches")),
            PathLayout::Harmony => None,
            _ if opts.config_dir.is_some() => None,
            PathLayout::Windows => self
                .local_app_data
                .as_ref()
                .map(|dir| dir.join(APP_CONFIG_DIR_NAME).join("Cache")),
            PathLayout::Macos => self
                .home
                .as_ref()
                .map(|dir| dir.join("Library/Caches").join(APP_CONFIG_DIR_NAME)),
            PathLayout::Xdg => self
                .xdg_cache
                .clone()
                .or_else(|| self.home.as_ref().map(|dir| dir.join(".cache")))
                .map(|dir| dir.join(APP_CONFIG_DIR_NAME)),
        }
        .unwrap_or_else(|| config_dir.join("Cache"));
        let temp_dir = match layout {
            // The Android document picker exchanges staging files in getFilesDir().
            PathLayout::Android => config_dir.clone(),
            PathLayout::Ios => env::temp_dir(),
            _ => cache_dir.join("tmp"),
        };
        Ok(RuntimePaths {
            data_root,
            backup_parent: backup_parent(&save_dir).to_owned(),
            save_dir,
            save_location,
            log_dir: config_dir.clone(),
            config_dir,
            cache_dir,
            temp_dir,
            legacy_config,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save_transfer::save_fixture::synthetic_valid_save;

    #[test]
    fn out_of_space_keeps_the_old_set_and_resumes_only_unchanged_copies() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../work/out")
            .join(format!("m12-full-{}", std::process::id()));
        let source = root.join("Save");
        let target = root.join("user/Save");
        fs::create_dir_all(&source).unwrap();
        let lease = SaveDirLock::acquire(&target).unwrap();
        for name in ["System.sav", "SaveData01.sav"] {
            fs::write(source.join(name), synthetic_valid_save(name)).unwrap();
        }
        let old = save_transfer::save_inventory(&source).unwrap();
        let err = migrate_with_writer(&root, &target, SaveLocation::User, |path, bytes| {
            if path.ends_with("SaveData01.sav") {
                return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).to_string());
            }
            write_bytes_atomic(path, bytes)
        })
        .unwrap_err();
        assert!(err.contains("迁移未完成"));
        assert!(target.join(MIGRATION_PENDING).is_file());
        assert_eq!(save_transfer::save_inventory(&source).unwrap(), old);
        let copied = target.join("System.sav");
        assert_eq!(
            fs::read(&copied).unwrap(),
            synthetic_valid_save("System.sav")
        );
        fs::write(&copied, b"changed").unwrap();
        let retry = || migrate_legacy_saves(&root, &target, SaveLocation::User);
        assert!(retry().is_err());
        assert_eq!(fs::read(&copied).unwrap(), b"changed");
        fs::copy(source.join("System.sav"), copied).unwrap();
        assert!(matches!(
            retry().unwrap(),
            SaveMigration::Migrated { files: 1, .. }
        ));
        assert_eq!(save_transfer::save_inventory(&target).unwrap(), old);
        drop(lease);
        fs::remove_dir_all(root).unwrap();
    }
}
