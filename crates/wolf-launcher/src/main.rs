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
//! Additional play flags are forwarded, so a shortcut may use e.g.
//!   Imouto Life.exe --load-save "Data\Save\SaveData01.sav"

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const GAME_LOG: &str = "game-log.txt";
const ERROR_LOG: &str = "launcher-error.log";
const TEMP_GAME_LOG_PREFIX: &str = "imouto-life-game-log-";
const TEMP_ERROR_LOG_PREFIX: &str = "imouto-life-launcher-error-";
static FALLBACK_LOG_SERIAL: AtomicU64 = AtomicU64::new(0);

fn main() {
    let dir = executable_dir();
    let game = locate_engine(&dir);
    let data = dir.join("Data");

    let Some(game) = game else {
        fail(
            &dir,
            "找不到游戏引擎 runtime\\wolf-cli.exe。\n请确认发布包完整，不要只复制启动器。",
        );
        return;
    };
    if !data.join("BasicData").is_dir() {
        fail(
            &dir,
            "找不到游戏数据目录 Data\\BasicData。\n请确认发布包完整（Data 文件夹需与启动器放在同一目录）。",
        );
        return;
    }

    let (log, log_path) = open_game_log(&dir, &std::env::temp_dir());

    let mut cmd = Command::new(&game);
    cmd.current_dir(&dir)
        .arg("play")
        .arg("--root")
        .arg(&data)
        .arg("--audio");
    for arg in std::env::args_os().skip(1) {
        cmd.arg(arg);
    }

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
        Ok(status) if status.success() => {}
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
        }
        Err(err) => fail(
            &dir,
            &format!("无法启动游戏引擎：{err}\n引擎路径：{}", game.display()),
        ),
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

fn open_log(path: &Path) -> Option<File> {
    OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(path)
        .ok()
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
        match OpenOptions::new().create_new(true).write(true).open(&path) {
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
    if fs::write(&primary, message).is_ok() {
        return Some(primary);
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

fn executable_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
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
}
