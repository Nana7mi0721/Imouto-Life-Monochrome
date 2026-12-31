//! Atomic HAP `rawfile` staging into the HarmonyOS application sandbox.
//!
//! Layout inside `files_dir`:
//! - `<files_dir>/data/` — staged read-only game assets
//! - `<files_dir>/data/.staging_stamp` — atomic completion marker written last
//! - `<files_dir>/Save/` — player saves (`preserve_if_exists = true` on upgrades)
//! - `<files_dir>/config/` — frontend preferences and flight recorder

use core::ffi::{c_char, c_void};
use core::ptr;
use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::android_staging::{validate_staging_rel_path, SAVE_DIR_NAME, STAGING_STAMP_NAME};

use super::ffi;
use super::lifecycle::{runtime, StatusSnapshot};
use super::log;

const RAWFILE_PREFIX: &str = "wolf_data";
// hvigor's resource compiler skips dotfiles inside rawfile/, so the bundled stamp uses no dot.
const STAMP_RAW_PATH: &str = "wolf_data/_wolf_stamp.txt";
const MANIFEST_RAW_PATH: &str = "wolf_data/_wolf_manifest.txt";
const COPY_CHUNK_BYTES: usize = 64 * 1024;
const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;
const STAGING_TMP_SUFFIX: &str = ".staging.tmp";
const MISSING_ASSETS_MSG: &str = "安装包内未包含游戏资源，请安装完整版 HAP。";

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Owned handle to a HarmonyOS `NativeResourceManager`.
///
/// Must be constructed synchronously on the ArkTS JS thread via [`Self::from_napi`]
/// before moving to the background `"wolf-ohos-staging"` thread.
pub struct NativeResMgr(*mut ffi::NativeResourceManager);

// SAFETY: OpenHarmony `NativeResourceManager` supports read-only rawfile access
// after creation on the JS thread; this wrapper exclusively owns the pointer and
// releases it exactly once in `Drop`.
#[allow(unsafe_code)]
unsafe impl Send for NativeResMgr {}

impl NativeResMgr {
    /// Initializes a `NativeResourceManager` from a JS `resourceManager` object.
    ///
    /// # Safety
    /// `env` and `js_res_mgr` must be valid inside the current synchronous NAPI call.
    #[allow(unsafe_code)]
    pub unsafe fn from_napi(env: ffi::napi_env, js_res_mgr: ffi::napi_value) -> Option<Self> {
        if env.is_null() || js_res_mgr.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `env` and `js_res_mgr` are live for this NAPI call.
        let ptr = unsafe { ffi::OH_ResourceManager_InitNativeResourceManager(env, js_res_mgr) };
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr))
        }
    }

    #[allow(unsafe_code)]
    fn open_raw_file(&self, raw_path: &str) -> Option<RawFileHandle> {
        let cpath = CString::new(raw_path).ok()?;
        // SAFETY: `self.0` is live for `&self` and `cpath` is NUL-terminated.
        let ptr = unsafe {
            ffi::OH_ResourceManager_OpenRawFile64(self.0, cpath.as_ptr().cast::<c_char>())
        };
        if ptr.is_null() {
            None
        } else {
            Some(RawFileHandle(ptr))
        }
    }
}

impl Drop for NativeResMgr {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Pairs 1:1 with `OH_ResourceManager_InitNativeResourceManager`.
            unsafe {
                ffi::OH_ResourceManager_ReleaseNativeResourceManager(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

struct RawFileHandle(*mut ffi::RawFile64);

impl RawFileHandle {
    #[allow(unsafe_code)]
    fn size(&mut self) -> Option<u64> {
        // SAFETY: `self.0` is a live `RawFile64*` owned by `self`.
        let sz = unsafe { ffi::OH_ResourceManager_GetRawFileSize64(self.0) };
        if sz < 0 {
            None
        } else {
            Some(sz as u64)
        }
    }

    #[allow(unsafe_code)]
    fn read(&self, buf: &mut [u8]) -> Result<usize, String> {
        if buf.is_empty() {
            return Ok(0);
        }
        // SAFETY: `self.0` is live and `buf` is writable for `buf.len()` bytes.
        let n = unsafe {
            ffi::OH_ResourceManager_ReadRawFile64(
                self.0,
                buf.as_mut_ptr().cast::<c_void>(),
                buf.len() as i64,
            )
        };
        if n < 0 {
            Err(format!("OH_ResourceManager_ReadRawFile64 failed: {n}"))
        } else {
            Ok((n as usize).min(buf.len()))
        }
    }
}

impl Drop for RawFileHandle {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Pairs 1:1 with `OH_ResourceManager_OpenRawFile64`.
            unsafe {
                ffi::OH_ResourceManager_CloseRawFile64(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

fn read_raw_file_utf8(res_mgr: &NativeResMgr, raw_path: &str) -> Result<Option<String>, String> {
    let Some(mut raw) = res_mgr.open_raw_file(raw_path) else {
        return Ok(None);
    };
    let size = raw.size().unwrap_or(0) as usize;
    if size > MAX_METADATA_BYTES {
        return Err(format!(
            "rawfile {raw_path} exceeds metadata limit ({size} bytes)"
        ));
    }
    let mut out = Vec::with_capacity(size.min(64 * 1024));
    let mut chunk = [0u8; 8192];
    loop {
        let n = raw.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > MAX_METADATA_BYTES {
            return Err(format!(
                "rawfile {raw_path} exceeded metadata limit while reading"
            ));
        }
        out.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8(out)
        .map(Some)
        .map_err(|err| format!("rawfile {raw_path} is not valid UTF-8: {err}"))
}

fn parse_manifest(text: &str) -> Result<Vec<String>, String> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let rel_path = match line.split_once('\t') {
            Some((path_part, _)) => path_part.trim(),
            None => line,
        };
        validate_staging_rel_path(rel_path)?;
        if rel_path == STAGING_STAMP_NAME
            || rel_path == "_wolf_stamp.txt"
            || rel_path == "_wolf_manifest.txt"
        {
            return Err("staging manifest cannot supply reserved metadata files".to_owned());
        }
        if seen.insert(rel_path.to_owned()) {
            entries.push(rel_path.to_owned());
        }
    }
    Ok(entries)
}

fn resolve_destination(
    data_dir: &Path,
    save_dir: &Path,
    rel_path: &str,
) -> Result<(PathBuf, bool), String> {
    let segments = validate_staging_rel_path(rel_path)?;
    if segments.len() >= 2 && segments[0].eq_ignore_ascii_case(SAVE_DIR_NAME) {
        let mut dest = save_dir.to_path_buf();
        for seg in &segments[1..] {
            dest.push(seg);
        }
        Ok((dest, true))
    } else {
        let mut dest = data_dir.to_path_buf();
        for seg in &segments {
            dest.push(seg);
        }
        Ok((dest, false))
    }
}

fn tmp_path_for(dest: &Path) -> PathBuf {
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut os = dest.as_os_str().to_os_string();
    os.push(format!(".{}.{seq}{STAGING_TMP_SUFFIX}", std::process::id()));
    PathBuf::from(os)
}

fn write_file_atomic(
    dest: &Path,
    mut writer: impl FnMut(&mut File) -> io::Result<()>,
) -> Result<(), String> {
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create directory {}: {err}", parent.display()))?;
    }
    let tmp = tmp_path_for(dest);
    // Reject symlinks and pre-existing temp files atomically without truncating them.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&tmp)
        .map_err(|err| format!("failed to create temp file {}: {err}", tmp.display()))?;
    let write_res = writer(&mut file).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {err}", tmp.display()));
    }
    if let Err(err) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "failed to rename {} -> {}: {err}",
            tmp.display(),
            dest.display()
        ));
    }
    Ok(())
}

fn dest_exists_nofollow(dest: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(dest) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("failed to inspect {}: {err}", dest.display())),
    }
}

fn validate_sandbox_dirs(files_dir: &Path, cache_dir: &Path) -> Result<(), String> {
    if !crate::platform::harmony::is_clean_sandbox_path(files_dir) {
        return Err("sandbox files_dir must be a clean absolute path".to_owned());
    }
    if !crate::platform::harmony::is_clean_sandbox_path(cache_dir) {
        return Err("sandbox cache_dir must be a clean absolute path".to_owned());
    }
    Ok(())
}

fn prepare_sandbox_for_staging(
    files_dir: &Path,
    cache_dir: &Path,
) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    validate_sandbox_dirs(files_dir, cache_dir)?;
    sweep_direct_files(&cache_dir.join("import_tmp"));
    sweep_direct_files(&cache_dir.join("export_tmp"));
    Ok((
        files_dir.join("data"),
        files_dir.join(SAVE_DIR_NAME),
        files_dir.join("config"),
    ))
}

fn stream_raw_file_atomic(
    res_mgr: &NativeResMgr,
    raw_path: &str,
    dest: &Path,
    chunk: &mut [u8],
) -> Result<(), String> {
    let raw = res_mgr
        .open_raw_file(raw_path)
        .ok_or_else(|| format!("missing rawfile: {raw_path}"))?;
    let mut read_err: Option<String> = None;
    let res = write_file_atomic(dest, |file| loop {
        match raw.read(chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => file.write_all(&chunk[..n])?,
            Err(err) => {
                read_err = Some(err);
                return Err(io::Error::other("rawfile read failed"));
            }
        }
    });
    if let Some(err) = read_err {
        return Err(format!("{raw_path}: {err}"));
    }
    res
}

fn sweep_direct_files(dir: &Path) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn sweep_stale_staging_tmps(dir: &Path) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            sweep_stale_staging_tmps(&path);
        } else if ft.is_file()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(STAGING_TMP_SUFFIX))
        {
            let _ = fs::remove_file(&path);
        }
    }
}

fn is_up_to_date(data_dir: &Path, save_dir: &Path, expected_stamp: &str) -> bool {
    let stamp_path = data_dir.join(STAGING_STAMP_NAME);
    let has_common_event = data_dir.join("BasicData").join("CommonEvent.dat").is_file()
        || data_dir.join("CommonEvent.dat").is_file();
    let has_system_save = save_dir.join("System.sav").is_file();
    let no_recovery = matches!(crate::save_transfer::recovery_pending(save_dir), Ok(false));
    if !has_common_event || !has_system_save || !no_recovery {
        return false;
    }
    match fs::read_to_string(&stamp_path) {
        Ok(actual) => actual.trim() == expected_stamp,
        Err(_) => false,
    }
}

fn set_error(status: &Arc<Mutex<StatusSnapshot>>, message: impl Into<String>) {
    let mut snap = status.lock().unwrap_or_else(|p| p.into_inner());
    snap.stage = "error".to_owned();
    snap.error = message.into();
}

pub fn run_staging_worker(
    res_mgr: NativeResMgr,
    files_dir: PathBuf,
    cache_dir: PathBuf,
    status: Arc<Mutex<StatusSnapshot>>,
) {
    {
        let mut snap = status.lock().unwrap_or_else(|p| p.into_inner());
        snap.stage = "staging".to_owned();
        snap.staged_files = 0;
        snap.total_files = 0;
        snap.error.clear();
    }

    if let Err(err) = execute_staging(&res_mgr, &files_dir, &cache_dir, &status) {
        log::error(&format!("OHOS staging failed: {err}"));
        let user_msg = if err == MISSING_ASSETS_MSG {
            MISSING_ASSETS_MSG.to_owned()
        } else {
            "游戏资源准备失败。请检查可用空间和安装包完整性。".to_owned()
        };
        set_error(&status, user_msg);
    }
}

fn execute_staging(
    res_mgr: &NativeResMgr,
    files_dir: &Path,
    cache_dir: &Path,
    status: &Arc<Mutex<StatusSnapshot>>,
) -> Result<(), String> {
    let (data_dir, save_dir, config_dir) = prepare_sandbox_for_staging(files_dir, cache_dir)?;

    let expected_stamp = match read_raw_file_utf8(res_mgr, STAMP_RAW_PATH)? {
        Some(text) => {
            let trimmed = text.trim().to_owned();
            if trimmed.is_empty() {
                return Err(MISSING_ASSETS_MSG.to_owned());
            }
            trimmed
        }
        None => return Err(MISSING_ASSETS_MSG.to_owned()),
    };

    fs::create_dir_all(&data_dir)
        .map_err(|err| format!("failed to create data dir {}: {err}", data_dir.display()))?;
    fs::create_dir_all(&save_dir)
        .map_err(|err| format!("failed to create save dir {}: {err}", save_dir.display()))?;
    fs::create_dir_all(&config_dir).map_err(|err| {
        format!(
            "failed to create config dir {}: {err}",
            config_dir.display()
        )
    })?;

    if is_up_to_date(&data_dir, &save_dir, &expected_stamp) {
        log::info("OHOS staging skipped (up to date)");
        crate::platform::harmony::register_sandbox(
            files_dir.to_path_buf(),
            cache_dir.to_path_buf(),
        )?;
        runtime().on_game_ready(data_dir, save_dir, config_dir);
        return Ok(());
    }

    let manifest_text = read_raw_file_utf8(res_mgr, MANIFEST_RAW_PATH)?
        .ok_or_else(|| MISSING_ASSETS_MSG.to_owned())?;
    let entries = parse_manifest(&manifest_text)?;
    if entries.is_empty() {
        return Err(MISSING_ASSETS_MSG.to_owned());
    }

    // Pre-validate every destination before modifying the sandbox.
    let mut resolved = Vec::with_capacity(entries.len());
    for rel_path in entries {
        let (dest, preserve_if_exists) = resolve_destination(&data_dir, &save_dir, &rel_path)?;
        resolved.push((rel_path, dest, preserve_if_exists));
    }

    {
        let mut snap = status.lock().unwrap_or_else(|p| p.into_inner());
        snap.total_files = resolved.len();
        snap.staged_files = 0;
    }

    if crate::save_transfer::recovery_pending(&save_dir)? {
        crate::save_transfer::recover_pending_import(&save_dir)?;
    }

    // Invalidate the completion stamp before copying so partial runs always restage.
    let stamp_path = data_dir.join(STAGING_STAMP_NAME);
    match fs::remove_file(&stamp_path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("failed to clear old staging stamp: {err}")),
    }
    sweep_stale_staging_tmps(&data_dir);

    let mut chunk = vec![0u8; COPY_CHUNK_BYTES];
    for (idx, (rel_path, dest, preserve_if_exists)) in resolved.into_iter().enumerate() {
        let keep = preserve_if_exists && dest_exists_nofollow(&dest)?;
        if !keep {
            let raw_path = format!("{RAWFILE_PREFIX}/{rel_path}");
            stream_raw_file_atomic(res_mgr, &raw_path, &dest, &mut chunk)?;
        }
        let mut snap = status.lock().unwrap_or_else(|p| p.into_inner());
        snap.staged_files = idx + 1;
    }

    // Write the completion stamp atomically LAST.
    let stamp_payload = format!("{expected_stamp}\n");
    write_file_atomic(&stamp_path, |file| file.write_all(stamp_payload.as_bytes()))?;

    log::info(&format!("OHOS staging complete (stamp={expected_stamp})"));
    crate::platform::harmony::register_sandbox(files_dir.to_path_buf(), cache_dir.to_path_buf())?;
    runtime().on_game_ready(data_dir, save_dir, config_dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "wolf_ohos_staging_{label}_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rejects_traversal_sandbox_paths_before_any_side_effects() {
        let root = TempDir::new("traversal");
        let files_dir = root.0.join("files");
        let cache_dir = root.0.join("cache");
        let import_tmp = cache_dir.join("import_tmp");
        fs::create_dir_all(&import_tmp).expect("create import_tmp");
        let sentinel = import_tmp.join("keep.me");
        fs::write(&sentinel, b"keep").expect("write sentinel");

        let dirty_cache = cache_dir.join("sub/../");
        let dirty_files = files_dir.join("sub/..");
        assert!(prepare_sandbox_for_staging(&dirty_files, &cache_dir).is_err());
        assert!(prepare_sandbox_for_staging(&files_dir, &dirty_cache).is_err());
        assert!(prepare_sandbox_for_staging(Path::new("rel/files"), &cache_dir).is_err());
        assert!(prepare_sandbox_for_staging(&files_dir, Path::new("rel/cache")).is_err());

        // No files were swept and no directories were created.
        assert!(sentinel.is_file());
        assert!(!files_dir.exists());
    }

    #[test]
    fn write_file_atomic_uses_unique_temp_names_and_writes_payload() {
        let root = TempDir::new("atomic_unique");
        let dest = root.0.join("nested/file.bin");
        let t1 = tmp_path_for(&dest);
        let t2 = tmp_path_for(&dest);
        assert_ne!(t1, t2);
        assert!(t1
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(STAGING_TMP_SUFFIX)));

        write_file_atomic(&dest, |f| f.write_all(b"hello")).expect("atomic write");
        assert_eq!(fs::read(&dest).expect("read dest"), b"hello");
    }

    #[test]
    fn preserve_if_exists_treats_dangling_symlink_as_existing() {
        let root = TempDir::new("dangling_symlink");
        let missing = root.0.join("does-not-exist.sav");
        let dangling = root.0.join("System.sav");
        std::os::unix::fs::symlink(&missing, &dangling).expect("create dangling symlink");

        assert!(dest_exists_nofollow(&dangling).expect("inspect dangling"));
        assert!(!dest_exists_nofollow(&missing).expect("inspect missing"));
    }

    #[test]
    fn write_file_atomic_does_not_overwrite_symlink_target() {
        let root = TempDir::new("symlink_target");
        let victim = root.0.join("victim.txt");
        fs::write(&victim, b"untouched").expect("write victim");
        let dest = root.0.join("dest.txt");
        std::os::unix::fs::symlink(&victim, &dest).expect("create symlink");

        write_file_atomic(&dest, |f| f.write_all(b"replaced")).expect("atomic replace");
        assert_eq!(fs::read(&victim).expect("read victim"), b"untouched");
        assert!(!fs::symlink_metadata(&dest)
            .expect("dest meta")
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&dest).expect("read dest"), b"replaced");
    }
}
