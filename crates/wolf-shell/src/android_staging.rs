//! Android private storage layout, first-launch asynchronous asset staging, and
//! offset-bounded zero-copy `media.pak` access.
//!
//! Storage layout aligns strictly with the `v0.1.5` Godot `user://` directory
//! (`Context.getFilesDir()`):
//! - `<files_dir>/Save/` — player saves (`System.sav`, `SaveData*.sav`)
//! - `<files_dir>/data/` — staged non-media game data (`BasicData/`, `MapData/`, `Lolita.ttf`)
//! - `<files_dir>/data/.staging_stamp` — atomic completion marker written last
//! - `<files_dir>/frontend.cfg` — host shell preferences
//! - `<files_dir>/flight_recorder.log` — sanitized lifecycle ring buffer
//!
//! Upgrade safety invariant: entries targeting `Save/` (notably `Save/System.sav`)
//! are routed into `<files_dir>/Save/` with `preserve_if_exists = true`, so upgrading
//! over an existing `v0.1.5` installation never overwrites player progress.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use wolf_format::media_pack::PackSource;

/// Directory name for player save files under `Context.getFilesDir()`.
pub const SAVE_DIR_NAME: &str = "Save";

/// Directory name for staged read-only game data under `Context.getFilesDir()`.
pub const DATA_DIR_NAME: &str = "data";

/// Filename for frontend shell preferences under `Context.getFilesDir()`.
pub const CONFIG_FILE_NAME: &str = "frontend.cfg";

/// Filename for the sanitized crash flight log under `Context.getFilesDir()`.
pub const FLIGHT_LOG_NAME: &str = "flight_recorder.log";

/// Completion marker filename written inside `<files_dir>/data/` after full staging.
pub const STAGING_STAMP_NAME: &str = ".staging_stamp";

/// Sentinel file verifying that staged core game databases are present.
pub const GAME_DAT_REL: &str = "BasicData/Game.dat";

/// Initial retail system save relative path inside the asset bundle.
pub const SYSTEM_SAVE_REL: &str = "Save/System.sav";

/// Fixed buffer size reused when streaming staging entries to temporary files (64 KiB).
pub const STAGING_COPY_CHUNK_BYTES: usize = 64 * 1024;

/// Maximum permitted size of one staged non-save game asset (128 MiB, aligned with
/// the mobile per-entry raw byte cap in `wolf-format` `media_pack`).
pub const MAX_STAGED_ASSET_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum permitted size of one staged `Save/` file (4 MiB, matching `MAX_SAV_BYTES`).
pub const MAX_STAGED_SAVE_BYTES: u64 = crate::save_transfer::MAX_SAV_BYTES as u64;

/// Maximum permitted size of staging manifest / stamp metadata text (16 MiB).
#[cfg(target_os = "android")]
pub(crate) const MAX_STAGING_METADATA_BYTES: u64 = 16 * 1024 * 1024;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Per-file staging byte limit: `Save/` files use [`MAX_STAGED_SAVE_BYTES`], all
/// other staged game assets use [`MAX_STAGED_ASSET_BYTES`].
pub(crate) fn max_staging_entry_bytes(rel_path: &str) -> u64 {
    if is_save_rel_path(rel_path) {
        MAX_STAGED_SAVE_BYTES
    } else {
        MAX_STAGED_ASSET_BYTES
    }
}

/// Reads a stream to EOF without ever allocating beyond `max_bytes` payload bytes.
pub(crate) fn read_bounded_to_vec<R: Read + ?Sized>(
    reader: &mut R,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    let mut limited = reader.take(max_bytes.saturating_add(1));
    let mut bytes = Vec::new();
    limited
        .read_to_end(&mut bytes)
        .map_err(|err| format!("failed to read {label}: {err}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "{label}: exceeds maximum allowed size of {max_bytes} bytes"
        ));
    }
    Ok(bytes)
}

/// Android application-private paths aligned with `v0.1.5` Godot `user://`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidUserPaths {
    /// Root private files directory (`Context.getFilesDir()`).
    pub files_dir: PathBuf,
    /// Player save directory (`<files_dir>/Save`).
    pub save_dir: PathBuf,
    /// Staged non-media game data directory (`<files_dir>/data`).
    pub data_dir: PathBuf,
    /// Host preferences file (`<files_dir>/frontend.cfg`).
    pub config_file: PathBuf,
    /// Sanitized crash flight log (`<files_dir>/flight_recorder.log`).
    pub flight_log: PathBuf,
    /// Atomic staging completion marker (`<files_dir>/data/.staging_stamp`).
    pub staging_stamp: PathBuf,
}

impl AndroidUserPaths {
    /// Builds the canonical Android storage layout rooted at `Context.getFilesDir()`.
    #[must_use]
    pub fn from_files_dir(files_dir: impl Into<PathBuf>) -> Self {
        let files_dir = files_dir.into();
        let save_dir = files_dir.join(SAVE_DIR_NAME);
        let data_dir = files_dir.join(DATA_DIR_NAME);
        let config_file = files_dir.join(CONFIG_FILE_NAME);
        let flight_log = files_dir.join(FLIGHT_LOG_NAME);
        let staging_stamp = data_dir.join(STAGING_STAMP_NAME);
        Self {
            files_dir,
            save_dir,
            data_dir,
            config_file,
            flight_log,
            staging_stamp,
        }
    }

    /// Returns `<files_dir>/data/BasicData/Game.dat`.
    #[must_use]
    pub fn game_dat_path(&self) -> PathBuf {
        self.data_dir.join("BasicData").join("Game.dat")
    }

    /// Returns `<files_dir>/Save/System.sav`.
    #[must_use]
    pub fn system_save_path(&self) -> PathBuf {
        self.save_dir.join("System.sav")
    }

    /// A matching resource stamp cannot bypass recovery of a missing system save.
    #[must_use]
    pub fn is_up_to_date(&self, expected_stamp: &str) -> bool {
        let expected = expected_stamp.trim();
        if expected.is_empty()
            || !self.game_dat_path().is_file()
            || check_save_directories(self).is_err()
            || !matches!(system_save_present(&self.save_dir), Ok(true))
            || !matches!(
                crate::save_transfer::recovery_pending(&self.save_dir),
                Ok(false)
            )
        {
            return false;
        }
        match fs::read_to_string(&self.staging_stamp) {
            Ok(actual) => actual.trim() == expected,
            Err(_) => false,
        }
    }

    /// Resolves a validated relative asset path into its destination path and
    /// whether existing files at that destination must always be preserved.
    ///
    /// Any `Save/<...>` asset is routed into `self.save_dir` with `force_preserve = true`
    /// so upgrading from `v0.1.5` never overwrites player `System.sav` or `SaveData*.sav`.
    pub fn resolve_destination(&self, rel_path: &str) -> Result<(PathBuf, bool), String> {
        let segments = validate_staging_rel_path(rel_path)?;
        if segments.len() >= 2 && segments[0].eq_ignore_ascii_case(SAVE_DIR_NAME) {
            let mut dest = self.save_dir.clone();
            for segment in &segments[1..] {
                dest.push(segment);
            }
            Ok((dest, true))
        } else {
            let mut dest = self.data_dir.clone();
            for segment in &segments {
                dest.push(segment);
            }
            Ok((dest, false))
        }
    }
}

/// Validates a relative staging path against traversal and platform-unsafe syntax.
///
/// Rejects empty paths, leading/trailing `/`, empty segments, `.` or `..` segments,
/// backslashes (`\`), colons (`:`), and NUL bytes.
pub fn validate_staging_rel_path(rel_path: &str) -> Result<Vec<&str>, String> {
    if rel_path.is_empty() {
        return Err("staging path must not be empty".to_owned());
    }
    if rel_path.contains('\0') {
        return Err(format!("staging path contains NUL byte: {rel_path:?}"));
    }
    if rel_path.starts_with('/') {
        return Err(format!(
            "staging path must be relative (leading '/'): {rel_path:?}"
        ));
    }
    if rel_path.contains('\\') {
        return Err(format!(
            "staging path must use '/' separators (found '\\'): {rel_path:?}"
        ));
    }
    if rel_path.contains(':') {
        return Err(format!("staging path must not contain ':': {rel_path:?}"));
    }

    let mut segments = Vec::new();
    for segment in rel_path.split('/') {
        if segment.is_empty() {
            return Err(format!("staging path contains empty segment: {rel_path:?}"));
        }
        if segment == "." || segment == ".." {
            return Err(format!(
                "staging path contains forbidden traversal segment {segment:?}: {rel_path:?}"
            ));
        }
        segments.push(segment);
    }
    Ok(segments)
}

/// Returns true if a validated relative path targets the `Save/` directory.
#[must_use]
pub fn is_save_rel_path(rel_path: &str) -> bool {
    match validate_staging_rel_path(rel_path) {
        Ok(segments) => segments.len() >= 2 && segments[0].eq_ignore_ascii_case(SAVE_DIR_NAME),
        Err(_) => false,
    }
}

/// Metadata for a single file to stage during first-launch initialization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagingEntry {
    /// Forward-slash relative path inside the asset bundle (e.g. `"BasicData/Game.dat"`).
    pub rel_path: String,
    /// Uncompressed file size in bytes used for progress accounting.
    pub size_bytes: u64,
    /// When true, an existing file at the destination is left untouched.
    pub preserve_if_exists: bool,
}

/// Abstract read-only asset source for staging (APK `AAssetManager` or local directory).
pub trait StagingAssetSource: Send + Sync {
    /// Enumerates all files to be staged.
    fn list_entries(&self) -> Result<Vec<StagingEntry>, String>;

    /// Reads the complete byte payload of `rel_path` within its staging size limit.
    fn read_entry(&self, rel_path: &str) -> Result<Vec<u8>, String>;

    /// Opens a streaming reader for `rel_path` so staging never buffers whole assets
    /// in memory. File/asset-backed sources override this to return live handles;
    /// the default wraps [`Self::read_entry`] for in-memory custom sources.
    fn open_entry(&self, rel_path: &str) -> Result<Box<dyn Read>, String> {
        self.read_entry(rel_path)
            .map(|bytes| Box::new(io::Cursor::new(bytes)) as Box<dyn Read>)
    }
}

/// Filesystem-backed [`StagingAssetSource`] for desktop simulation and offline tests.
#[derive(Clone, Debug)]
pub struct DirAssetSource {
    root: PathBuf,
}

impl DirAssetSource {
    /// Creates a directory-backed staging asset source rooted at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Returns the source root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn open_entry_file(&self, rel_path: &str) -> Result<File, String> {
        let segments = validate_staging_rel_path(rel_path)?;
        let mut path = self.root.clone();
        for segment in segments {
            path.push(segment);
        }
        unlinked_metadata(&path)
            .map_err(|err| format!("cannot inspect staging asset {rel_path:?}: {err}"))?;
        let file = File::open(&path)
            .map_err(|err| format!("failed to open staging asset {rel_path:?}: {err}"))?;
        let max_bytes = max_staging_entry_bytes(rel_path);
        let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        if len > max_bytes {
            return Err(format!(
                "staging asset {rel_path:?} has {len} bytes, exceeding maximum {max_bytes} bytes"
            ));
        }
        Ok(file)
    }

    fn collect_dir(root: &Path, current: &Path, out: &mut Vec<StagingEntry>) -> Result<(), String> {
        let read_dir = fs::read_dir(current).map_err(|err| {
            format!(
                "failed to read asset directory {}: {err}",
                current.display()
            )
        })?;
        for entry_res in read_dir {
            let entry = entry_res
                .map_err(|err| format!("failed to iterate {}: {err}", current.display()))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|err| format!("failed to inspect {}: {err}", path.display()))?;
            if file_type.is_symlink() {
                return Err(format!(
                    "refusing to stage symlink in asset directory: {}",
                    path.display()
                ));
            }
            if file_type.is_dir() {
                Self::collect_dir(root, &path, out)?;
            } else if file_type.is_file() {
                let rel = path.strip_prefix(root).map_err(|err| {
                    format!(
                        "asset path {} escaped root {}: {err}",
                        path.display(),
                        root.display()
                    )
                })?;
                let mut parts = Vec::new();
                for comp in rel.components() {
                    let part = comp
                        .as_os_str()
                        .to_str()
                        .ok_or_else(|| format!("non-UTF-8 asset path in {}", path.display()))?;
                    parts.push(part);
                }
                let rel_path = parts.join("/");
                validate_staging_rel_path(&rel_path)?;
                let size_bytes = entry
                    .metadata()
                    .map_err(|err| format!("failed to stat {}: {err}", path.display()))?
                    .len();
                let preserve_if_exists = is_save_rel_path(&rel_path);
                out.push(StagingEntry {
                    rel_path,
                    size_bytes,
                    preserve_if_exists,
                });
            }
        }
        Ok(())
    }
}

impl StagingAssetSource for DirAssetSource {
    fn list_entries(&self) -> Result<Vec<StagingEntry>, String> {
        if !self.root.is_dir() {
            return Err(format!(
                "asset source root is not a directory: {}",
                self.root.display()
            ));
        }
        let mut entries = Vec::new();
        Self::collect_dir(&self.root, &self.root, &mut entries)?;
        entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        Ok(entries)
    }

    fn read_entry(&self, rel_path: &str) -> Result<Vec<u8>, String> {
        let mut file = self.open_entry_file(rel_path)?;
        read_bounded_to_vec(
            &mut file,
            max_staging_entry_bytes(rel_path),
            &format!("staging asset {rel_path:?}"),
        )
    }

    fn open_entry(&self, rel_path: &str) -> Result<Box<dyn Read>, String> {
        self.open_entry_file(rel_path)
            .map(|file| Box::new(file) as Box<dyn Read>)
    }
}

/// Snapshot of asynchronous staging progress polled by the foreground loading screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StagingProgress {
    /// Number of entries processed so far (copied or preserved).
    pub done_files: usize,
    /// Total number of entries scheduled in this staging run.
    pub total_files: usize,
    /// Cumulative bytes processed so far.
    pub done_bytes: u64,
    /// Cumulative bytes across all scheduled entries.
    pub total_bytes: u64,
    /// Relative path currently being processed (empty once finished).
    pub current_file: String,
    /// True once the staging worker has finished (with or without error).
    pub completed: bool,
    /// True when staging was skipped because the existing stamp matched.
    pub skipped_up_to_date: bool,
    /// Terminal error description if staging failed.
    pub error: Option<String>,
}

impl StagingProgress {
    /// Returns completion progress clamped to `0.0..=1.0`.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        if self.completed && self.error.is_none() {
            return 1.0;
        }
        if self.total_bytes > 0 {
            let ratio = (self.done_bytes as f64) / (self.total_bytes as f64);
            return ratio.clamp(0.0, 1.0) as f32;
        }
        if self.total_files > 0 {
            let ratio = (self.done_files as f64) / (self.total_files as f64);
            return ratio.clamp(0.0, 1.0) as f32;
        }
        0.0
    }

    /// Returns true if staging finished without an error.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.completed && self.error.is_none()
    }
}

/// Configuration describing one Android asset staging run.
pub struct StagingPlan {
    /// Target Android private directories.
    pub paths: AndroidUserPaths,
    /// Expected payload stamp (e.g. `"0.2.0-v1"` or version + payload digest).
    pub expected_stamp: String,
    /// Read-only asset provider.
    pub source: Arc<dyn StagingAssetSource>,
}

impl StagingPlan {
    /// Creates a new staging plan.
    #[must_use]
    pub fn new(
        paths: AndroidUserPaths,
        expected_stamp: impl Into<String>,
        source: Arc<dyn StagingAssetSource>,
    ) -> Self {
        Self {
            paths,
            expected_stamp: expected_stamp.into(),
            source,
        }
    }

    /// Returns true if the target directory requires staging.
    #[must_use]
    pub fn needs_staging(&self) -> bool {
        !self.paths.is_up_to_date(&self.expected_stamp)
    }

    /// Starts staging, returning immediately if already up to date or spawning a
    /// background `"wolf-android-staging"` thread otherwise.
    #[must_use]
    pub fn start(self) -> StagingWorker {
        StagingWorker::start(self)
    }
}

/// Handle to an asynchronous (or fast-skipped) first-launch staging operation.
pub struct StagingWorker {
    progress: Arc<Mutex<StagingProgress>>,
    handle: Option<JoinHandle<()>>,
}

impl StagingWorker {
    /// Launches staging according to `plan`.
    ///
    /// When the stamp and both required files are current, returns in the completed
    /// `skipped_up_to_date` state without spawning a thread or copying any files.
    #[must_use]
    pub fn start(plan: StagingPlan) -> Self {
        if plan.paths.is_up_to_date(&plan.expected_stamp) {
            let done = StagingProgress {
                done_files: 0,
                total_files: 0,
                done_bytes: 0,
                total_bytes: 0,
                current_file: String::new(),
                completed: true,
                skipped_up_to_date: true,
                error: None,
            };
            return Self {
                progress: Arc::new(Mutex::new(done)),
                handle: None,
            };
        }

        let progress = Arc::new(Mutex::new(StagingProgress::default()));
        let worker_progress = Arc::clone(&progress);
        let spawn_result = thread::Builder::new()
            .name("wolf-android-staging".to_owned())
            .spawn(move || {
                run_staging(plan, &worker_progress);
            });

        match spawn_result {
            Ok(handle) => Self {
                progress,
                handle: Some(handle),
            },
            Err(err) => {
                if let Ok(mut guard) = progress.lock() {
                    guard.completed = true;
                    guard.error = Some(format!("failed to spawn staging thread: {err}"));
                }
                Self {
                    progress,
                    handle: None,
                }
            }
        }
    }

    /// Returns a point-in-time snapshot of staging progress.
    #[must_use]
    pub fn poll(&self) -> StagingProgress {
        let mut progress = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        // The foreground polls without joining. A worker that unwound before publishing
        // its terminal snapshot must not leave the progress panel waiting forever.
        if !progress.completed && self.handle.as_ref().is_some_and(|h| h.is_finished()) {
            progress.completed = true;
            progress.error = Some("staging worker thread panicked".to_owned());
        }
        progress.clone()
    }

    /// Returns true once staging has completed (either succeeded or failed).
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.poll().completed
    }

    /// Blocks until the background staging thread exits and returns the final progress.
    #[must_use]
    pub fn wait(mut self) -> StagingProgress {
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() {
                if let Ok(mut guard) = self.progress.lock() {
                    guard.completed = true;
                    if guard.error.is_none() {
                        guard.error = Some("staging worker thread panicked".to_owned());
                    }
                }
            }
        }
        self.poll()
    }
}

fn run_staging(plan: StagingPlan, progress: &Arc<Mutex<StagingProgress>>) {
    let outcome = execute_staging(&plan, progress);
    let mut guard = match progress.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.current_file.clear();
    guard.completed = true;
    if let Err(err) = outcome {
        guard.error = Some(err);
    }
}

fn execute_staging(
    plan: &StagingPlan,
    progress: &Arc<Mutex<StagingProgress>>,
) -> Result<(), String> {
    let stamp = plan.expected_stamp.trim();
    if stamp.is_empty() {
        return Err("expected staging stamp must not be empty".to_owned());
    }

    let entries = plan.source.list_entries()?;

    // Pre-validate every entry before touching the filesystem so path traversal
    // attempts fail fast without leaving partial output behind.
    let mut resolved = Vec::with_capacity(entries.len());
    let mut total_bytes = 0u64;
    for entry in entries {
        let (dest, force_preserve) = plan.paths.resolve_destination(&entry.rel_path)?;
        if dest == plan.paths.staging_stamp {
            return Err("staging manifest cannot supply the completion stamp".to_owned());
        }
        let max_bytes = max_staging_entry_bytes(&entry.rel_path);
        if entry.size_bytes > max_bytes {
            return Err(format!(
                "staging entry {:?} declares {} bytes, exceeding maximum {max_bytes} bytes",
                entry.rel_path, entry.size_bytes
            ));
        }
        total_bytes = total_bytes.saturating_add(entry.size_bytes);
        let preserve = entry.preserve_if_exists || force_preserve;
        resolved.push((entry, dest, preserve));
    }
    if !resolved
        .iter()
        .any(|(item, _, _)| item.rel_path == GAME_DAT_REL)
    {
        return Err(format!("staging manifest is missing {GAME_DAT_REL}"));
    }

    {
        let mut guard = progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.total_files = resolved.len();
        guard.total_bytes = total_bytes;
    }

    // The lease creates its lock file, so reject redirected directories first.
    check_save_directories(&plan.paths).map_err(|err| err.to_string())?;
    let _lease = crate::platform::paths::SaveDirLock::acquire(&plan.paths.save_dir)?;

    // Recovery can fail even when the previous resource stamp matches this APK.
    match fs::remove_file(&plan.paths.staging_stamp) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("failed to invalidate staging stamp: {err}")),
    }

    if crate::save_transfer::recovery_pending(&plan.paths.save_dir)? {
        system_save_present(&plan.paths.save_dir).map_err(|err| err.to_string())?;
        inspect_backup_dirs(&plan.paths, |dir| system_save_present(dir).map(|_| ()))
            .map_err(|err| err.to_string())?;
    }
    crate::save_transfer::recover_pending_import(&plan.paths.save_dir)?;
    check_system_save_recovery(&plan.paths)
        .map_err(|err| format!("无法安全初始化 System.sav，请保留存档与备份并核对后重试。{err}"))?;

    fs::create_dir_all(&plan.paths.data_dir).map_err(|err| {
        format!(
            "failed to create data directory {}: {err}",
            plan.paths.data_dir.display()
        )
    })?;

    // Reclaim any `*.tmp` files left behind in `data/` by an earlier interrupted
    // or ENOSPC staging run before writing new payloads. Never touches `Save/`.
    cleanup_stale_tmp_files(&plan.paths.data_dir);

    let mut done_files = 0usize;
    let mut done_bytes = 0u64;
    let mut chunk = vec![0u8; STAGING_COPY_CHUNK_BYTES];

    for (entry, dest, preserve) in resolved {
        {
            let mut guard = progress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.current_file.clone_from(&entry.rel_path);
        }

        let keep = preserve
            && dest.try_exists().map_err(|err| {
                format!("cannot inspect protected file {}: {err}", dest.display())
            })?;
        if !keep {
            let max_bytes = max_staging_entry_bytes(&entry.rel_path);
            let mut reader = plan.source.open_entry(&entry.rel_path).map_err(|err| {
                format!("failed to open staging entry {:?}: {err}", entry.rel_path)
            })?;
            stream_entry_atomic(
                &mut *reader,
                &entry.rel_path,
                &dest,
                max_bytes,
                entry.size_bytes,
                &mut chunk,
            )?;
        }

        done_files += 1;
        done_bytes = done_bytes.saturating_add(entry.size_bytes);
        let mut guard = progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.done_files = done_files;
        guard.done_bytes = done_bytes;
    }

    // Write the completion stamp strictly last so interrupted runs restage cleanly.
    let stamp_payload = format!("{stamp}\n");
    write_bytes_atomic(&plan.paths.staging_stamp, stamp_payload.as_bytes()).map_err(|err| {
        format!(
            "failed to write staging stamp {}: {err}",
            plan.paths.staging_stamp.display()
        )
    })?;

    Ok(())
}

fn unlinked_metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    #[cfg(windows)]
    let redirected = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    #[cfg(not(windows))]
    let redirected = meta.is_symlink();
    if redirected {
        return Err(io::Error::other("存档或备份路径不能是链接或重解析点。"));
    }
    Ok(Some(meta))
}

fn check_save_directories(paths: &AndroidUserPaths) -> io::Result<()> {
    for dir in [&paths.files_dir, &paths.save_dir] {
        if unlinked_metadata(dir)?.is_some_and(|meta| !meta.is_dir()) {
            return Err(io::Error::other("存档路径不是目录。"));
        }
    }
    Ok(())
}

fn system_save_present(dir: &Path) -> io::Result<bool> {
    match unlinked_metadata(&dir.join("System.sav"))? {
        Some(meta) if !meta.is_file() => Err(io::Error::other("System.sav 不是普通文件。")),
        meta => Ok(meta.is_some()),
    }
}

// Only the import journal can identify and verify a rollback set. Seeding over
// an unresolved loss lets the next settings write rotate the seed into .prev.
fn check_system_save_recovery(paths: &AndroidUserPaths) -> io::Result<()> {
    if system_save_present(&paths.save_dir)? {
        return Ok(());
    }
    check_recovery_files(&paths.save_dir)?;
    inspect_backup_dirs(paths, check_recovery_files)
}

fn inspect_backup_dirs(
    paths: &AndroidUserPaths,
    inspect: impl Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    for entry in fs::read_dir(&paths.files_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with("save-backup-") {
            let path = entry.path();
            let meta = unlinked_metadata(&path)?.ok_or(io::ErrorKind::NotFound)?;
            if meta.is_dir() {
                inspect(&path)?;
            }
        }
    }
    Ok(())
}

fn check_recovery_files(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let file = entry?.file_name();
        let name = file.to_string_lossy().to_ascii_lowercase();
        if name == "system.sav"
            || name.starts_with("system.sav.")
            || name.starts_with(".imouto-import-")
            || name.starts_with(".imouto-migration-")
            || name.starts_with(".imouto-save-migration-")
        {
            return Err(io::Error::other(format!(
                "缺少 System.sav，发现恢复材料 {}。",
                file.to_string_lossy()
            )));
        }
    }
    Ok(())
}

/// Recursively removes leftover `*.tmp` files under `dir` (best-effort, skipping symlinks).
///
/// Only ever invoked on `<files_dir>/data` so player files under `<files_dir>/Save` are
/// never touched.
fn cleanup_stale_tmp_files(dir: &Path) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            cleanup_stale_tmp_files(&path);
        } else if file_type.is_file()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".tmp"))
        {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Copies `reader` into `writer` through a fixed `chunk` buffer, refusing to write
/// any chunk that would push cumulative bytes above `max_bytes`.
fn copy_bounded<R: Read + ?Sized, W: Write>(
    reader: &mut R,
    writer: &mut W,
    max_bytes: u64,
    chunk: &mut [u8],
) -> io::Result<u64> {
    if chunk.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staging copy buffer must not be empty",
        ));
    }
    let mut total = 0u64;
    loop {
        let n = match reader.read(chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        let next_total = total
            .checked_add(n as u64)
            .ok_or_else(|| io::Error::other("staging byte count overflow"))?;
        if next_total > max_bytes {
            return Err(io::Error::other(format!(
                "staging stream exceeds maximum allowed size of {max_bytes} bytes ({next_total} bytes)"
            )));
        }
        writer.write_all(&chunk[..n])?;
        total = next_total;
    }
    Ok(total)
}

fn stream_entry_atomic<R: Read + ?Sized>(
    reader: &mut R,
    rel_path: &str,
    target: &Path,
    max_bytes: u64,
    expected_bytes: u64,
    chunk: &mut [u8],
) -> Result<(), String> {
    write_with_atomic_tmp(target, |file| {
        let copied = copy_bounded(reader, file, max_bytes, chunk)?;
        if copied != expected_bytes {
            return Err(io::Error::other(format!(
                "staging size mismatch for {rel_path:?}: expected {expected_bytes}, read {copied}"
            )));
        }
        Ok(())
    })
    .map_err(|err| {
        format!(
            "failed to stage {rel_path:?} -> {}: {err}",
            target.display()
        )
    })
}

fn open_atomic_tmp(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        OpenOptions::new().write(true).create_new(true).open(path)
    }
}

/// Fsyncs the parent directory of `target` so an atomic rename's directory entry
/// survives power loss. Platforms/filesystems that cannot fsync directory handles
/// (e.g. Windows) are skipped without failing the committed rename.
fn sync_parent_dir(target: &Path) -> io::Result<()> {
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    #[cfg(unix)]
    {
        match File::open(parent).and_then(|dir| dir.sync_all()) {
            Ok(()) => Ok(()),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
                ) =>
            {
                Ok(())
            }
            Err(err) => Err(err),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = File::open(parent).and_then(|dir| dir.sync_all());
        Ok(())
    }
}

/// Atomically writes `bytes` to `target` via a unique sibling temporary file.
fn write_bytes_atomic(target: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with_atomic_tmp(target, |file| file.write_all(bytes))
}

/// Writes to a unique sibling `.tmp` file via `write_fn` and atomically renames it onto `target`.
///
/// Always closes and unlinks the `.tmp` file if `write_fn` (e.g. `write_all` / `sync_all` on
/// ENOSPC) or rename fails so interrupted writes do not leak storage garbage.
fn write_with_atomic_tmp<F>(target: &Path, write_fn: F) -> io::Result<()>
where
    F: FnOnce(&mut File) -> io::Result<()>,
{
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let pid = std::process::id();
    let mut opened = None;
    for _ in 0..16 {
        let nonce = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = sibling_with_suffix(target, &format!(".{pid}.{nonce}.tmp"));
        match open_atomic_tmp(&candidate) {
            Ok(file) => {
                opened = Some((candidate, nonce, file));
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    let (tmp_path, nonce, mut file) = opened.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to allocate a unique atomic temporary file",
        )
    })?;

    let write_res = write_fn(&mut file)
        .and_then(|()| file.flush())
        .and_then(|()| file.sync_all());
    // Drop the handle before unlinking so Windows does not reject `remove_file`.
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let rename_res = match fs::rename(&tmp_path, target) {
        Ok(()) => Ok(()),
        Err(_) if target.exists() => {
            let swap_path = sibling_with_suffix(target, &format!(".{pid}.{nonce}.swap.tmp"));
            let _ = fs::remove_file(&swap_path);
            if let Err(err) = fs::rename(target, &swap_path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
            match fs::rename(&tmp_path, target) {
                Ok(()) => {
                    let _ = fs::remove_file(&swap_path);
                    Ok(())
                }
                Err(commit_err) => {
                    let _ = fs::rename(&swap_path, target);
                    let _ = fs::remove_file(&tmp_path);
                    Err(commit_err)
                }
            }
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            Err(err)
        }
    };
    if rename_res.is_ok() {
        let _ = sync_parent_dir(target);
    }
    rename_res
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Positioned random-access reader backing [`OffsetReadPackSource`].
///
/// [`File`] uses stateless positioned I/O (`std::os::unix::fs::FileExt::read_exact_at` /
/// `pread64` on Unix, `std::os::windows::fs::FileExt::seek_read` on Windows) and
/// `File::metadata().len()`, so concurrent readers sharing a `dup()`-ed descriptor
/// (such as Android APK `AAsset_openFileDescriptor64` handles) never race on the shared
/// kernel file offset.
pub trait OffsetReader {
    /// Returns the total byte length of the underlying stream without mutating file offsets.
    fn stream_len(&mut self) -> io::Result<u64>;

    /// Reads exactly `buf.len()` bytes starting at absolute byte offset `abs_offset`.
    fn read_exact_at_abs(&mut self, abs_offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

impl OffsetReader for File {
    fn stream_len(&mut self) -> io::Result<u64> {
        self.metadata().map(|meta| meta.len())
    }

    fn read_exact_at_abs(&mut self, abs_offset: u64, buf: &mut [u8]) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            FileExt::read_exact_at(self, buf, abs_offset)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            let mut pos = abs_offset;
            let mut remaining = buf;
            while !remaining.is_empty() {
                match FileExt::seek_read(self, remaining, pos) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "failed to fill whole buffer",
                        ));
                    }
                    Ok(n) => {
                        pos = pos.checked_add(n as u64).ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidInput, "file read offset overflow")
                        })?;
                        remaining = &mut remaining[n..];
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                }
            }
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            self.seek(SeekFrom::Start(abs_offset))?;
            self.read_exact(buf)
        }
    }
}

impl<T: AsRef<[u8]>> OffsetReader for io::Cursor<T> {
    fn stream_len(&mut self) -> io::Result<u64> {
        Ok(self.get_ref().as_ref().len() as u64)
    }

    fn read_exact_at_abs(&mut self, abs_offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let slice = self.get_ref().as_ref();
        let start = usize::try_from(abs_offset).map_err(|_| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "cursor read offset overflow")
        })?;
        let end = start.checked_add(buf.len()).ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "cursor read range overflow")
        })?;
        let Some(src) = slice.get(start..end) else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "cursor read exceeds buffer length",
            ));
        };
        buf.copy_from_slice(src);
        Ok(())
    }
}

/// Adapter allowing any generic `Read + Seek` handle to be used with [`OffsetReadPackSource`].
#[derive(Debug)]
pub struct SeekReadAdapter<R>(pub R);

impl<R: Read + Seek> OffsetReader for SeekReadAdapter<R> {
    fn stream_len(&mut self) -> io::Result<u64> {
        self.0.seek(SeekFrom::End(0))
    }

    fn read_exact_at_abs(&mut self, abs_offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.seek(SeekFrom::Start(abs_offset))?;
        self.0.read_exact(buf)
    }
}

/// Zero-copy, offset-bounded [`PackSource`] over any [`OffsetReader`] handle.
///
/// Maps pack-relative offset `0..length` directly onto `base_offset..(base_offset + length)`
/// of the underlying handle without copying the pack to writable storage. On Android,
/// wrapping the `File` obtained from `AAssetManager::open_asset_fd` (`fd, start_offset, length`)
/// uses stateless `pread64` (`FileExt::read_exact_at`) so visual and audio threads can read
/// concurrently even across `dup()`-ed APK descriptors.
#[derive(Debug)]
pub struct OffsetReadPackSource<R> {
    reader: R,
    base_offset: u64,
    length: u64,
}

impl<R> OffsetReadPackSource<R> {
    /// Creates an offset-bounded pack source over `reader` spanning
    /// `[base_offset, base_offset + length)`.
    #[must_use]
    pub const fn new(reader: R, base_offset: u64, length: u64) -> Self {
        Self {
            reader,
            base_offset,
            length,
        }
    }

    /// Returns the starting byte offset inside the container handle.
    #[must_use]
    pub const fn base_offset(&self) -> u64 {
        self.base_offset
    }

    /// Returns the bounded pack length in bytes.
    #[must_use]
    pub const fn length(&self) -> u64 {
        self.length
    }

    /// Consumes the adapter and returns the underlying reader.
    #[must_use]
    pub fn into_inner(self) -> R {
        self.reader
    }
}

impl OffsetReadPackSource<File> {
    /// Creates a bounds-checked offset pack source over `file` backed by stateless
    /// positioned reads (`pread64` on Unix, `seek_read` on Windows).
    pub fn from_file(file: File, base_offset: u64, length: u64) -> io::Result<Self> {
        Self::checked(file, base_offset, length)
    }
}

impl<R: OffsetReader> OffsetReadPackSource<R> {
    /// Creates an offset-bounded pack source after verifying that
    /// `base_offset + length` fits within the underlying stream length.
    pub fn checked(mut reader: R, base_offset: u64, length: u64) -> io::Result<Self> {
        let end = base_offset.checked_add(length).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "pack slice offset + length overflows u64",
            )
        })?;
        let total_len = reader.stream_len()?;
        if end > total_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("pack slice [{base_offset}..{end}) exceeds underlying size {total_len}"),
            ));
        }
        Ok(Self {
            reader,
            base_offset,
            length,
        })
    }
}

impl<R: OffsetReader + Send> PackSource for OffsetReadPackSource<R> {
    fn len(&mut self) -> io::Result<u64> {
        Ok(self.length)
    }

    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let req_len = u64::try_from(buf.len()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "read buffer length exceeds u64",
            )
        })?;
        let req_end = offset.checked_add(req_len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "pack read offset overflow")
        })?;
        if req_end > self.length {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "pack read [{offset}..{req_end}) exceeds bounded length {}",
                    self.length
                ),
            ));
        }
        if buf.is_empty() {
            return Ok(());
        }
        let abs_offset = self.base_offset.checked_add(offset).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "pack absolute read offset overflow",
            )
        })?;
        self.reader.read_exact_at_abs(abs_offset, buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use wolf_format::media_pack::{CompressionPolicy, MediaPack, MediaPackWriter};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wolf_shell_android_staging_{label}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_fixture(root: &Path, rel: &str, bytes: &[u8]) {
        let mut path = root.to_path_buf();
        for seg in rel.split('/') {
            path.push(seg);
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture parent");
        }
        fs::write(&path, bytes).expect("write fixture file");
    }

    struct SlowAssetSource {
        inner: DirAssetSource,
        delay_per_read: Duration,
    }

    impl StagingAssetSource for SlowAssetSource {
        fn list_entries(&self) -> Result<Vec<StagingEntry>, String> {
            self.inner.list_entries()
        }

        fn read_entry(&self, rel_path: &str) -> Result<Vec<u8>, String> {
            thread::sleep(self.delay_per_read);
            self.inner.read_entry(rel_path)
        }
    }

    struct CountingAssetSource {
        inner: DirAssetSource,
        list_calls: AtomicU64,
        read_calls: AtomicU64,
    }

    impl StagingAssetSource for CountingAssetSource {
        fn list_entries(&self) -> Result<Vec<StagingEntry>, String> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.list_entries()
        }

        fn read_entry(&self, rel_path: &str) -> Result<Vec<u8>, String> {
            self.read_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.read_entry(rel_path)
        }
    }

    struct BadEntrySource {
        bad_path: String,
    }

    impl StagingAssetSource for BadEntrySource {
        fn list_entries(&self) -> Result<Vec<StagingEntry>, String> {
            Ok(vec![
                StagingEntry {
                    rel_path: "BasicData/Game.dat".to_owned(),
                    size_bytes: 4,
                    preserve_if_exists: false,
                },
                StagingEntry {
                    rel_path: self.bad_path.clone(),
                    size_bytes: 4,
                    preserve_if_exists: false,
                },
            ])
        }

        fn read_entry(&self, _rel_path: &str) -> Result<Vec<u8>, String> {
            Ok(vec![1, 2, 3, 4])
        }
    }

    #[test]
    fn missing_recovery_scan_directories_are_not_empty_inventories() {
        let dir = unique_temp_dir("recovery_scan");
        let mut paths = AndroidUserPaths::from_files_dir(&dir);
        assert_eq!(
            check_system_save_recovery(&paths).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        fs::create_dir(&paths.save_dir).unwrap();
        paths.files_dir = dir.join("missing");
        assert_eq!(
            check_system_save_recovery(&paths).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn android_user_paths_align_with_v015_godot_user_dir() {
        let base = PathBuf::from("mock_android_files");
        let paths = AndroidUserPaths::from_files_dir(&base);
        assert_eq!(paths.files_dir, base);
        assert_eq!(paths.save_dir, base.join("Save"));
        assert_eq!(paths.data_dir, base.join("data"));
        assert_eq!(paths.config_file, base.join("frontend.cfg"));
        assert_eq!(paths.flight_log, base.join("flight_recorder.log"));
        assert_eq!(
            paths.staging_stamp,
            base.join("data").join(".staging_stamp")
        );
        assert_eq!(
            paths.game_dat_path(),
            base.join("data").join("BasicData").join("Game.dat")
        );
        assert_eq!(
            paths.system_save_path(),
            base.join("Save").join("System.sav")
        );
    }

    #[test]
    fn startup_poll_detects_worker_that_exited_without_a_terminal_snapshot() {
        let worker = StagingWorker {
            progress: Arc::new(Mutex::new(StagingProgress::default())),
            handle: Some(thread::spawn(|| panic!("simulated worker failure"))),
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !worker.is_done() {
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(worker.poll().error.is_some());
        assert!(!worker.poll().is_ok());
    }

    #[test]
    fn first_launch_async_staging_is_monotonic_and_writes_stamp_last() {
        let dir = unique_temp_dir("first_launch");
        let assets = dir.join("apk_assets");
        let files_dir = dir.join("files");

        write_fixture(&assets, "BasicData/Game.dat", b"GAME_DAT_PAYLOAD");
        write_fixture(&assets, "BasicData/DataBase.dat", b"DB_BYTES_12345678");
        write_fixture(&assets, "MapData/TitleMap.mps", &[0xAB; 256]);
        write_fixture(&assets, "Lolita.ttf", &[0x55; 512]);
        write_fixture(&assets, "Save/System.sav", b"RETAIL_SYSTEM_SAV");

        let paths = AndroidUserPaths::from_files_dir(&files_dir);
        let source = Arc::new(SlowAssetSource {
            inner: DirAssetSource::new(&assets),
            delay_per_read: Duration::from_millis(8),
        });
        let plan = StagingPlan::new(paths.clone(), "0.2.0-v1", source);
        assert!(plan.needs_staging());

        let worker = plan.start();
        let mut last_files = 0usize;
        let mut last_bytes = 0u64;
        let mut last_frac = 0.0f32;
        while !worker.is_done() {
            let snap = worker.poll();
            assert!(snap.done_files >= last_files);
            assert!(snap.done_bytes >= last_bytes);
            assert!(snap.fraction() >= last_frac - f32::EPSILON);
            assert!((0.0..=1.0).contains(&snap.fraction()));
            last_files = snap.done_files;
            last_bytes = snap.done_bytes;
            last_frac = snap.fraction();
            thread::sleep(Duration::from_millis(3));
        }

        let final_state = worker.wait();
        assert!(
            final_state.is_ok(),
            "unexpected error: {:?}",
            final_state.error
        );
        assert!(!final_state.skipped_up_to_date);
        assert_eq!(final_state.done_files, 5);
        assert_eq!(final_state.total_files, 5);
        assert_eq!(final_state.done_bytes, final_state.total_bytes);
        assert_eq!(final_state.fraction(), 1.0);
        assert!(final_state.current_file.is_empty());

        // Verify staged file routing and contents.
        assert_eq!(
            fs::read(paths.game_dat_path()).unwrap(),
            b"GAME_DAT_PAYLOAD"
        );
        assert_eq!(
            fs::read(paths.data_dir.join("Lolita.ttf")).unwrap(),
            vec![0x55; 512]
        );
        assert_eq!(
            fs::read(paths.system_save_path()).unwrap(),
            b"RETAIL_SYSTEM_SAV"
        );
        assert_eq!(
            fs::read_to_string(&paths.staging_stamp).unwrap().trim(),
            "0.2.0-v1"
        );
        assert!(paths.is_up_to_date("0.2.0-v1"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn upgrade_preserves_existing_player_saves_byte_for_byte() {
        let dir = unique_temp_dir("upgrade_preserve");
        let assets = dir.join("apk_assets");
        let files_dir = dir.join("files");
        let paths = AndroidUserPaths::from_files_dir(&files_dir);

        let player_system = b"PLAYER_SYSTEM_SAV_WITH_CG_UNLOCKS_V015";
        fs::create_dir_all(&paths.save_dir).unwrap();
        fs::write(paths.save_dir.join("System.sav"), player_system).unwrap();
        fs::write(&paths.config_file, b"PLAYER_PREFERENCES").unwrap();
        for slot in 1..=4 {
            fs::write(
                paths.save_dir.join(format!("SaveData{slot:02}.sav")),
                [slot; 8],
            )
            .unwrap();
        }

        write_fixture(&paths.data_dir, GAME_DAT_REL, b"OLD");
        fs::write(&paths.staging_stamp, b"previous").unwrap();
        write_fixture(&assets, "BasicData/Game.dat", b"UPDATED_GAME_DAT");
        write_fixture(&assets, "Save/System.sav", b"BLANK_RETAIL_SYSTEM_SAV");
        write_fixture(&assets, "MapData/Title.mps", b"UPDATED_MAP");

        let source = Arc::new(DirAssetSource::new(&assets));
        let blocked = paths.data_dir.join("MapData");
        fs::write(&blocked, b"BLOCKED").unwrap();
        let interrupted = StagingPlan::new(paths.clone(), "0.2.0-v2", source.clone())
            .start()
            .wait();
        assert!(interrupted.error.is_some());
        assert_eq!(interrupted.done_files, 1);
        assert!(!paths.is_up_to_date("previous"));
        assert!(!paths.is_up_to_date("0.2.0-v2"));
        fs::remove_file(blocked).unwrap();
        let final_state = StagingPlan::new(paths.clone(), "0.2.0-v2", source)
            .start()
            .wait();
        assert!(
            final_state.is_ok(),
            "unexpected error: {:?}",
            final_state.error
        );

        assert!(paths.is_up_to_date("0.2.0-v2"));
        assert_eq!(
            fs::read(paths.game_dat_path()).unwrap(),
            b"UPDATED_GAME_DAT"
        );
        assert_eq!(
            fs::read(paths.data_dir.join("MapData/Title.mps")).unwrap(),
            b"UPDATED_MAP"
        );
        assert_eq!(
            fs::read(paths.save_dir.join("System.sav")).unwrap(),
            player_system
        );
        assert_eq!(fs::read(&paths.config_file).unwrap(), b"PLAYER_PREFERENCES");
        for slot in 1..=4 {
            assert_eq!(
                fs::read(paths.save_dir.join(format!("SaveData{slot:02}.sav"))).unwrap(),
                [slot; 8]
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_first_copy_never_commits_a_stamp_or_partial_system_save() {
        struct ShortRead;
        impl StagingAssetSource for ShortRead {
            fn list_entries(&self) -> Result<Vec<StagingEntry>, String> {
                BadEntrySource {
                    bad_path: SYSTEM_SAVE_REL.to_owned(),
                }
                .list_entries()
            }

            fn read_entry(&self, rel: &str) -> Result<Vec<u8>, String> {
                Ok(if rel == SYSTEM_SAVE_REL {
                    vec![1]
                } else {
                    vec![0; 4]
                })
            }
        }
        let dir = unique_temp_dir("short_read");
        let paths = AndroidUserPaths::from_files_dir(dir.join("files"));
        let result = StagingPlan::new(paths.clone(), "new", Arc::new(ShortRead))
            .start()
            .wait();
        assert!(result.error.unwrap().contains("size mismatch"));
        assert_eq!(result.done_files, 1);
        assert!(!paths.system_save_path().exists());
        assert!(!paths.staging_stamp.exists());
        let assets = dir.join("assets");
        write_fixture(&assets, GAME_DAT_REL, b"complete");
        write_fixture(&assets, SYSTEM_SAVE_REL, b"retail");
        let retry = StagingPlan::new(paths.clone(), "new", Arc::new(DirAssetSource::new(assets)))
            .start()
            .wait();
        assert!(retry.is_ok());
        assert!(paths.is_up_to_date("new"));
        assert_eq!(fs::read(paths.system_save_path()).unwrap(), b"retail");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn second_launch_fast_skips_when_stamp_matches() {
        let dir = unique_temp_dir("fast_skip");
        let assets = dir.join("apk_assets");
        let files_dir = dir.join("files");
        let paths = AndroidUserPaths::from_files_dir(&files_dir);

        write_fixture(&assets, "BasicData/Game.dat", b"CORE_DATA");
        write_fixture(&assets, "Save/System.sav", b"RETAIL_SYS");

        // First launch stages everything.
        let first = StagingPlan::new(
            paths.clone(),
            "0.2.0-stamp",
            Arc::new(DirAssetSource::new(&assets)),
        )
        .start()
        .wait();
        assert!(first.is_ok());
        assert!(!first.skipped_up_to_date);

        // Second launch with matching stamp must skip with zero source calls.
        let counter = Arc::new(CountingAssetSource {
            inner: DirAssetSource::new(&assets),
            list_calls: AtomicU64::new(0),
            read_calls: AtomicU64::new(0),
        });
        let second_plan = StagingPlan::new(paths.clone(), "0.2.0-stamp", counter.clone());
        assert!(!second_plan.needs_staging());
        let second = second_plan.start().wait();
        assert!(second.is_ok());
        assert!(second.skipped_up_to_date);
        assert_eq!(second.fraction(), 1.0);
        assert_eq!(counter.list_calls.load(Ordering::SeqCst), 0);
        assert_eq!(counter.read_calls.load(Ordering::SeqCst), 0);

        // Changing stamp triggers restaging.
        let third_plan = StagingPlan::new(paths.clone(), "0.2.0-stamp-next", counter.clone());
        assert!(third_plan.needs_staging());
        let third = third_plan.start().wait();
        assert!(third.is_ok());
        assert!(!third.skipped_up_to_date);
        assert_eq!(counter.list_calls.load(Ordering::SeqCst), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_traversal_and_unsafe_paths_are_rejected_without_writing_stamp() {
        let drive_like = format!("{}:/evil.dat", 'X');
        let bad_paths = [
            "",
            "../escape.dat",
            "BasicData/../../escape.dat",
            "/leading/slash.dat",
            r"BasicData\backslash.dat",
            "BasicData/colon:stream.dat",
            &drive_like,
            "BasicData/nul\0byte.dat",
            "BasicData//empty.dat",
            "BasicData/./dot.dat",
            "BasicData/",
        ];

        for bad in bad_paths {
            assert!(
                validate_staging_rel_path(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }

        let dir = unique_temp_dir("traversal");
        let files_dir = dir.join("files");
        let paths = AndroidUserPaths::from_files_dir(&files_dir);
        let source = Arc::new(BadEntrySource {
            bad_path: "../outside.sav".to_owned(),
        });
        let result = StagingPlan::new(paths.clone(), "0.2.0-bad", source)
            .start()
            .wait();
        assert!(result.completed);
        assert!(result.error.is_some());
        assert!(!result.is_ok());
        // Pre-validation failed fast: neither the valid entry nor the stamp was written.
        assert!(!paths.game_dat_path().exists());
        assert!(!paths.staging_stamp.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn offset_read_pack_source_reads_real_media_pack_at_nonzero_apk_offset() {
        let dir = unique_temp_dir("offset_pack");
        let src_dir = dir.join("media_src");
        let raw_pack = dir.join("media.pak");
        let mock_apk = dir.join("mock.apk");

        let png_payload = b"\x89PNG\r\n\x1a\nmock-sprite-payload".to_vec();
        let big_payload = vec![0x3Cu8; 2048];
        write_fixture(&src_dir, "Picture/title.png", &png_payload);
        write_fixture(&src_dir, "BGM/theme.ogg", &big_payload);

        let mut writer = MediaPackWriter::new();
        writer.set_compression(CompressionPolicy::Auto);
        writer
            .add_file("Picture/title.png", src_dir.join("Picture/title.png"))
            .unwrap();
        writer
            .add_file("BGM/theme.ogg", src_dir.join("BGM/theme.ogg"))
            .unwrap();
        let stats = writer.write(&raw_pack).unwrap();
        let pack_bytes = fs::read(&raw_pack).unwrap();
        assert_eq!(pack_bytes.len() as u64, stats.output_bytes);

        // Embed media.pak inside a mock APK container at an unaligned non-zero offset
        // with trailing ZIP central-directory padding after it.
        let prefix = vec![0x50u8; 4096 + 137];
        let suffix = vec![0xEEu8; 777];
        let base_offset = prefix.len() as u64;
        let pack_len = pack_bytes.len() as u64;

        {
            let mut apk = File::create(&mock_apk).unwrap();
            apk.write_all(&prefix).unwrap();
            apk.write_all(&pack_bytes).unwrap();
            apk.write_all(&suffix).unwrap();
            apk.sync_all().unwrap();
        }

        // Open through OffsetReadPackSource<File> with bounds checking.
        let apk_file = File::open(&mock_apk).unwrap();
        let source = OffsetReadPackSource::checked(apk_file, base_offset, pack_len)
            .expect("checked offset source");
        assert_eq!(source.base_offset(), base_offset);
        assert_eq!(source.length(), pack_len);

        let pack = MediaPack::open_source("apk://assets/media.pak", Box::new(source))
            .expect("open embedded media.pak");
        assert_eq!(pack.len(), 2);
        assert_eq!(
            pack.read("Picture/title.png").unwrap().unwrap(),
            png_payload
        );
        assert_eq!(pack.read("BGM/theme.ogg").unwrap().unwrap(), big_payload);
        assert!(pack.read("Picture/missing.png").unwrap().is_none());

        // Out-of-bounds slice creation and out-of-bounds reads must fail with UnexpectedEof.
        let apk_file2 = File::open(&mock_apk).unwrap();
        let oob = OffsetReadPackSource::checked(apk_file2, base_offset, pack_len + 10_000);
        assert!(oob.is_err());

        let apk_file3 = File::open(&mock_apk).unwrap();
        let mut bounded = OffsetReadPackSource::new(apk_file3, base_offset, pack_len);
        let mut scratch = [0u8; 16];
        let err = bounded
            .read_exact_at(pack_len.saturating_sub(4), &mut scratch)
            .expect_err("read past slice end must fail");
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_dup_file_offset_reads_never_corrupt_data() {
        let dir = unique_temp_dir("concurrent_dup");
        let src_dir = dir.join("media_src");
        let raw_pack = dir.join("media.pak");
        let mock_apk = dir.join("mock.apk");

        // Build several distinct deterministic payloads with varied sizes.
        let mut expected_entries: Vec<(String, Vec<u8>)> = Vec::new();
        for i in 0..8usize {
            let len = 1024 + i * 733;
            let payload: Vec<u8> = (0..len)
                .map(|b| ((b.wrapping_mul(31) ^ i.wrapping_mul(97)) & 0xFF) as u8)
                .collect();
            let rel = format!("Picture/asset_{i:02}.bin");
            write_fixture(&src_dir, &rel, &payload);
            expected_entries.push((rel, payload));
        }

        let mut writer = MediaPackWriter::new();
        writer.set_compression(CompressionPolicy::Store);
        for (rel, _) in &expected_entries {
            writer.add_file(rel, src_dir.join(rel)).unwrap();
        }
        writer.write(&raw_pack).unwrap();
        let pack_bytes = fs::read(&raw_pack).unwrap();
        let pack_len = pack_bytes.len() as u64;
        let base_offset = 4096u64 + 73;

        {
            let mut apk = File::create(&mock_apk).unwrap();
            apk.write_all(&vec![0xAAu8; base_offset as usize]).unwrap();
            apk.write_all(&pack_bytes).unwrap();
            apk.write_all(&[0x55u8; 512]).unwrap();
            apk.sync_all().unwrap();
        }

        // Open ONE File and duplicate its OS descriptor via `try_clone()` (equivalent to
        // Android's `AAsset_openFileDescriptor64` `dup()`), giving visual and audio readers
        // two independent `OffsetReadPackSource<File>` handles sharing the kernel open file.
        let file_a = File::open(&mock_apk).unwrap();
        let file_b = file_a.try_clone().expect("try_clone apk file");
        let src_a = OffsetReadPackSource::from_file(file_a, base_offset, pack_len).unwrap();
        let src_b = OffsetReadPackSource::from_file(file_b, base_offset, pack_len).unwrap();

        let expected = Arc::new(expected_entries);
        let expected_a = Arc::clone(&expected);
        let expected_b = Arc::clone(&expected);
        let raw_bytes_a = Arc::new(pack_bytes);
        let raw_bytes_b = Arc::clone(&raw_bytes_a);

        // Concurrent raw positioned reads across shared `try_clone()` handles.
        let raw_file_a = File::open(&mock_apk).unwrap();
        let raw_file_b = raw_file_a.try_clone().expect("try_clone raw");
        let mut raw_src_a =
            OffsetReadPackSource::from_file(raw_file_a, base_offset, pack_len).unwrap();
        let mut raw_src_b =
            OffsetReadPackSource::from_file(raw_file_b, base_offset, pack_len).unwrap();

        let t1 = thread::spawn(move || {
            let mut state = 0x1234_5678_9ABC_DEF0u64;
            let mut buf = vec![0u8; 257];
            for _ in 0..400 {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                let max_off = (raw_bytes_a.len() - buf.len()) as u64;
                let off = state % max_off;
                raw_src_a.read_exact_at(off, &mut buf).expect("read a");
                assert_eq!(
                    &buf[..],
                    &raw_bytes_a[off as usize..off as usize + buf.len()]
                );
            }
        });
        let t2 = thread::spawn(move || {
            let mut state = 0xFEDC_BA98_7654_3211u64;
            let mut buf = vec![0u8; 311];
            for _ in 0..400 {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                let max_off = (raw_bytes_b.len() - buf.len()) as u64;
                let off = state % max_off;
                raw_src_b.read_exact_at(off, &mut buf).expect("read b");
                assert_eq!(
                    &buf[..],
                    &raw_bytes_b[off as usize..off as usize + buf.len()]
                );
            }
        });
        t1.join().expect("raw thread 1");
        t2.join().expect("raw thread 2");

        // Concurrent MediaPack reads (full XOR + CRC verification) on separate threads.
        let m1 = thread::spawn(move || {
            let pack = MediaPack::open_source("apk://visual", Box::new(src_a)).unwrap();
            for iter in 0..120 {
                let (name, want) = &expected_a[(iter * 3) % expected_a.len()];
                let got = pack.read(name).expect("visual read").expect("entry");
                assert_eq!(&got, want);
            }
        });
        let m2 = thread::spawn(move || {
            let pack = MediaPack::open_source("apk://audio", Box::new(src_b)).unwrap();
            for iter in 0..120 {
                let (name, want) = &expected_b[(iter * 5 + 1) % expected_b.len()];
                let got = pack.read(name).expect("audio read").expect("entry");
                assert_eq!(&got, want);
            }
        });
        m1.join().expect("visual pack thread");
        m2.join().expect("audio pack thread");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn offset_read_pack_source_supports_cursor_and_seek_adapter() {
        let payload = b"PREFIX0123456789SUFFIX".to_vec();
        let mut cursor_src = OffsetReadPackSource::checked(io::Cursor::new(payload.clone()), 6, 10)
            .expect("checked cursor");
        let mut buf = [0u8; 4];
        cursor_src.read_exact_at(2, &mut buf).unwrap();
        assert_eq!(&buf, b"2345");

        let mut adapter_src =
            OffsetReadPackSource::checked(SeekReadAdapter(io::Cursor::new(payload)), 6, 10)
                .expect("checked adapter");
        adapter_src.read_exact_at(6, &mut buf).unwrap();
        assert_eq!(&buf, b"6789");
    }

    #[test]
    fn write_with_atomic_tmp_removes_temp_file_on_write_failure() {
        let dir = unique_temp_dir("atomic_tmp_cleanup");
        let target = dir.join("BasicData").join("Game.dat");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"ORIGINAL_GOOD_CONTENT").unwrap();

        let err = write_with_atomic_tmp(&target, |file| {
            file.write_all(b"PARTIAL_GARBAGE")?;
            Err(io::Error::other("simulated ENOSPC"))
        })
        .expect_err("simulated failure must propagate");
        assert_eq!(err.kind(), io::ErrorKind::Other);

        // Original target must remain intact and zero `.tmp` files may remain.
        assert_eq!(fs::read(&target).unwrap(), b"ORIGINAL_GOOD_CONTENT");
        let remaining_tmps: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            remaining_tmps.is_empty(),
            "failed atomic write leaked tmp files: {remaining_tmps:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_staging_cleans_stale_tmp_files_in_data_dir_without_touching_save_dir() {
        let dir = unique_temp_dir("stale_tmp_cleanup");
        let assets = dir.join("apk_assets");
        let files_dir = dir.join("files");
        let paths = AndroidUserPaths::from_files_dir(&files_dir);

        write_fixture(&assets, "BasicData/Game.dat", b"FRESH_GAME_DAT");
        write_fixture(&assets, "Save/System.sav", b"RETAIL_SYSTEM_SAV");

        // Plant stale `.tmp` and `.swap.tmp` leftovers from crashed/ENOSPC runs inside `data/`.
        write_fixture(&paths.data_dir, ".staging_stamp.42.0.tmp", b"stale");
        write_fixture(&paths.data_dir, "BasicData/Game.dat.42.1.tmp", b"stale");
        write_fixture(
            &paths.data_dir,
            "BasicData/Game.dat.42.1.swap.tmp",
            b"stale",
        );
        // Plant player saves (and even a `.tmp` marker) under `Save/` that must never be touched.
        write_fixture(&paths.save_dir, "System.sav", b"PLAYER_SYSTEM_SAV");
        write_fixture(&paths.save_dir, "SaveData01.sav", b"PLAYER_SLOT_1");
        write_fixture(&paths.save_dir, "keep_me.tmp", b"SAVE_DIR_UNTOUCHED");

        let result = StagingPlan::new(
            paths.clone(),
            "0.2.0-clean",
            Arc::new(DirAssetSource::new(&assets)),
        )
        .start()
        .wait();
        assert!(result.is_ok(), "unexpected error: {:?}", result.error);

        assert!(!paths.data_dir.join(".staging_stamp.42.0.tmp").exists());
        assert!(!paths
            .data_dir
            .join("BasicData")
            .join("Game.dat.42.1.tmp")
            .exists());
        assert!(!paths
            .data_dir
            .join("BasicData")
            .join("Game.dat.42.1.swap.tmp")
            .exists());
        assert_eq!(fs::read(paths.game_dat_path()).unwrap(), b"FRESH_GAME_DAT");

        // Everything inside `Save/` is completely preserved.
        assert_eq!(
            fs::read(paths.save_dir.join("System.sav")).unwrap(),
            b"PLAYER_SYSTEM_SAV"
        );
        assert_eq!(
            fs::read(paths.save_dir.join("SaveData01.sav")).unwrap(),
            b"PLAYER_SLOT_1"
        );
        assert_eq!(
            fs::read(paths.save_dir.join("keep_me.tmp")).unwrap(),
            b"SAVE_DIR_UNTOUCHED"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn assert_no_tmp_files(dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let ft = entry.file_type().unwrap();
            assert!(
                !ft.is_file() || !entry.file_name().to_string_lossy().ends_with(".tmp"),
                "unexpected leftover tmp file: {:?}",
                entry.path()
            );
            if ft.is_dir() {
                assert_no_tmp_files(&entry.path());
            }
        }
    }

    #[test]
    fn bounded_stream_copy_matches_source_bytes_across_chunks() {
        let dir = unique_temp_dir("bounded_copy_ok");
        let target = dir.join("data").join("BasicData").join("Game.dat");
        let payload: Vec<u8> = (0..200_000usize)
            .map(|i| ((i.wrapping_mul(37) ^ (i >> 7)) & 0xFF) as u8)
            .collect();
        let mut reader = io::Cursor::new(payload.clone());
        let mut chunk = vec![0u8; STAGING_COPY_CHUNK_BYTES];
        stream_entry_atomic(
            &mut reader,
            GAME_DAT_REL,
            &target,
            payload.len() as u64,
            payload.len() as u64,
            &mut chunk,
        )
        .expect("stream copy within exact limit");
        assert_eq!(fs::read(&target).unwrap(), payload);
        assert!(sync_parent_dir(&target).is_ok());

        let mut small_chunk = vec![0u8; 257];
        let mut reader2 = io::Cursor::new(payload.clone());
        stream_entry_atomic(
            &mut reader2,
            GAME_DAT_REL,
            &target,
            payload.len() as u64,
            payload.len() as u64,
            &mut small_chunk,
        )
        .expect("stream copy with non-power-of-two chunk");
        assert_eq!(fs::read(&target).unwrap(), payload);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bounded_stream_copy_over_limit_rejects_and_cleans_tmp() {
        let dir = unique_temp_dir("bounded_copy_over_limit");
        let max_bytes = 4096u64;

        let absent_target = dir.join("absent").join("Asset.dat");
        let mut over_reader = io::repeat(0xAB).take(max_bytes + 1);
        let mut chunk = vec![0u8; 512];
        let err = stream_entry_atomic(
            &mut over_reader,
            "Picture/big.bin",
            &absent_target,
            max_bytes,
            max_bytes + 1,
            &mut chunk,
        )
        .expect_err("over-limit stream must fail");
        assert!(err.contains("exceeds maximum"), "{err}");
        assert!(!absent_target.exists());
        assert_no_tmp_files(dir.as_path());

        let existing_target = dir.join("existing").join("Asset.dat");
        fs::create_dir_all(existing_target.parent().unwrap()).unwrap();
        fs::write(&existing_target, b"ORIGINAL_TARGET_BYTES").unwrap();
        let mut over_reader2 = io::repeat(0xCD).take(max_bytes + 4096);
        let err2 = stream_entry_atomic(
            &mut over_reader2,
            "Picture/big.bin",
            &existing_target,
            max_bytes,
            max_bytes,
            &mut chunk,
        )
        .expect_err("over-limit stream must fail against existing target");
        assert!(err2.contains("exceeds maximum"), "{err2}");
        assert_eq!(
            fs::read(&existing_target).unwrap(),
            b"ORIGINAL_TARGET_BYTES"
        );
        assert_no_tmp_files(dir.as_path());

        let mut exact_reader = io::repeat(0x11).take(max_bytes);
        stream_entry_atomic(
            &mut exact_reader,
            "Picture/exact.bin",
            &existing_target,
            max_bytes,
            max_bytes,
            &mut chunk,
        )
        .expect("exact limit boundary must succeed");
        assert_eq!(
            fs::read(&existing_target).unwrap(),
            vec![0x11; max_bytes as usize]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    struct DeclaredOversizeSource {
        rel: &'static str,
        size_bytes: u64,
        open_calls: AtomicU64,
    }

    impl StagingAssetSource for DeclaredOversizeSource {
        fn list_entries(&self) -> Result<Vec<StagingEntry>, String> {
            Ok(vec![StagingEntry {
                rel_path: self.rel.to_owned(),
                size_bytes: self.size_bytes,
                preserve_if_exists: false,
            }])
        }

        fn read_entry(&self, rel_path: &str) -> Result<Vec<u8>, String> {
            let mut reader = self.open_entry(rel_path)?;
            let mut out = Vec::new();
            reader.read_to_end(&mut out).map_err(|e| e.to_string())?;
            Ok(out)
        }

        fn open_entry(&self, _rel_path: &str) -> Result<Box<dyn Read>, String> {
            self.open_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(io::repeat(0u8).take(16)))
        }
    }

    #[test]
    fn staging_rejects_declared_oversize_before_opening_source_entry() {
        for (rel, size) in [
            (GAME_DAT_REL, MAX_STAGED_ASSET_BYTES + 1),
            (SYSTEM_SAVE_REL, MAX_STAGED_SAVE_BYTES + 1),
        ] {
            let dir = unique_temp_dir("declared_oversize");
            let paths = AndroidUserPaths::from_files_dir(dir.join("files"));
            let source = Arc::new(DeclaredOversizeSource {
                rel,
                size_bytes: size,
                open_calls: AtomicU64::new(0),
            });
            let result = StagingPlan::new(paths.clone(), "limit-check", source.clone())
                .start()
                .wait();
            let error = result.error.expect("oversize declared entry must fail");
            assert!(error.contains("exceeding maximum"), "{error}");
            assert_eq!(source.open_calls.load(Ordering::SeqCst), 0);
            assert!(!paths.staging_stamp.exists());
            if paths.data_dir.exists() {
                assert_no_tmp_files(&paths.data_dir);
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn streaming_size_mismatch_via_open_entry_leaves_no_target_or_tmp() {
        struct StreamMismatchSource;
        impl StagingAssetSource for StreamMismatchSource {
            fn list_entries(&self) -> Result<Vec<StagingEntry>, String> {
                Ok(vec![StagingEntry {
                    rel_path: GAME_DAT_REL.to_owned(),
                    size_bytes: 128,
                    preserve_if_exists: false,
                }])
            }

            fn read_entry(&self, _rel_path: &str) -> Result<Vec<u8>, String> {
                unreachable!("streaming path must use open_entry, not read_entry");
            }

            fn open_entry(&self, _rel_path: &str) -> Result<Box<dyn Read>, String> {
                Ok(Box::new(io::Cursor::new(vec![0x42u8; 256])))
            }
        }

        let dir = unique_temp_dir("stream_size_mismatch");
        let paths = AndroidUserPaths::from_files_dir(dir.join("files"));
        let result = StagingPlan::new(paths.clone(), "mismatch", Arc::new(StreamMismatchSource))
            .start()
            .wait();
        let error = result.error.expect("size mismatch must fail staging");
        assert!(error.contains("size mismatch"), "{error}");
        assert!(!paths.game_dat_path().exists());
        assert!(!paths.staging_stamp.exists());
        assert_no_tmp_files(&paths.data_dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dir_asset_source_open_entry_streams_file_without_vec() {
        let dir = unique_temp_dir("dir_open_entry");
        let rel = "MapData/Map002.mps";
        let payload = vec![0x5Au8; STAGING_COPY_CHUNK_BYTES * 2 + 13];
        write_fixture(&dir, rel, &payload);
        let source = DirAssetSource::new(&dir);
        let mut reader = source.open_entry(rel).expect("open_entry file");
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert_eq!(out, payload);
        let mut bounded = io::Cursor::new(vec![1u8; 65]);
        assert!(read_bounded_to_vec(&mut bounded, 64, "test-bounded").is_err());
        let mut exact = io::Cursor::new(vec![1u8; 64]);
        assert_eq!(
            read_bounded_to_vec(&mut exact, 64, "test-bounded")
                .unwrap()
                .len(),
            64
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
