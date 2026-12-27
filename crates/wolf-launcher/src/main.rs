#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

//! Double-click launcher for a packaged copy of the game.
//!
//! The package looks like this:
//!
//!   Imouto Life.exe        (this launcher)
//!   runtime\wolf-cli.exe   (the actual engine + front end)
//!   Data\                  (unpacked game data, including BasicData)
//!
//! Keeping the launcher separate from wolf-cli lets the release keep a normal
//! console-free GUI executable while the engine remains a regular CLI binary.
//! Only explicit display/window flags (`--fullscreen`, `--scale <mode>`) are
//! forwarded; unknown flags and internal override flags are rejected.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const GAME_LOG: &str = "game-log.txt";
const ERROR_LOG: &str = "launcher-error.log";
const TEMP_GAME_LOG_PREFIX: &str = "imouto-life-game-log-";
const TEMP_ERROR_LOG_PREFIX: &str = "imouto-life-launcher-error-";
const ALLOWED_SCALE_MODES: &[&str] = &["integer", "fit-nearest", "fit-linear"];
static FALLBACK_LOG_SERIAL: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

#[cfg(unix)]
const O_NOFOLLOW: i32 = {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    {
        0x0100
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "aarch64", target_arch = "arm")
    ))]
    {
        0o0010_0000
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        not(any(target_arch = "aarch64", target_arch = "arm"))
    ))]
    {
        0o0040_0000
    }
};

fn main() -> ExitCode {
    let dir = match executable_dir() {
        Ok(dir) => dir,
        Err(msg) => {
            message_box("妹！生活 - 启动失败", &msg);
            return ExitCode::FAILURE;
        }
    };

    let extra_args = match filter_launch_args(std::env::args_os().skip(1)) {
        Ok(args) => args,
        Err(msg) => {
            fail(&dir, &msg);
            return ExitCode::from(2);
        }
    };

    let game = locate_engine(&dir);
    let data = dir.join("Data");

    let Some(game) = game else {
        fail(
            &dir,
            "找不到游戏引擎 runtime\\wolf-cli.exe。\n请确认发布包完整，不要只复制启动器。",
        );
        return ExitCode::FAILURE;
    };
    if !data.join("BasicData").is_dir() {
        fail(
            &dir,
            "找不到游戏数据目录 Data\\BasicData。\n请确认发布包完整（Data 文件夹需与启动器放在同一目录）。",
        );
        return ExitCode::FAILURE;
    }

    let (log, log_path) = open_game_log(&dir, &std::env::temp_dir());

    let mut cmd = Command::new(&game);
    cmd.current_dir(&dir)
        .arg("play")
        .arg("--root")
        .arg(&data)
        .arg("--audio")
        .args(extra_args);

    if let Some(file) = log {
        match file.try_clone() {
            Ok(copy) => {
                cmd.stdout(Stdio::from(copy));
                cmd.stderr(Stdio::from(file));
            }
            Err(_) => {
                cmd.stdout(Stdio::null());
                cmd.stderr(Stdio::null());
            }
        }
    } else {
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: the engine is a console program, but a normal game
        // launch should not flash a black terminal window.
        cmd.creation_flags(0x0800_0000);
    }

    match cmd.status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            let code = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".to_string());
            let detail = log_path.as_ref().map_or_else(
                || "无法写入游戏日志。".to_owned(),
                |path| format!("详细信息见：{}", path.display()),
            );
            fail(
                &dir,
                &format!("游戏进程异常退出（代码 {code}）。\n{detail}"),
            );
            ExitCode::FAILURE
        }
        Err(err) => {
            fail(
                &dir,
                &format!("无法启动游戏引擎：{err}\n引擎路径：{}", game.display()),
            );
            ExitCode::FAILURE
        }
    }
}

/// Whitelists permitted display/window flags and rejects everything else,
/// including internal overrides such as `--root`, `--mod`, `--load-save`,
/// and `--event`.
fn filter_launch_args(args: impl IntoIterator<Item = OsString>) -> Result<Vec<OsString>, String> {
    let mut iter = args.into_iter();
    let mut allowed = Vec::new();
    while let Some(arg) = iter.next() {
        let token = arg
            .to_str()
            .ok_or_else(|| format!("不允许的启动参数：{}", arg.to_string_lossy()))?;
        match token {
            "--fullscreen" => {
                allowed.push(OsString::from("--fullscreen"));
            }
            "--scale" => {
                let Some(value_os) = iter.next() else {
                    return Err(
                        "启动参数 --scale 缺少值（可选：integer、fit-nearest、fit-linear）。"
                            .to_owned(),
                    );
                };
                let value = value_os.to_str().ok_or_else(|| {
                    format!(
                        "启动参数 --scale 的值无效：{}（可选：integer、fit-nearest、fit-linear）。",
                        value_os.to_string_lossy()
                    )
                })?;
                if !ALLOWED_SCALE_MODES.contains(&value) {
                    return Err(format!(
                        "启动参数 --scale 的值无效：{value}（可选：integer、fit-nearest、fit-linear）。"
                    ));
                }
                allowed.push(OsString::from("--scale"));
                allowed.push(OsString::from(value));
            }
            other => {
                return Err(format!(
                    "不允许的启动参数：{other}。\n启动器仅允许显示参数：--fullscreen、--scale <integer|fit-nearest|fit-linear>。"
                ));
            }
        }
    }
    Ok(allowed)
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn apply_no_follow_flags(options: &mut OpenOptions) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(O_NOFOLLOW);
    }
}

/// Opens the game log in the game directory, falling back to a prefixed file in
/// `fallback_dir` when the game directory is read-only or otherwise not writable.
///
/// A log failure never blocks the launch: the caller only redirects output when a
/// handle was opened, and otherwise leaves the child's stdio null.
fn open_game_log(dir: &Path, fallback_dir: &Path) -> (Option<File>, Option<PathBuf>) {
    let primary = dir.join(GAME_LOG);
    if let Some(file) = open_log(&primary) {
        return (Some(file), Some(primary));
    }
    match open_unique_fallback_log(fallback_dir, TEMP_GAME_LOG_PREFIX, ".txt") {
        Some((file, path)) => (Some(file), Some(path)),
        None => (None, None),
    }
}

/// Opens a regular log file for writing without following symlinks or Windows
/// reparse points. Truncation happens only after `file.metadata()` confirms
/// the opened handle points to a regular non-reparse file.
fn open_log(path: &Path) -> Option<File> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.is_file() {
                return None;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }

    let mut options = OpenOptions::new();
    options.create(true).write(true);
    apply_no_follow_flags(&mut options);
    let file = options.open(path).ok()?;

    let meta = file.metadata().ok()?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return None;
    }
    file.set_len(0).ok()?;
    Some(file)
}

/// Creates a uniquely named file in `fallback_dir` without truncating or
/// following an existing entry or symlink (`create_new` maps to
/// `CREATE_NEW` on Windows and `O_CREAT | O_EXCL` on Unix).
fn open_unique_fallback_log(
    fallback_dir: &Path,
    prefix: &str,
    extension: &str,
) -> Option<(File, PathBuf)> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for _ in 0..64 {
        let serial = FALLBACK_LOG_SERIAL.fetch_add(1, Ordering::Relaxed);
        let path = fallback_dir.join(format!("{prefix}{pid}-{nanos}-{serial}{extension}"));
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        apply_no_follow_flags(&mut options);
        match options.open(&path) {
            Ok(file) => return Some((file, path)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// Writes `launcher-error.log`, falling back to a unique prefixed file in the temp
/// directory. Returns the path that was actually written.
fn write_launcher_error(dir: &Path, message: &str) -> Option<PathBuf> {
    write_launcher_error_with_fallback(dir, &std::env::temp_dir(), message)
}

fn write_launcher_error_with_fallback(
    dir: &Path,
    fallback_dir: &Path,
    message: &str,
) -> Option<PathBuf> {
    let primary = dir.join(ERROR_LOG);
    if let Some(mut file) = open_log(&primary) {
        if file.write_all(message.as_bytes()).is_ok() {
            return Some(primary);
        }
    }
    let (mut file, fallback) =
        open_unique_fallback_log(fallback_dir, TEMP_ERROR_LOG_PREFIX, ".log")?;
    if file.write_all(message.as_bytes()).is_ok() {
        Some(fallback)
    } else {
        drop(file);
        let _ = fs::remove_file(&fallback);
        None
    }
}

fn executable_dir() -> Result<PathBuf, String> {
    resolve_executable_dir(std::env::current_exe())
}

fn resolve_executable_dir(exe: std::io::Result<PathBuf>) -> Result<PathBuf, String> {
    let path = exe.map_err(|err| format!("无法确定启动器所在路径：{err}"))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("启动器路径没有父目录：{}", path.display()))?;
    Ok(parent.to_path_buf())
}

fn locate_engine(dir: &Path) -> Option<PathBuf> {
    let nested = dir.join("runtime").join("wolf-cli.exe");
    if nested.is_file() {
        return Some(nested);
    }
    let flat = dir.join("wolf-cli.exe");
    flat.is_file().then_some(flat)
}

fn fail(dir: &Path, message: &str) {
    let full = match write_launcher_error(dir, message) {
        Some(path) => format!("{message}\n\n记录文件：{}", path.display()),
        None => format!("{message}\n\n（无法写入错误日志）"),
    };
    message_box("妹！生活 - 启动失败", &full);
}

#[cfg(any(windows, test))]
fn wide(value: &str) -> Vec<u16> {
    // Strip interior NUL code units so Win32 MessageBoxW never truncates early.
    value
        .encode_utf16()
        .filter(|&u| u != 0)
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn message_box(title: &str, message: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(
            hwnd: *mut core::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            utype: u32,
        ) -> i32;
    }

    let text = wide(message);
    let caption = wide(title);
    const MB_ICONERROR: u32 = 0x10;
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_ICONERROR,
        );
    }
}

#[cfg(not(windows))]
fn message_box(_title: &str, message: &str) {
    eprintln!("{message}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SCRATCH_SERIAL: AtomicU64 = AtomicU64::new(0);

    fn scratch(label: &str) -> PathBuf {
        let serial = SCRATCH_SERIAL.fetch_add(1, Ordering::Relaxed);
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("crates/wolf-launcher lives below the repository root")
            .join("target/test-scratch/launcher")
            .join(format!("{label}-{}-{serial}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create launcher scratch");
        path
    }

    /// A regular file used *as* a directory makes every child open fail without needing
    /// platform-specific ACLs.
    fn unwritable_dir(scratch: &Path) -> PathBuf {
        let blocker = scratch.join("blocked");
        fs::write(&blocker, b"not a directory").expect("create blocker file");
        blocker
    }

    #[test]
    fn game_log_falls_back_to_a_prefixed_temp_file() {
        let scratch = scratch("game-log");
        let blocker = unwritable_dir(&scratch);
        let fallback_dir = scratch.join("temp");
        fs::create_dir_all(&fallback_dir).expect("create fallback dir");

        let (file, path) = open_game_log(&blocker, &fallback_dir);
        let file = file.expect("fallback game log must open");
        let path = path.expect("fallback game log path");

        assert!(path.starts_with(&fallback_dir), "unexpected path: {path:?}");
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("utf-8 fallback game log name");
        assert!(
            name.starts_with(TEMP_GAME_LOG_PREFIX) && name.ends_with(".txt"),
            "unexpected game log name: {name}"
        );
        drop(file);
        assert!(path.is_file(), "fallback game log must exist on disk");
        let _ = fs::remove_dir_all(&scratch);
    }

    #[test]
    fn launcher_error_log_falls_back_to_a_prefixed_temp_file() {
        let scratch = scratch("error-log");
        let blocker = unwritable_dir(&scratch);
        let fallback_dir = scratch.join("temp");
        fs::create_dir_all(&fallback_dir).expect("create fallback dir");

        let path = write_launcher_error_with_fallback(&blocker, &fallback_dir, "boom")
            .expect("fallback error log must be written");

        assert!(path.starts_with(&fallback_dir), "unexpected path: {path:?}");
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("utf-8 fallback error log name");
        assert!(
            name.starts_with(TEMP_ERROR_LOG_PREFIX) && name.ends_with(".log"),
            "unexpected error log name: {name}"
        );
        assert_eq!(fs::read_to_string(&path).expect("read error log"), "boom");
        let _ = fs::remove_dir_all(&scratch);
    }

    #[test]
    fn fallback_logs_use_distinct_names_and_never_truncate_existing_files() {
        let scratch = scratch("unique-fallback");
        let blocker = unwritable_dir(&scratch);
        let fallback_dir = scratch.join("temp");
        fs::create_dir_all(&fallback_dir).expect("create fallback dir");

        let (first_file, first_path) = open_game_log(&blocker, &fallback_dir);
        let first_path = first_path.expect("first game log path");
        drop(first_file);
        fs::write(&first_path, b"keep-me").expect("seed first log");

        let (second_file, second_path) = open_game_log(&blocker, &fallback_dir);
        let second_path = second_path.expect("second game log path");
        drop(second_file);

        assert_ne!(first_path, second_path);
        assert_eq!(
            fs::read_to_string(&first_path).expect("read first log"),
            "keep-me"
        );

        let err_one = write_launcher_error_with_fallback(&blocker, &fallback_dir, "one")
            .expect("first error log");
        let err_two = write_launcher_error_with_fallback(&blocker, &fallback_dir, "two")
            .expect("second error log");
        assert_ne!(err_one, err_two);
        assert_eq!(fs::read_to_string(&err_one).expect("read err_one"), "one");
        assert_eq!(fs::read_to_string(&err_two).expect("read err_two"), "two");
        let _ = fs::remove_dir_all(&scratch);
    }

    #[test]
    fn wide_strips_embedded_nuls_and_appends_single_terminator() {
        let encoded = wide("hello\0world\0!");
        assert_eq!(encoded.last(), Some(&0));
        assert!(!encoded[..encoded.len() - 1].contains(&0));
        assert_eq!(
            String::from_utf16(&encoded[..encoded.len() - 1]).expect("valid utf-16"),
            "helloworld!"
        );

        let only_nuls = wide("\0\0");
        assert_eq!(only_nuls, vec![0]);

        let cjk = wide("妹！生活\0提示");
        assert_eq!(cjk.last(), Some(&0));
        assert!(!cjk[..cjk.len() - 1].contains(&0));
        assert_eq!(
            String::from_utf16(&cjk[..cjk.len() - 1]).expect("valid utf-16"),
            "妹！生活提示"
        );
    }

    #[test]
    fn filter_launch_args_allows_display_flags_only() {
        let parsed = filter_launch_args(vec![
            OsString::from("--fullscreen"),
            OsString::from("--scale"),
            OsString::from("fit-linear"),
        ])
        .expect("display flags must be accepted");
        assert_eq!(
            parsed,
            vec![
                OsString::from("--fullscreen"),
                OsString::from("--scale"),
                OsString::from("fit-linear"),
            ]
        );

        for mode in ALLOWED_SCALE_MODES {
            let parsed = filter_launch_args(vec![OsString::from("--scale"), OsString::from(mode)])
                .expect("valid scale mode must be accepted");
            assert_eq!(
                parsed,
                vec![OsString::from("--scale"), OsString::from(mode)]
            );
        }

        assert!(filter_launch_args(Vec::new())
            .expect("empty args")
            .is_empty());
    }

    #[test]
    fn filter_launch_args_rejects_internal_overrides_and_bad_values() {
        let rejected_cases: Vec<Vec<&str>> = vec![
            vec!["--root", "C:\\evil"],
            vec!["-r", "C:\\evil"],
            vec!["--mod", "C:\\evil"],
            vec!["--load-save", "Data\\Save\\SaveData01.sav"],
            vec!["--event", "42"],
            vec!["-e", "42"],
            vec!["--map", "SampleMapA"],
            vec!["--map-run", "SampleMapA"],
            vec!["--hotkeys", "keys.cfg"],
            vec!["--translation", "tr.tsv"],
            vec!["--clock", "2026-01-01"],
            vec!["--until", "10"],
            vec!["--debug"],
            vec!["--stats"],
            vec!["--unknown"],
            vec!["positional"],
            vec!["--scale"],
            vec!["--scale", "stretch"],
            vec!["--scale=integer"],
        ];
        for case in rejected_cases {
            let args: Vec<OsString> = case.iter().map(OsString::from).collect();
            assert!(
                filter_launch_args(args).is_err(),
                "expected rejection for {case:?}"
            );
        }

        #[cfg(windows)]
        let bad_utf8 = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[0xD800, 0x4E2D])
        };
        #[cfg(unix)]
        let bad_utf8 = {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![0xFF, 0xFE])
        };
        assert!(filter_launch_args(vec![bad_utf8]).is_err());
    }

    #[test]
    fn resolve_executable_dir_never_falls_back_to_current_dir() {
        let err = std::io::Error::new(std::io::ErrorKind::NotFound, "no exe");
        assert!(
            resolve_executable_dir(Err(err)).is_err(),
            "current_exe error must fail instead of falling back to current_dir"
        );
        assert!(
            resolve_executable_dir(Ok(PathBuf::from("imouto-life.exe"))).is_err(),
            "relative exe without parent must fail"
        );

        let dir = resolve_executable_dir(Ok(PathBuf::from("pkg").join("imouto-life.exe")))
            .expect("valid exe path must return its parent");
        assert_eq!(dir, PathBuf::from("pkg"));
    }

    #[test]
    fn open_log_truncates_regular_file_and_rejects_directories() {
        let scratch = scratch("open-log-regular");
        let log_path = scratch.join(GAME_LOG);
        fs::write(&log_path, b"old-content").expect("seed log");

        let mut file = open_log(&log_path).expect("regular file must open");
        file.write_all(b"new").expect("write log");
        drop(file);
        assert_eq!(fs::read_to_string(&log_path).expect("read log"), "new");

        let dir_path = scratch.join("dir-as-log");
        fs::create_dir_all(&dir_path).expect("create dir");
        assert!(open_log(&dir_path).is_none(), "directory must be rejected");
        let _ = fs::remove_dir_all(&scratch);
    }

    #[test]
    fn open_log_and_error_log_reject_symlinks_and_reparse_points() {
        let scratch = scratch("reject-symlink");
        let game_dir = scratch.join("game");
        let fallback_dir = scratch.join("temp");
        let victim = scratch.join("victim.txt");
        fs::create_dir_all(&game_dir).expect("create game dir");
        fs::create_dir_all(&fallback_dir).expect("create fallback dir");
        fs::write(&victim, b"do-not-touch").expect("seed victim");

        let game_log_link = game_dir.join(GAME_LOG);
        let error_log_link = game_dir.join(ERROR_LOG);

        #[cfg(unix)]
        let linked = {
            std::os::unix::fs::symlink(&victim, &game_log_link).is_ok()
                && std::os::unix::fs::symlink(&victim, &error_log_link).is_ok()
        };
        #[cfg(windows)]
        let linked = {
            std::os::windows::fs::symlink_file(&victim, &game_log_link).is_ok()
                && std::os::windows::fs::symlink_file(&victim, &error_log_link).is_ok()
        };

        if linked {
            assert!(
                open_log(&game_log_link).is_none(),
                "symlink game log must be rejected"
            );
            let (_, chosen_game_log) = open_game_log(&game_dir, &fallback_dir);
            let chosen_game_log = chosen_game_log.expect("fallback game log must be used");
            assert!(chosen_game_log.starts_with(&fallback_dir));

            let chosen_error_log =
                write_launcher_error_with_fallback(&game_dir, &fallback_dir, "boom")
                    .expect("fallback error log must be used");
            assert!(chosen_error_log.starts_with(&fallback_dir));
            assert_eq!(
                fs::read_to_string(&victim).expect("read victim"),
                "do-not-touch"
            );
        } else {
            // Unprivileged Windows environments disallow file symlinks; still verify
            // a directory junction (reparse point) is rejected without touching its target.
            #[cfg(windows)]
            {
                let target_dir = scratch.join("junction-target");
                fs::create_dir_all(&target_dir).expect("create junction target");
                let status = Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(&game_log_link)
                    .arg(&target_dir)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .expect("invoke mklink /J");
                assert!(status.success(), "mklink /J must succeed");
                let meta = fs::symlink_metadata(&game_log_link).expect("junction metadata");
                assert!(
                    is_symlink_or_reparse(&meta),
                    "junction must be classified as reparse point"
                );
                assert!(
                    open_log(&game_log_link).is_none(),
                    "reparse point game log must be rejected"
                );
                let (_, chosen_game_log) = open_game_log(&game_dir, &fallback_dir);
                assert!(chosen_game_log
                    .expect("fallback game log must open")
                    .starts_with(&fallback_dir));
            }
        }
        let _ = fs::remove_dir_all(&scratch);
    }
}
