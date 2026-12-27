//! Process lifecycle tracking, structured exit-reason persistence, and panic hook.
//!
//! Tracks the current startup/runtime stage in a lightweight process-global state so
//! early exits and panics can atomically persist a diagnostic JSON report to
//! `--exit-reason-file` and best-effort append a sanitized panic entry to
//! `flight_recorder.log`.

use std::fmt::{self, Write as _};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, Once, OnceLock, TryLockError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::config::write_text_atomic;
use crate::flight_recorder::{detect_sensitive_env_paths, sanitize_line_with_env_paths};

const INITIAL_STAGE: &str = "startup";

/// Canonical machine-readable process exit classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitReason {
    /// Normal graceful shutdown.
    CleanExit,
    /// Command-line argument parsing or validation failure.
    CliError,
    /// `ShellSession::open` failed before entering the event loop.
    SessionOpenError,
    /// Native window creation failed.
    WindowCreateError,
    /// GPU/renderer initialization failed.
    RendererInitError,
    /// GPU surface/device-lost recovery retries were exhausted.
    DeviceLostExhausted,
    /// Host windowing event loop returned an error.
    EventLoopError,
    /// Uncaught Rust panic intercepted by the process panic hook.
    Panic,
}

impl ExitReason {
    /// Returns the stable snake_case JSON identifier for this exit reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CleanExit => "clean_exit",
            Self::CliError => "cli_error",
            Self::SessionOpenError => "session_open_error",
            Self::WindowCreateError => "window_create_error",
            Self::RendererInitError => "renderer_init_error",
            Self::DeviceLostExhausted => "device_lost_exhausted",
            Self::EventLoopError => "event_loop_error",
            Self::Panic => "panic",
        }
    }

    /// Returns the default process exit code associated with this exit reason.
    #[must_use]
    pub const fn default_exit_code(self) -> i32 {
        match self {
            Self::CleanExit => 0,
            Self::CliError
            | Self::SessionOpenError
            | Self::WindowCreateError
            | Self::RendererInitError
            | Self::DeviceLostExhausted
            | Self::EventLoopError => 1,
            Self::Panic => 101,
        }
    }
}

impl fmt::Display for ExitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured exit diagnostic persisted to `--exit-reason-file`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExitReasonReport {
    /// Machine-readable exit classification.
    pub reason: ExitReason,
    /// Process exit code reported or expected for this termination path.
    pub exit_code: i32,
    /// Last lifecycle stage reached before exit.
    pub last_stage: String,
    /// Milliseconds elapsed since process lifecycle initialization.
    pub elapsed_ms: u64,
    /// Sanitized human-readable detail (empty for clean exits).
    pub detail: String,
}

impl ExitReasonReport {
    /// Serializes this report to deterministic, RFC 8259 compliant JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(192 + self.last_stage.len() + self.detail.len());
        out.push_str("{\n");
        let _ = writeln!(out, "  \"reason\": \"{}\",", self.reason.as_str());
        let _ = writeln!(out, "  \"exit_code\": {},", self.exit_code);
        let _ = writeln!(
            out,
            "  \"last_stage\": \"{}\",",
            escape_json_string(&self.last_stage)
        );
        let _ = writeln!(out, "  \"elapsed_ms\": {},", self.elapsed_ms);
        let _ = writeln!(
            out,
            "  \"detail\": \"{}\"",
            escape_json_string(&self.detail)
        );
        out.push_str("}\n");
        out
    }

    /// Atomically writes the JSON report to `path`.
    pub fn write_atomic(&self, path: &Path) -> io::Result<()> {
        write_text_atomic(path, &self.to_json())
    }
}

#[derive(Debug)]
struct ProcessLifecycle {
    started_at: Instant,
    exit_reason_path: Option<PathBuf>,
    flight_log_path: Option<PathBuf>,
    last_stage: String,
    panic_recorded: bool,
    username: Option<String>,
    env_paths: Vec<(String, &'static str)>,
}

impl ProcessLifecycle {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            exit_reason_path: None,
            flight_log_path: None,
            last_stage: INITIAL_STAGE.to_owned(),
            panic_recorded: false,
            username: detect_os_username(),
            env_paths: detect_sensitive_env_paths(),
        }
    }
}

static PROCESS_LIFECYCLE: OnceLock<Mutex<ProcessLifecycle>> = OnceLock::new();
static PANIC_HOOK_ONCE: Once = Once::new();

fn lock_lifecycle() -> MutexGuard<'static, ProcessLifecycle> {
    let mutex = PROCESS_LIFECYCLE.get_or_init(|| Mutex::new(ProcessLifecycle::new()));
    // Recover from lock poisoning so panic hooks and shutdown paths never double-panic.
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

// Non-blocking lock for panic-hook paths: avoids self-deadlock if a panic fires while
// the current thread already holds the lifecycle mutex.
fn try_lock_lifecycle() -> Option<MutexGuard<'static, ProcessLifecycle>> {
    let mutex = PROCESS_LIFECYCLE.get_or_init(|| Mutex::new(ProcessLifecycle::new()));
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Initializes or resets the process-level lifecycle state.
pub fn init_process(exit_reason_file: Option<PathBuf>) {
    let mut guard = lock_lifecycle();
    guard.started_at = Instant::now();
    guard.exit_reason_path = exit_reason_file;
    guard.flight_log_path = None;
    guard.last_stage.clear();
    guard.last_stage.push_str(INITIAL_STAGE);
    guard.panic_recorded = false;
}

/// Updates the exit-reason output file path when `Some` is provided.
pub fn set_exit_reason_file(path: Option<PathBuf>) {
    if let Some(path) = path {
        let mut guard = lock_lifecycle();
        guard.exit_reason_path = Some(path);
    }
}

/// Registers the active `flight_recorder.log` path for best-effort panic logging.
pub fn register_flight_log_path(path: PathBuf) {
    let mut guard = lock_lifecycle();
    guard.flight_log_path = Some(path);
}

/// Updates the most recently reached lifecycle stage name.
pub fn set_stage(stage: &str) {
    if stage.is_empty() {
        return;
    }
    let mut guard = lock_lifecycle();
    guard.last_stage.clear();
    guard.last_stage.push_str(stage);
}

/// Returns the most recently recorded lifecycle stage name.
#[must_use]
pub fn current_stage() -> String {
    lock_lifecycle().last_stage.clone()
}

/// Returns milliseconds elapsed since [`init_process`] (or first lifecycle access).
#[must_use]
pub fn elapsed_ms() -> u64 {
    let millis = lock_lifecycle().started_at.elapsed().as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

/// Atomically persists an [`ExitReasonReport`] when an exit-reason path is configured
/// and the process has not already been locked by a recorded [`ExitReason::Panic`].
pub fn record_exit_reason(reason: ExitReason, exit_code: i32, detail: &str) {
    let snapshot = {
        let mut guard = lock_lifecycle();
        if guard.panic_recorded {
            return;
        }
        if reason == ExitReason::Panic {
            guard.panic_recorded = true;
        }
        let Some(path) = guard.exit_reason_path.clone() else {
            return;
        };
        let elapsed_ms = u64::try_from(guard.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let last_stage = guard.last_stage.clone();
        let username = guard.username.clone();
        let env_paths = guard.env_paths.clone();
        (path, elapsed_ms, last_stage, username, env_paths)
    };

    let (path, elapsed_ms, last_stage, username, env_paths) = snapshot;
    let sanitized_detail = sanitize_line_with_env_paths(detail, username.as_deref(), &env_paths);
    let report = ExitReasonReport {
        reason,
        exit_code,
        last_stage,
        elapsed_ms,
        detail: sanitized_detail,
    };
    let _ = report.write_atomic(&path);
}

fn record_panic_from_hook(raw_detail: &str) -> bool {
    let snapshot = {
        let Some(mut guard) = try_lock_lifecycle() else {
            return false;
        };
        let was_recorded = guard.panic_recorded;
        guard.panic_recorded = true;
        let elapsed_ms = u64::try_from(guard.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        (
            guard.flight_log_path.clone(),
            guard.exit_reason_path.clone(),
            guard.last_stage.clone(),
            elapsed_ms,
            guard.username.clone(),
            guard.env_paths.clone(),
            was_recorded,
        )
    };

    let (
        flight_log_path,
        exit_reason_path,
        last_stage,
        elapsed_ms,
        username,
        env_paths,
        was_recorded,
    ) = snapshot;

    if let Some(flight_path) = flight_log_path {
        let _ = append_panic_to_flight_log_with_env(
            &flight_path,
            raw_detail,
            username.as_deref(),
            &env_paths,
        );
    }

    if !was_recorded {
        if let Some(exit_path) = exit_reason_path {
            let sanitized_detail =
                sanitize_line_with_env_paths(raw_detail, username.as_deref(), &env_paths);
            let report = ExitReasonReport {
                reason: ExitReason::Panic,
                exit_code: ExitReason::Panic.default_exit_code(),
                last_stage,
                elapsed_ms,
                detail: sanitized_detail,
            };
            let _ = report.write_atomic(&exit_path);
        }
    }

    true
}

/// Idempotently installs a panic hook that appends a sanitized panic line to the
/// registered `flight_recorder.log`, writes [`ExitReason::Panic`] atomically to the
/// configured exit-reason file, and delegates to the previous hook for stderr output.
pub fn install_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        // Ensure lifecycle state and cached username are initialized before any panic occurs.
        drop(lock_lifecycle());
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let payload = if let Some(msg) = info.payload().downcast_ref::<&str>() {
                *msg
            } else if let Some(msg) = info.payload().downcast_ref::<String>() {
                msg.as_str()
            } else {
                "non-string panic payload"
            };
            let location = info
                .location()
                .map(|loc| (loc.file(), loc.line(), loc.column()));
            let raw_detail = format_panic_info(payload, location);

            let _ = record_panic_from_hook(&raw_detail);

            previous_hook(info);
        }));
    });
}

/// Formats panic payload text and optional source location into a single diagnostic detail.
#[must_use]
pub fn format_panic_info(payload: &str, location: Option<(&str, u32, u32)>) -> String {
    let msg = if payload.is_empty() {
        "empty panic payload"
    } else {
        payload
    };
    match location {
        Some((file, line, col)) => format!("{msg} at {file}:{line}:{col}"),
        None => msg.to_owned(),
    }
}

/// Best-effort appends a timestamped, sanitized `panic <detail>` line to a flight log file
/// without truncating or corrupting existing lines.
pub fn append_panic_to_flight_log(
    path: &Path,
    detail: &str,
    username: Option<&str>,
) -> io::Result<()> {
    let env_paths = detect_sensitive_env_paths();
    append_panic_to_flight_log_with_env(path, detail, username, &env_paths)
}

/// Variant of [`append_panic_to_flight_log`] accepting precomputed environment path
/// redactions (safe to call from panic hooks without reading process environment).
pub fn append_panic_to_flight_log_with_env(
    path: &Path,
    detail: &str,
    username: Option<&str>,
    env_paths: &[(String, &'static str)],
) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let needs_leading_newline = match File::open(path) {
        Ok(mut file) => match file.seek(SeekFrom::End(-1)) {
            Ok(_) => {
                let mut last = [0u8; 1];
                matches!(file.read_exact(&mut last), Ok(()) if last[0] != b'\n')
            }
            Err(_) => false,
        },
        Err(_) => false,
    };

    let sanitized = sanitize_line_with_env_paths(detail, username, env_paths);
    let utc = format_utc_now();
    let uptime_secs = elapsed_ms() as f64 / 1_000.0;
    let mut line = String::with_capacity(sanitized.len() + 48);
    if needs_leading_newline {
        line.push('\n');
    }
    if sanitized.is_empty() {
        let _ = writeln!(line, "{utc} +{uptime_secs:.1}s panic");
    } else {
        let _ = writeln!(line, "{utc} +{uptime_secs:.1}s panic {sanitized}");
    }

    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    file.flush()
}

fn detect_os_username() -> Option<String> {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .or_else(|_| std::env::var("LOGNAME"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn escape_json_string(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\x08' => escaped.push_str("\\b"),
            '\x0c' => escaped.push_str("\\f"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(escaped, "\\u{:04x}", c as u32);
            }
            c => escaped.push(c),
        }
    }
    escaped
}

fn format_utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;

    // Civil-from-days algorithm (Howard Hinnant, days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    // Serialize tests that touch the process-global lifecycle singleton.
    static GLOBAL_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wolf_shell_lifecycle_{label}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn exit_reason_contracts_match_specification() {
        let cases = [
            (ExitReason::CleanExit, "clean_exit", 0),
            (ExitReason::CliError, "cli_error", 1),
            (ExitReason::SessionOpenError, "session_open_error", 1),
            (ExitReason::WindowCreateError, "window_create_error", 1),
            (ExitReason::RendererInitError, "renderer_init_error", 1),
            (ExitReason::DeviceLostExhausted, "device_lost_exhausted", 1),
            (ExitReason::EventLoopError, "event_loop_error", 1),
            (ExitReason::Panic, "panic", 101),
        ];

        for (reason, expected_str, expected_code) in cases {
            assert_eq!(reason.as_str(), expected_str);
            assert_eq!(reason.to_string(), expected_str);
            assert_eq!(reason.default_exit_code(), expected_code);
        }
    }

    #[test]
    fn exit_reason_report_json_format_and_escaping() {
        let clean = ExitReasonReport {
            reason: ExitReason::CleanExit,
            exit_code: 0,
            last_stage: "first_frame_done".to_owned(),
            elapsed_ms: 1234,
            detail: String::new(),
        };
        assert_eq!(
            clean.to_json(),
            "{\n  \"reason\": \"clean_exit\",\n  \"exit_code\": 0,\n  \"last_stage\": \"first_frame_done\",\n  \"elapsed_ms\": 1234,\n  \"detail\": \"\"\n}\n"
        );

        let escaped = ExitReasonReport {
            reason: ExitReason::RendererInitError,
            exit_code: 1,
            last_stage: "renderer\"init\\stage".to_owned(),
            elapsed_ms: 42,
            detail: "line1\nline2\r\t\"quoted\"\\path\x00\x07\x08\x0c\x1b\x1f".to_owned(),
        };
        let json = escaped.to_json();
        assert!(json.contains("\"reason\": \"renderer_init_error\","));
        assert!(json.contains("\"exit_code\": 1,"));
        assert!(json.contains("\"last_stage\": \"renderer\\\"init\\\\stage\","));
        assert!(json.contains("\"elapsed_ms\": 42,"));
        assert!(json.contains(
            "\"detail\": \"line1\\nline2\\r\\t\\\"quoted\\\"\\\\path\\u0000\\u0007\\b\\f\\u001b\\u001f\""
        ));
    }

    #[test]
    fn exit_reason_report_write_atomic_creates_and_overwrites() {
        let dir = unique_temp_dir("write_atomic");
        let path = dir.join("nested").join("exit_reason.json");

        let first = ExitReasonReport {
            reason: ExitReason::WindowCreateError,
            exit_code: 1,
            last_stage: "boot_done".to_owned(),
            elapsed_ms: 320,
            detail: "winit create_window failed".to_owned(),
        };
        first.write_atomic(&path).expect("write first report");
        assert_eq!(
            fs::read_to_string(&path).expect("read first"),
            first.to_json()
        );

        let second = ExitReasonReport {
            reason: ExitReason::CleanExit,
            exit_code: 0,
            last_stage: "first_frame_done".to_owned(),
            elapsed_ms: 5000,
            detail: String::new(),
        };
        second.write_atomic(&path).expect("overwrite report");
        assert_eq!(
            fs::read_to_string(&path).expect("read second"),
            second.to_json()
        );

        let leftovers: Vec<_> = fs::read_dir(dir.join("nested"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_panic_info_handles_location_and_empty_payload() {
        assert_eq!(
            format_panic_info("boom", Some(("crates/wolf-shell/src/app.rs", 128, 9))),
            "boom at crates/wolf-shell/src/app.rs:128:9"
        );
        assert_eq!(format_panic_info("boom", None), "boom");
        assert_eq!(
            format_panic_info("", Some(("src/main.rs", 10, 1))),
            "empty panic payload at src/main.rs:10:1"
        );
    }

    #[test]
    fn append_panic_to_flight_log_preserves_existing_lines_and_sanitizes() {
        let dir = unique_temp_dir("flight_append");
        let log_path = dir.join("flight_recorder.log");
        let existing = "2026-12-25T00:00:00Z +0.0s [boot] session started\n2026-12-25T00:00:01Z +1.0s open entry=boot\n";
        fs::write(&log_path, existing).expect("seed flight log");

        let win_home = format!("{}:\\{}\\{}", 'C', "Users", "Alice");
        let detail = format_panic_info(
            &format!("panic by Alice at {win_home}\\AppData\\Roaming\\cfg"),
            Some(("crates/wolf-shell/src/app.rs", 77, 13)),
        );
        append_panic_to_flight_log(&log_path, &detail, Some("Alice")).expect("append panic line");

        let contents = fs::read_to_string(&log_path).expect("read flight log");
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(
            lines.len(),
            3,
            "expected 2 original lines + 1 panic line: {contents}"
        );
        assert_eq!(
            lines[0],
            "2026-12-25T00:00:00Z +0.0s [boot] session started"
        );
        assert_eq!(lines[1], "2026-12-25T00:00:01Z +1.0s open entry=boot");
        assert!(
            lines[2].contains(" panic "),
            "missing panic marker: {}",
            lines[2]
        );
        assert!(
            lines[2].contains("<HOME>\\AppData\\Roaming\\cfg"),
            "path not redacted: {}",
            lines[2]
        );
        assert!(
            lines[2].contains("<USER>"),
            "username not redacted: {}",
            lines[2]
        );
        assert!(
            lines[2].contains("crates/wolf-shell/src/app.rs:77:13"),
            "location missing: {}",
            lines[2]
        );
        assert!(!lines[2].contains("Alice"), "username leaked: {}", lines[2]);

        // Also verify appending when the existing file lacks a trailing newline.
        let no_nl_path = dir.join("no_trailing_nl.log");
        fs::write(&no_nl_path, "2026-12-25T00:00:00Z +0.0s open").expect("seed no-nl log");
        append_panic_to_flight_log(
            &no_nl_path,
            concat!("unix ", "/", "home", "/bob/data"),
            Some("bob"),
        )
        .expect("append to no-nl log");
        let no_nl_contents = fs::read_to_string(&no_nl_path).expect("read no-nl log");
        let no_nl_lines: Vec<&str> = no_nl_contents.lines().collect();
        assert_eq!(no_nl_lines.len(), 2);
        assert_eq!(no_nl_lines[0], "2026-12-25T00:00:00Z +0.0s open");
        assert!(no_nl_lines[1].contains("panic unix <HOME>/data"));
        assert!(!no_nl_lines[1].contains("bob"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lifecycle_end_to_end_and_panic_latch_prevents_clean_exit_overwrite() {
        let _guard = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = unique_temp_dir("e2e");
        let exit_path = dir.join("exit_reason.json");
        let flight_path = dir.join("flight_recorder.log");

        init_process(Some(exit_path.clone()));
        assert_eq!(current_stage(), "startup");

        // `None` must not clear an already-configured path; `Some` overrides it.
        set_exit_reason_file(None);
        register_flight_log_path(flight_path);

        set_stage("game_data_loaded");
        assert_eq!(current_stage(), "game_data_loaded");
        set_stage("first_frame_done");
        assert_eq!(current_stage(), "first_frame_done");
        let _ = elapsed_ms();

        // Recording a normal exit writes the JSON report with sanitized detail.
        let win_home = format!("{}:\\{}\\{}", 'C', "Users", "SecretUser");
        record_exit_reason(
            ExitReason::SessionOpenError,
            ExitReason::SessionOpenError.default_exit_code(),
            &format!("failed reading {win_home}\\Data"),
        );
        let first_json = fs::read_to_string(&exit_path).expect("read session_open_error json");
        assert!(first_json.contains("\"reason\": \"session_open_error\""));
        assert!(first_json.contains("\"exit_code\": 1"));
        assert!(first_json.contains("\"last_stage\": \"first_frame_done\""));
        assert!(first_json.contains("\"detail\": \"failed reading <HOME>\\\\Data\""));
        assert!(!first_json.contains("SecretUser"));

        // Recording Panic locks the exit reason so a subsequent CleanExit cannot overwrite it.
        set_stage("renderer_init_begin");
        record_exit_reason(
            ExitReason::Panic,
            ExitReason::Panic.default_exit_code(),
            "driver crash at src/app.rs:99:5",
        );
        record_exit_reason(ExitReason::CleanExit, 0, "late shutdown");

        let locked_json = fs::read_to_string(&exit_path).expect("read panic json");
        assert!(locked_json.contains("\"reason\": \"panic\""));
        assert!(locked_json.contains("\"exit_code\": 101"));
        assert!(locked_json.contains("\"last_stage\": \"renderer_init_begin\""));
        assert!(locked_json.contains("\"detail\": \"driver crash at src/app.rs:99:5\""));
        assert!(!locked_json.contains("clean_exit"));
        assert!(!locked_json.contains("late shutdown"));

        // `set_exit_reason_file(Some(...))` updates the destination after a fresh `init_process`.
        let override_path = dir.join("override_exit.json");
        init_process(None);
        assert_eq!(current_stage(), "startup");
        set_exit_reason_file(Some(override_path.clone()));
        record_exit_reason(ExitReason::CleanExit, 0, "");
        let clean_json = fs::read_to_string(&override_path).expect("read override json");
        assert!(clean_json.contains("\"reason\": \"clean_exit\""));
        assert!(clean_json.contains("\"exit_code\": 0"));
        assert!(clean_json.contains("\"last_stage\": \"startup\""));

        // Reset global state so no temp path lingers after test completion.
        init_process(None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn try_lock_and_panic_hook_helper_degrade_without_deadlock_when_lock_is_held() {
        let _guard = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = unique_temp_dir("reentrant_panic");
        let exit_path = dir.join("exit_reason.json");
        let flight_path = dir.join("flight_recorder.log");

        init_process(Some(exit_path.clone()));
        register_flight_log_path(flight_path.clone());
        set_stage("mid_stage_update");

        let held = lock_lifecycle();
        assert!(try_lock_lifecycle().is_none());
        assert!(!record_panic_from_hook("oom while holding lifecycle lock"));
        assert!(!exit_path.exists());
        assert!(!flight_path.exists());
        drop(held);

        assert!(try_lock_lifecycle().is_some());
        assert!(record_panic_from_hook(
            "panic after lock release at src/app.rs:12:3"
        ));
        let json = fs::read_to_string(&exit_path).expect("read panic exit report");
        assert!(json.contains("\"reason\": \"panic\""));
        assert!(json.contains("\"last_stage\": \"mid_stage_update\""));
        let log = fs::read_to_string(&flight_path).expect("read panic flight log");
        assert!(log.contains("panic panic after lock release at src/app.rs:12:3"));

        init_process(None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_panic_to_flight_log_with_env_redacts_explicit_env_paths() {
        let dir = unique_temp_dir("flight_env_redact");
        let log_path = dir.join("flight_recorder.log");
        let env_paths = vec![
            (r"D:\CustomRoot\PrivateUser".to_owned(), "<HOME>"),
            ("/opt/custom/sandbox/app".to_owned(), "<SANDBOX>"),
        ];
        append_panic_to_flight_log_with_env(
            &log_path,
            r"boom at D:\CustomRoot\PrivateUser\cfg and /opt/custom/sandbox/app/save",
            None,
            &env_paths,
        )
        .expect("append panic with env paths");
        let log = fs::read_to_string(&log_path).expect("read flight log");
        assert!(log.contains(r"<HOME>\cfg"), "missing HOME token: {log}");
        assert!(
            log.contains("<SANDBOX>/save"),
            "missing SANDBOX token: {log}"
        );
        assert!(!log.contains("PrivateUser"));
        assert!(!log.contains("/opt/custom/sandbox/app"));
        let _ = fs::remove_dir_all(&dir);
    }
}
