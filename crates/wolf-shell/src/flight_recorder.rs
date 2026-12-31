//! Sanitized ring-buffered crash flight recorder matching the `v0.1.5` protocol.
//!
//! Persists at most 32 entries and 8 KiB UTF-8 to `flight_recorder.log`. On the next
//! startup, if the previous log lacks a `[clean_exit]` marker, it is preserved to
//! `last_crash_flight.log` before the new session begins.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::config::write_text_atomic;

/// Maximum number of retained entries in the ring buffer.
pub const MAX_ENTRIES: usize = 32;

/// Maximum serialized UTF-8 payload size in bytes (8 KiB).
pub const MAX_BYTES: usize = 8192;

/// Maximum bytes read from the tail of an existing flight or crash log on startup (64 KiB).
pub const MAX_STARTUP_LOG_READ_BYTES: usize = 64 * 1024;

/// Minimum interval between disk flushes for non-critical high-frequency events.
pub const FLUSH_THROTTLE_INTERVAL: Duration = Duration::from_millis(500);

/// Active session flight log filename.
pub const FLIGHT_LOG_FILENAME: &str = "flight_recorder.log";

/// Preserved snapshot filename when an unclean previous exit is detected.
pub const LAST_CRASH_FILENAME: &str = "last_crash_flight.log";

/// Marker token identifying a graceful shutdown line.
pub const CLEAN_EXIT_MARKER: &str = "[clean_exit]";

/// Ring-buffered, privacy-sanitized lifecycle flight recorder.
#[derive(Debug)]
pub struct CrashFlightRecorder {
    dir: PathBuf,
    entries: VecDeque<String>,
    started_at: Instant,
    username: Option<String>,
    env_paths: Vec<(String, &'static str)>,
    had_unclean_exit: bool,
    last_crash_log: Option<String>,
    clean_exit_recorded: bool,
    persistence_enabled: bool,
    last_flush_at: Option<Instant>,
    flush_interval: Duration,
    dirty: bool,
}

impl CrashFlightRecorder {
    /// Starts a new flight-recorder session in `dir`, detecting OS username and common
    /// profile/temp directory environment paths for log sanitization.
    ///
    /// If `dir/flight_recorder.log` already exists without a trailing clean-shutdown
    /// marker, its sanitized contents are preserved to `dir/last_crash_flight.log`.
    /// When disk initialization or writes fail (e.g. read-only directory or `ENOSPC`),
    /// the recorder degrades to an in-memory ring buffer instead of failing startup.
    pub fn begin_session(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let username = detect_os_username();
        let env_paths = detect_sensitive_env_paths();
        Self::begin_session_with_username_and_env(dir, username, env_paths)
    }

    /// Starts a new session with an explicit username override (useful for tests).
    pub fn begin_session_with_username(
        dir: impl Into<PathBuf>,
        username: Option<String>,
    ) -> io::Result<Self> {
        Self::begin_session_with_username_and_env(dir, username, Vec::new())
    }

    /// Creates an in-memory-only flight recorder that never performs disk I/O.
    #[must_use]
    pub fn new_memory_only(dir: impl Into<PathBuf>) -> Self {
        let mut recorder = Self {
            dir: dir.into(),
            entries: VecDeque::with_capacity(MAX_ENTRIES),
            started_at: Instant::now(),
            username: detect_os_username(),
            env_paths: detect_sensitive_env_paths(),
            had_unclean_exit: false,
            last_crash_log: None,
            clean_exit_recorded: false,
            persistence_enabled: false,
            last_flush_at: None,
            flush_interval: FLUSH_THROTTLE_INTERVAL,
            dirty: false,
        };
        recorder.record_boot();
        recorder
    }

    /// Starts a new session with explicit username and environment-path overrides.
    ///
    /// Disk I/O errors during directory creation, crash-log archiving, or initial write
    /// log a warning to stderr and degrade the session to memory-only mode instead of
    /// returning a fatal error.
    pub fn begin_session_with_username_and_env(
        dir: impl Into<PathBuf>,
        username: Option<String>,
        mut env_paths: Vec<(String, &'static str)>,
    ) -> io::Result<Self> {
        env_paths.retain(|(path, _)| is_meaningful_env_path(path));
        env_paths.sort_by_key(|a| std::cmp::Reverse(a.0.len()));

        let dir = dir.into();
        let mut persistence_enabled = ensure_non_symlink_log_dir(&dir);
        if !persistence_enabled {
            eprintln!(
                "[wolf-shell] flight recorder directory unavailable or linked: {}; degrading to memory-only mode",
                dir.display()
            );
        }

        let flight_path = dir.join(FLIGHT_LOG_FILENAME);
        let crash_path = dir.join(LAST_CRASH_FILENAME);

        let mut had_unclean_exit = false;
        let mut last_crash_log = None;

        if persistence_enabled && is_regular_log_file(&flight_path) {
            if let Ok(prev_raw) = read_log_tail_lossy(&flight_path, MAX_STARTUP_LOG_READ_BYTES) {
                let last_line = last_non_empty_line(&prev_raw);
                if let Some(line) = last_line {
                    if !has_clean_exit_marker(line) {
                        had_unclean_exit = true;
                        let sanitized =
                            sanitize_multiline_with_env(&prev_raw, username.as_deref(), &env_paths);
                        if !sanitized.is_empty() {
                            last_crash_log = Some(sanitized.clone());
                            if persistence_enabled {
                                if let Err(err) = write_flight_file(&crash_path, &sanitized) {
                                    eprintln!(
                                        "[wolf-shell] flight recorder failed to archive crash log: {:?}; degrading to memory-only mode",
                                        err.kind()
                                    );
                                    persistence_enabled = false;
                                }
                            }
                        }
                    }
                }
            }
        }

        if persistence_enabled && last_crash_log.is_none() && is_regular_log_file(&crash_path) {
            if let Ok(saved_raw) = read_log_tail_lossy(&crash_path, MAX_STARTUP_LOG_READ_BYTES) {
                let sanitized =
                    sanitize_multiline_with_env(&saved_raw, username.as_deref(), &env_paths);
                if !sanitized.is_empty() {
                    last_crash_log = Some(sanitized);
                }
            }
        }

        let mut recorder = Self {
            dir,
            entries: VecDeque::with_capacity(MAX_ENTRIES),
            started_at: Instant::now(),
            username,
            env_paths,
            had_unclean_exit,
            last_crash_log,
            clean_exit_recorded: false,
            persistence_enabled,
            last_flush_at: None,
            flush_interval: FLUSH_THROTTLE_INTERVAL,
            dirty: false,
        };
        recorder.record_boot();
        Ok(recorder)
    }

    fn record_boot(&mut self) {
        let identity = crate::perf_stats::diagnostic_build_identity(option_env!("IMOUTO_BUILD_ID"));
        let version = identity
            .map(|(_, version)| version)
            .or_else(|| crate::perf_stats::diagnostic_version(env!("CARGO_PKG_VERSION")))
            .unwrap_or("unknown");
        let commit = identity.map_or("unknown", |(commit, _)| commit);
        self.record(&format!(
            "[boot] session started version={version} commit={commit} platform={}",
            std::env::consts::OS
        ));
    }

    /// Appends a timestamped, sanitized event and flushes to disk immediately for
    /// critical lifecycle milestones or when the flush-throttle interval has elapsed.
    ///
    /// Once [`Self::mark_clean_exit`] has completed, further events are ignored so a
    /// late lifecycle callback cannot append after `[clean_exit]`.
    pub fn record(&mut self, event: &str) {
        if self.clean_exit_recorded {
            return;
        }
        let critical = is_critical_event(event);
        self.record_buffered(event);
        if !self.persistence_enabled {
            return;
        }
        let interval_elapsed = self
            .last_flush_at
            .is_none_or(|last| last.elapsed() >= self.flush_interval);
        if critical || self.clean_exit_recorded || interval_elapsed {
            self.flush_best_effort();
        }
    }

    /// Appends a timestamped, sanitized event to the in-memory ring without flushing.
    pub fn record_buffered(&mut self, event: &str) {
        if self.clean_exit_recorded {
            return;
        }
        let line = self.format_entry(event);
        if has_clean_exit_marker(&line) {
            self.clean_exit_recorded = true;
        }
        self.push_capped(line);
        self.dirty = true;
    }

    /// Records the clean-shutdown marker and flushes all buffered entries to disk. Idempotent.
    pub fn mark_clean_exit(&mut self) {
        if self.clean_exit_recorded {
            if self.dirty {
                self.flush_best_effort();
            }
            return;
        }
        self.clean_exit_recorded = true;
        let uptime = self.started_at.elapsed().as_secs_f64();
        let utc = format_utc_now();
        // Protocol frame header and static marker carry no user data and must never be
        // passed through username substitution.
        let line = format!("{utc} +{uptime:.1}s {CLEAN_EXIT_MARKER} graceful");
        self.push_capped(line);
        self.dirty = true;
        self.flush_best_effort();
    }

    /// Atomically writes the current ring buffer to `flight_recorder.log`.
    ///
    /// Returns `Ok(())` without disk I/O when degraded to memory-only mode.
    pub fn flush(&mut self) -> io::Result<()> {
        if !self.persistence_enabled {
            return Ok(());
        }
        let payload = self.serialized();
        if payload.is_empty() {
            self.dirty = false;
            return Ok(());
        }
        write_flight_file(&self.flight_log_path(), &payload)?;
        self.last_flush_at = Some(Instant::now());
        self.dirty = false;
        Ok(())
    }

    fn flush_best_effort(&mut self) {
        if !self.persistence_enabled {
            return;
        }
        if let Err(err) = self.flush() {
            eprintln!(
                "[wolf-shell] flight recorder write failed: {:?}; degrading to memory-only mode",
                err.kind()
            );
            self.persistence_enabled = false;
        }
    }

    /// Returns whether disk persistence is active (`false` when degraded to memory-only).
    #[must_use]
    pub const fn is_persistence_enabled(&self) -> bool {
        self.persistence_enabled
    }

    /// Returns whether buffered entries are awaiting a throttled disk flush.
    #[must_use]
    pub const fn has_pending_flush(&self) -> bool {
        self.dirty && self.persistence_enabled
    }

    /// Returns whether the previous session ended without a clean-shutdown marker.
    #[must_use]
    pub const fn had_unclean_exit(&self) -> bool {
        self.had_unclean_exit
    }

    /// Returns the preserved crash snapshot, if any.
    #[must_use]
    pub fn last_crash_log(&self) -> Option<&str> {
        self.last_crash_log.as_deref()
    }

    /// Returns the in-memory ring entries.
    #[must_use]
    pub fn entries(&self) -> &VecDeque<String> {
        &self.entries
    }

    /// Path to the active `flight_recorder.log`.
    #[must_use]
    pub fn flight_log_path(&self) -> PathBuf {
        self.dir.join(FLIGHT_LOG_FILENAME)
    }

    /// Path to `last_crash_flight.log`.
    #[must_use]
    pub fn last_crash_path(&self) -> PathBuf {
        self.dir.join(LAST_CRASH_FILENAME)
    }

    /// Serializes the ring buffer into a newline-terminated string guaranteed to be
    /// `<= MAX_BYTES` UTF-8 bytes and `<= MAX_ENTRIES` lines.
    #[must_use]
    pub fn serialized(&self) -> String {
        cap_lines_to_bytes(self.entries.iter().map(String::as_str), MAX_BYTES)
    }

    fn format_entry(&self, event: &str) -> String {
        let uptime = self.started_at.elapsed().as_secs_f64();
        let utc = format_utc_now();
        let trimmed = event.trim_start();
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, CLEAN_EXIT_MARKER) {
            let clean_rest =
                sanitize_line_with_env_paths(rest, self.username.as_deref(), &self.env_paths);
            if clean_rest.is_empty() {
                return format!("{utc} +{uptime:.1}s {CLEAN_EXIT_MARKER}");
            }
            return format!("{utc} +{uptime:.1}s {CLEAN_EXIT_MARKER} {clean_rest}");
        }
        // Only sanitize the event detail; never run substitution over the timestamp header.
        let clean = sanitize_line_with_env_paths(event, self.username.as_deref(), &self.env_paths);
        format!("{utc} +{uptime:.1}s {clean}")
    }

    fn push_capped(&mut self, line: String) {
        self.entries.push_back(line);
        while self.entries.len() > MAX_ENTRIES {
            self.entries.pop_front();
        }
        // Enforce the 8 KiB serialized byte cap eagerly on the ring buffer itself.
        while self.entries.len() > 1 && serialized_byte_len(&self.entries) > MAX_BYTES {
            self.entries.pop_front();
        }
        if self.entries.len() == 1 && serialized_byte_len(&self.entries) > MAX_BYTES {
            if let Some(only) = self.entries.front_mut() {
                truncate_utf8_to_bytes(only, MAX_BYTES - 1);
            }
        }
    }
}

/// Redacts OS usernames, Windows/Unix home directory paths, mobile sandbox paths,
/// and environment variable leaks from a single log line.
#[must_use]
pub fn sanitize_line(raw: &str, username: Option<&str>) -> String {
    sanitize_line_with_env_paths(raw, username, &[])
}

/// Redacts explicit environment directory prefixes in addition to the rules applied by
/// [`sanitize_line`].
#[must_use]
pub fn sanitize_line_with_env_paths(
    raw: &str,
    username: Option<&str>,
    env_paths: &[(String, &'static str)],
) -> String {
    let single_line = raw.replace(['\r', '\n'], " ");
    let mut out = single_line.trim().to_owned();
    let trimmed_user = username.map(str::trim).filter(|u| !u.is_empty());

    out = redact_env_assignments(&out, trimmed_user, env_paths);
    out = redact_explicit_env_paths(&out, env_paths);
    out = redact_user_paths(&out, trimmed_user);
    out = redact_sandbox_paths(&out);
    if let Some(user) = trimmed_user {
        out = replace_username_bounded(&out, user, "<USER>");
    }
    out
}

fn detect_os_username() -> Option<String> {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .or_else(|_| std::env::var("LOGNAME"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub(crate) fn detect_sensitive_env_paths() -> Vec<(String, &'static str)> {
    const VARS: [(&str, &str); 6] = [
        ("APPDATA", "<APPDATA>"),
        ("LOCALAPPDATA", "<APPDATA>"),
        ("TEMP", "<TEMP>"),
        ("TMP", "<TEMP>"),
        ("USERPROFILE", "<HOME>"),
        ("HOME", "<HOME>"),
    ];
    let mut paths = Vec::new();
    for (var, token) in VARS {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim().trim_end_matches(['/', '\\']);
            if is_meaningful_env_path(trimmed) {
                paths.push((trimmed.to_owned(), token));
            }
        }
    }
    paths.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    paths
}

fn is_meaningful_env_path(path: &str) -> bool {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    if trimmed.len() < 4 {
        return false;
    }
    // Reject bare roots like `C:` or `/tmp`? Keep `/tmp` excluded only if len < 4, and
    // require at least one path separator so plain words cannot be misclassified.
    trimmed.contains('/') || trimmed.contains('\\')
}

fn is_link_meta(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || crate::config::is_symlink_or_reparse_meta(meta)
}

fn ensure_non_symlink_log_dir(dir: &Path) -> bool {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if is_link_meta(&meta) || !meta.is_dir() {
                return false;
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if fs::create_dir_all(dir).is_err() {
                return false;
            }
        }
        Err(_) => return false,
    }
    match fs::symlink_metadata(dir) {
        Ok(meta) => !is_link_meta(&meta) && meta.is_dir(),
        Err(_) => false,
    }
}

fn is_regular_log_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && !is_link_meta(&meta))
}

fn write_flight_file(target: &Path, content: &str) -> io::Result<()> {
    match fs::symlink_metadata(target) {
        Ok(meta) => {
            if is_link_meta(&meta) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "refusing to write flight log through symlink: {}",
                        target.display()
                    ),
                ));
            }
            if meta.is_dir() {
                return Err(io::Error::other(format!(
                    "flight log target is a directory: {}",
                    target.display()
                )));
            }
            if !meta.is_file() {
                return Err(io::Error::other(format!(
                    "flight log target is not a regular file: {}",
                    target.display()
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        let meta = fs::symlink_metadata(parent)?;
        if is_link_meta(&meta) || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to write flight log under linked or non-directory parent: {}",
                    parent.display()
                ),
            ));
        }
    }
    write_text_atomic(target, content)
}

fn has_clean_exit_marker(line: &str) -> bool {
    line.to_ascii_lowercase().contains(CLEAN_EXIT_MARKER)
}

fn starts_with_event_token(tag: &str, token: &str) -> bool {
    let Some(rest) = tag.strip_prefix(token) else {
        return false;
    };
    rest.is_empty()
        || rest.starts_with(' ')
        || rest.starts_with(']')
        || rest.starts_with('_')
        || rest.starts_with('=')
        || rest.starts_with(':')
}

fn is_critical_event(event: &str) -> bool {
    let trimmed = event.trim_start();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let tag = lower.strip_prefix('[').unwrap_or(&lower);
    const CRITICAL_TOKENS: &[&str] = &[
        "boot",
        "open",
        "game_data_loaded",
        "font_loaded",
        "audio_init_done",
        "boot_done",
        "window_created",
        "first_frame_done",
        "pause",
        "shutdown",
        "clean_exit",
        "panic",
        "error",
        "crash",
        "save",
        "load",
        "loaded",
        "bg_resume",
    ];
    if CRITICAL_TOKENS
        .iter()
        .any(|token| starts_with_event_token(tag, token))
    {
        return true;
    }
    if tag.starts_with("renderer_init_") {
        return true;
    }
    const CRITICAL_KEYWORDS: &[&str] = &[
        "device_lost_",
        "[clean_exit]",
        "panic",
        "error",
        "crash",
        "failed",
        "corrupt",
    ];
    CRITICAL_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn last_non_empty_line(raw: &str) -> Option<&str> {
    raw.lines().rev().map(str::trim).find(|l| !l.is_empty())
}

fn sanitize_multiline_with_env(
    raw: &str,
    username: Option<&str>,
    env_paths: &[(String, &'static str)],
) -> String {
    let mut lines: VecDeque<String> = VecDeque::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let clean = if let Some((header, detail)) = split_timestamp_header(trimmed) {
            let sanitized_detail = sanitize_line_with_env_paths(detail, username, env_paths);
            if sanitized_detail.is_empty() {
                header.to_owned()
            } else {
                format!("{header} {sanitized_detail}")
            }
        } else {
            sanitize_line_with_env_paths(trimmed, username, env_paths)
        };
        if !clean.is_empty() {
            lines.push_back(clean);
            while lines.len() > MAX_ENTRIES {
                lines.pop_front();
            }
        }
    }
    cap_lines_to_bytes(lines.iter().map(String::as_str), MAX_BYTES)
}

/// Splits a canonical `YYYY-MM-DDTHH:MM:SSZ +N.Ns <detail>` prefix so re-sanitizing an
/// existing log file never corrupts its timestamp header.
fn split_timestamp_header(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    if bytes.len() < 24
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[19] != b'Z'
        || bytes[20] != b' '
        || bytes[21] != b'+'
    {
        return None;
    }
    let after_plus = &line[22..];
    let s_pos = after_plus.find("s ")?;
    let uptime_part = &after_plus[..s_pos];
    if uptime_part.is_empty() || !uptime_part.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let header_end = 22 + s_pos + 1;
    let detail_start = header_end + 1;
    Some((&line[..header_end], &line[detail_start..]))
}

fn redact_explicit_env_paths(input: &str, env_paths: &[(String, &'static str)]) -> String {
    if env_paths.is_empty() {
        return input.to_owned();
    }
    let mut out = input.to_owned();
    for (raw_path, token) in env_paths {
        let normalized = raw_path.trim().trim_end_matches(['/', '\\']);
        if !is_meaningful_env_path(normalized) {
            continue;
        }
        out = replace_path_prefix(&out, normalized, token);
        // Also match forward-slash representation of Windows env paths.
        if normalized.contains('\\') {
            let slash_variant = normalized.replace('\\', "/");
            out = replace_path_prefix(&out, &slash_variant, token);
        }
    }
    out
}

fn replace_path_prefix(input: &str, prefix: &str, replacement: &str) -> String {
    if prefix.is_empty() {
        return input.to_owned();
    }
    let nb = prefix.as_bytes();
    let ib = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < ib.len() {
        // ASCII bytes (< 0x80) never appear inside UTF-8 multibyte sequences, so comparing
        // at a char boundary with `eq_ignore_ascii_case` matches ASCII case-insensitively
        // and non-ASCII scalar values exactly, guaranteeing `end` is a char boundary.
        if i + nb.len() <= ib.len() && ib[i..i + nb.len()].eq_ignore_ascii_case(nb) {
            let end = i + nb.len();
            let boundary_ok = end == ib.len() || is_segment_stop(ib[end]);
            if boundary_ok {
                out.push_str(replacement);
                i = end;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn serialized_byte_len(entries: &VecDeque<String>) -> usize {
    entries.iter().map(|s| s.len() + 1).sum()
}

fn cap_lines_to_bytes<'a, I>(iter: I, max_bytes: usize) -> String
where
    I: IntoIterator<Item = &'a str>,
{
    if max_bytes <= 1 {
        return String::new();
    }
    let mut lines: Vec<&str> = iter.into_iter().filter(|l| !l.is_empty()).collect();
    if lines.len() > MAX_ENTRIES {
        lines.drain(0..lines.len() - MAX_ENTRIES);
    }
    if lines.is_empty() {
        return String::new();
    }

    let mut start = 0usize;
    let mut total: usize = lines.iter().map(|l| l.len() + 1).sum();
    while total > max_bytes && start + 1 < lines.len() {
        total -= lines[start].len() + 1;
        start += 1;
    }

    if start + 1 == lines.len() && total > max_bytes {
        let mut single = lines[start].to_owned();
        truncate_utf8_to_bytes(&mut single, max_bytes - 1);
        if single.is_empty() {
            return String::new();
        }
        single.push('\n');
        return single;
    }

    let mut out = String::with_capacity(total);
    for line in &lines[start..] {
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn truncate_utf8_to_bytes(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

/// Redacts Windows drive/UNC/MSYS user directories and Unix user home prefixes
/// with `<HOME>` (and non-user UNC `\\<server>\<share>` prefixes with `<UNC>`).
fn redact_user_paths(input: &str, username: Option<&str>) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        if let Some(end) = non_file_url_end(bytes, i) {
            out.push_str(&input[i..end]);
            i = end;
            continue;
        }

        // Case 0: Windows UNC (`\\<server>\<share>`, `//<server>/<share>`,
        // `\\?\UNC\<server>\<share>`) and device-prefixed drive user profiles
        // (`\\?\<drive>:\Users\<user>`, `\\.\<drive>:\Users\<user>`).
        if let Some((end, token)) = match_unc_or_device_prefix(bytes, i, username) {
            out.push_str(token);
            i = end;
            continue;
        }

        // Case 1: Windows drive-rooted user profile prefix (`<drive>:\Users\<user>`).
        if i + 9 <= len
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && is_path_sep(bytes[i + 2])
            && starts_with_ignore_ascii_case(&bytes[i + 3..], b"users")
            && is_path_sep(bytes[i + 8])
        {
            if let Some(end) = consume_user_segment(bytes, i + 9, bytes[i + 8], username) {
                out.push_str("<HOME>");
                i = end;
                continue;
            }
        }

        // Case 2: MSYS / Git-Bash `/c/Users/<user>`.
        if i + 9 <= len
            && bytes[i] == b'/'
            && bytes[i + 1].is_ascii_alphabetic()
            && bytes[i + 2] == b'/'
            && starts_with_ignore_ascii_case(&bytes[i + 3..], b"users")
            && is_path_sep(bytes[i + 8])
        {
            if let Some(end) = consume_user_segment(bytes, i + 9, bytes[i + 8], username) {
                out.push_str("<HOME>");
                i = end;
                continue;
            }
        }

        // Case 3: Rooted `/Users/<user>` or `\Users\<user>` (case-insensitive `Users`).
        if i + 7 <= len
            && is_path_sep(bytes[i])
            && starts_with_ignore_ascii_case(&bytes[i + 1..], b"users")
            && is_path_sep(bytes[i + 6])
        {
            if let Some(end) = consume_user_segment(bytes, i + 7, bytes[i + 6], username) {
                out.push_str("<HOME>");
                i = end;
                continue;
            }
        }

        // Case 4: Linux `/home/<user>`.
        if i + 6 <= len
            && bytes[i] == b'/'
            && starts_with_ignore_ascii_case(&bytes[i + 1..], b"home")
            && is_path_sep(bytes[i + 5])
        {
            if let Some(end) = consume_user_segment(bytes, i + 6, bytes[i + 5], username) {
                out.push_str("<HOME>");
                i = end;
                continue;
            }
        }

        // Copy one UTF-8 scalar value.
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Non-`file:` `scheme://` URLs are copied verbatim so `/Users/<user>` or `/home/<user>`
/// inside URL paths/query strings are not mistaken for local paths. `file://` URLs keep
/// flowing through local path cases so `file://` URLs containing a local user path still redact.
fn non_file_url_end(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || !bytes[start].is_ascii_alphabetic() {
        return None;
    }
    if start > 0 {
        let prev = bytes[start - 1];
        if prev.is_ascii_alphanumeric() || matches!(prev, b'+' | b'.' | b'-') {
            return None;
        }
    }

    let mut scheme_end = start + 1;
    while scheme_end < bytes.len()
        && (bytes[scheme_end].is_ascii_alphanumeric()
            || matches!(bytes[scheme_end], b'+' | b'.' | b'-'))
    {
        scheme_end += 1;
    }
    if scheme_end + 3 > bytes.len() || &bytes[scheme_end..scheme_end + 3] != b"://" {
        return None;
    }
    if bytes[start..scheme_end].eq_ignore_ascii_case(b"file") {
        return None;
    }

    let mut end = scheme_end + 3;
    while end < bytes.len() {
        let b = bytes[end];
        if b.is_ascii_whitespace()
            || b.is_ascii_control()
            || matches!(
                b,
                b'"' | b'\'' | b'<' | b'>' | b'(' | b')' | b'[' | b']' | b',' | b';'
            )
        {
            break;
        }
        end += 1;
    }
    Some(end)
}

fn read_log_tail_lossy(path: &Path, max_bytes: usize) -> io::Result<String> {
    if !is_regular_log_file(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to read linked or non-regular flight log: {}",
                path.display()
            ),
        ));
    }
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let max_u64 = max_bytes as u64;
    let truncated = len > max_u64;
    if truncated {
        file.seek(SeekFrom::End(-(max_bytes as i64)))?;
    }
    let mut buf = Vec::with_capacity(len.min(max_u64) as usize);
    file.take(max_u64).read_to_end(&mut buf)?;

    let mut slice = buf.as_slice();
    if truncated {
        // Advance past any partial UTF-8 lead/continuation bytes and discard the
        // truncated opening line when a newline boundary exists inside the tail.
        if let Some(nl_pos) = slice.iter().position(|&b| b == b'\n') {
            slice = &slice[nl_pos + 1..];
        } else {
            while let Some(&b) = slice.first() {
                if (b & 0b1100_0000) == 0b1000_0000 {
                    slice = &slice[1..];
                } else {
                    break;
                }
            }
        }
    }
    Ok(String::from_utf8_lossy(slice).into_owned())
}

/// Redacts Android sandbox prefixes (`/data/user/<n>/<pkg>`, `/data/data/<pkg>`,
/// `/storage/emulated/<n>`) and iOS / CoreSimulator container UUID prefixes.
fn redact_sandbox_paths(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    const IOS_CONTAINER_PREFIXES: &[&[u8]] = &[
        b"/private/var/mobile/Containers/Data/Application/",
        b"/private/var/mobile/Containers/Bundle/Application/",
        b"/var/mobile/Containers/Data/Application/",
        b"/var/mobile/Containers/Bundle/Application/",
        b"/private/var/containers/Bundle/Application/",
        b"/var/containers/Bundle/Application/",
    ];

    while i < len {
        if let Some(prefix) = IOS_CONTAINER_PREFIXES
            .iter()
            .copied()
            .find(|p| starts_with_ignore_ascii_case(&bytes[i..], p))
        {
            if let Some(end) = consume_segment_after_sep(bytes, i + prefix.len()) {
                out.push_str("<SANDBOX>");
                i = end;
                continue;
            }
        }
        // iOS Simulator paths: `.../CoreSimulator/Devices/<device-uuid>/data/Containers/{Data,Bundle}/Application/<app-uuid>`
        // or `.../CoreSimulator/Devices/<device-uuid>`.
        if starts_with_ignore_ascii_case(&bytes[i..], b"/CoreSimulator/Devices/") {
            if let Some(after_dev) =
                consume_segment_after_sep(bytes, i + "/CoreSimulator/Devices/".len())
            {
                let mut end = after_dev;
                for container_mid in [
                    b"/data/Containers/Data/Application/".as_slice(),
                    b"/data/Containers/Bundle/Application/".as_slice(),
                ] {
                    if starts_with_ignore_ascii_case(&bytes[after_dev..], container_mid) {
                        if let Some(after_app) =
                            consume_segment_after_sep(bytes, after_dev + container_mid.len())
                        {
                            end = after_app;
                        }
                        break;
                    }
                }
                out.push_str("<SANDBOX>");
                i = end;
                continue;
            }
        }
        if starts_with_ignore_ascii_case(&bytes[i..], b"/storage/emulated/") {
            if let Some(end) = consume_segment_after_sep(bytes, i + "/storage/emulated/".len()) {
                out.push_str("<SANDBOX>");
                i = end;
                continue;
            }
        }
        if starts_with_ignore_ascii_case(&bytes[i..], b"/data/data/") {
            if let Some(end) = consume_segment_after_sep(bytes, i + "/data/data/".len()) {
                out.push_str("<SANDBOX>");
                i = end;
                continue;
            }
        }
        if starts_with_ignore_ascii_case(&bytes[i..], b"/data/user/") {
            if let Some(after_uid) = consume_segment_after_sep(bytes, i + "/data/user/".len()) {
                if after_uid < len && bytes[after_uid] == b'/' {
                    if let Some(end) = consume_segment_after_sep(bytes, after_uid + 1) {
                        out.push_str("<SANDBOX>");
                        i = end;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Redacts `USERNAME=...`, `USER=...`, `LOGNAME=...`, `USERPROFILE=...`, `HOME=...`,
/// `HOMEPATH=...`, `APPDATA=...`, `LOCALAPPDATA=...`, `TEMP=...`, and `TMP=...`
/// assignments.
fn redact_env_assignments(
    input: &str,
    username: Option<&str>,
    env_paths: &[(String, &'static str)],
) -> String {
    // Normalize known paths inside the value first so unquoted values with spaces (e.g.
    // `USERPROFILE=<drive>:\Users\<name>` or `APPDATA=<drive>:\Users\<name>\AppData\Roaming`)
    // collapse into single whitespace-free tokens before assignment scanning.
    let pre = redact_user_paths(&redact_explicit_env_paths(input, env_paths), username);
    let bytes = pre.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    const PREFIXES: [&[u8]; 10] = [
        b"LOCALAPPDATA=",
        b"USERPROFILE=",
        b"USERNAME=",
        b"HOMEPATH=",
        b"APPDATA=",
        b"LOGNAME=",
        b"HOME=",
        b"TEMP=",
        b"USER=",
        b"TMP=",
    ];

    while i < len {
        let at_word_start =
            i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if at_word_start {
            let matched = PREFIXES
                .into_iter()
                .find(|prefix| starts_with_ignore_ascii_case(&bytes[i..], prefix));
            if let Some(prefix) = matched {
                let mut end = i + prefix.len();
                if end < len && (bytes[end] == b'"' || bytes[end] == b'\'') {
                    let quote = bytes[end];
                    end += 1;
                    while end < len && bytes[end] != quote {
                        end += 1;
                    }
                    if end < len {
                        end += 1;
                    }
                } else if let Some(user) = username {
                    if let Some(after_user) = match_username_at(bytes, end, user) {
                        end = after_user;
                    } else {
                        while end < len && !bytes[end].is_ascii_whitespace() {
                            end += 1;
                        }
                    }
                } else {
                    while end < len && !bytes[end].is_ascii_whitespace() {
                        end += 1;
                    }
                }
                out.push_str("<ENV>");
                i = end;
                continue;
            }
        }
        let ch = pre[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_path_sep(b: u8) -> bool {
    b == b'/' || b == b'\\'
}

fn can_start_unc(bytes: &[u8], i: usize, sep: u8) -> bool {
    if i == 0 {
        return true;
    }
    let prev = bytes[i - 1];
    if prev.is_ascii_whitespace()
        || matches!(
            prev,
            b'"' | b'\'' | b'=' | b'(' | b'[' | b'{' | b'<' | b',' | b';'
        )
    {
        return true;
    }
    // Allow `label:\\server\share` for backslash UNC while rejecting drive prefixes
    // (`<drive>:\\...`) and all `scheme://` URL prefixes.
    if sep == b'\\' && prev == b':' {
        let is_drive_colon = i >= 2
            && bytes[i - 2].is_ascii_alphabetic()
            && (i == 2 || !bytes[i - 3].is_ascii_alphanumeric());
        return !is_drive_colon;
    }
    false
}

fn is_unc_segment_stop(b: u8) -> bool {
    is_segment_stop(b) || b.is_ascii_control() || matches!(b, b')' | b']' | b'}' | b'?' | b'*')
}

fn consume_unc_segment(bytes: &[u8], start: usize) -> Option<usize> {
    let mut end = start;
    while end < bytes.len() && !is_unc_segment_stop(bytes[end]) {
        end += 1;
    }
    (end > start).then_some(end)
}

fn match_unc_or_device_prefix(
    bytes: &[u8],
    start: usize,
    username: Option<&str>,
) -> Option<(usize, &'static str)> {
    let len = bytes.len();
    if start + 2 >= len || !is_path_sep(bytes[start]) || bytes[start + 1] != bytes[start] {
        return None;
    }
    let sep = bytes[start];
    if !can_start_unc(bytes, start, sep) {
        return None;
    }

    // Windows extended/device prefixes (`\\?\` and `\\.\`, plus forward-slash variants).
    if start + 4 <= len
        && (bytes[start + 2] == b'?' || bytes[start + 2] == b'.')
        && is_path_sep(bytes[start + 3])
    {
        let dev_rest = start + 4;
        if dev_rest + 4 <= len
            && starts_with_ignore_ascii_case(&bytes[dev_rest..], b"unc")
            && is_path_sep(bytes[dev_rest + 3])
        {
            return match_unc_server_share(bytes, dev_rest + 4, username);
        }
        if dev_rest + 9 <= len
            && bytes[dev_rest].is_ascii_alphabetic()
            && bytes[dev_rest + 1] == b':'
            && is_path_sep(bytes[dev_rest + 2])
            && starts_with_ignore_ascii_case(&bytes[dev_rest + 3..], b"users")
            && is_path_sep(bytes[dev_rest + 8])
        {
            if let Some(end) =
                consume_user_segment(bytes, dev_rest + 9, bytes[dev_rest + 8], username)
            {
                return Some((end, "<HOME>"));
            }
        }
        return None;
    }

    match_unc_server_share(bytes, start + 2, username)
}

fn match_unc_server_share(
    bytes: &[u8],
    server_start: usize,
    username: Option<&str>,
) -> Option<(usize, &'static str)> {
    let len = bytes.len();
    let server_end = consume_unc_segment(bytes, server_start)?;
    let server = &bytes[server_start..server_end];
    if server == b"." || server == b".." || server == b"?" {
        return None;
    }
    if server_end >= len || !is_path_sep(bytes[server_end]) {
        return None;
    }

    let share_start = server_end + 1;
    let share_end = consume_unc_segment(bytes, share_start)?;
    let share = &bytes[share_start..share_end];
    if share == b"." || share == b".." {
        return None;
    }

    // If the share itself is `Users` or `home` followed by `<sep><user>`, merge into `<HOME>`.
    if (share.eq_ignore_ascii_case(b"users") || share.eq_ignore_ascii_case(b"home"))
        && share_end < len
        && is_path_sep(bytes[share_end])
    {
        if let Some(user_end) =
            consume_user_segment(bytes, share_end + 1, bytes[share_end], username)
        {
            return Some((user_end, "<HOME>"));
        }
    }

    // Merge immediately following `<sep>Users<sep><user>` or `<sep>home<sep><user>` into `<HOME>`.
    if share_end + 7 <= len
        && is_path_sep(bytes[share_end])
        && starts_with_ignore_ascii_case(&bytes[share_end + 1..], b"users")
        && is_path_sep(bytes[share_end + 6])
    {
        if let Some(user_end) =
            consume_user_segment(bytes, share_end + 7, bytes[share_end + 6], username)
        {
            return Some((user_end, "<HOME>"));
        }
    }
    if share_end + 6 <= len
        && is_path_sep(bytes[share_end])
        && starts_with_ignore_ascii_case(&bytes[share_end + 1..], b"home")
        && is_path_sep(bytes[share_end + 5])
    {
        if let Some(user_end) =
            consume_user_segment(bytes, share_end + 6, bytes[share_end + 5], username)
        {
            return Some((user_end, "<HOME>"));
        }
    }

    Some((share_end, "<UNC>"))
}

fn is_segment_stop(b: u8) -> bool {
    matches!(
        b,
        b'/' | b'\\' | b'"' | b'\'' | b'<' | b'>' | b'|' | b':' | b' ' | b'\t' | b',' | b';'
    )
}

fn consume_segment_after_sep(bytes: &[u8], start: usize) -> Option<usize> {
    let mut end = start;
    while end < bytes.len() && !is_segment_stop(bytes[end]) {
        end += 1;
    }
    (end > start).then_some(end)
}

/// Consumes the `<user>` path segment after `/Users/`, `\Users\`, or `/home/`.
///
/// Matches the known OS username first (including multi-word names like `"John Doe"`),
/// and falls back to scanning space-containing segments that terminate at the matching
/// path separator (e.g. `<drive>:\Users\Jane Smith\AppData`).
fn consume_user_segment(
    bytes: &[u8],
    start: usize,
    leading_sep: u8,
    username: Option<&str>,
) -> Option<usize> {
    if let Some(user) = username {
        if let Some(end) = match_username_at(bytes, start, user) {
            return Some(end);
        }
    }

    let first_end = consume_segment_after_sep(bytes, start)?;
    if first_end < bytes.len() && bytes[first_end] == b' ' {
        // Look ahead across up to 2 space-separated words if they close directly at the
        // same path separator (e.g. `John Doe\AppData` or `John A Doe\AppData`), without
        // crossing quotes, colons, or unrelated prose.
        let mut cursor = first_end;
        let mut extra_words = 0usize;
        while cursor < bytes.len() && bytes[cursor] == b' ' && extra_words < 2 {
            let word_start = cursor + 1;
            let Some(word_end) = consume_segment_after_sep(bytes, word_start) else {
                break;
            };
            extra_words += 1;
            if word_end < bytes.len() && bytes[word_end] == leading_sep {
                return Some(word_end);
            }
            cursor = word_end;
        }
    }
    Some(first_end)
}

fn match_username_at(bytes: &[u8], start: usize, user: &str) -> Option<usize> {
    let ub = user.as_bytes();
    if ub.is_empty() || start + ub.len() > bytes.len() {
        return None;
    }
    let matched = if user.is_ascii() {
        bytes[start..start + ub.len()].eq_ignore_ascii_case(ub)
    } else {
        &bytes[start..start + ub.len()] == ub
    };
    if !matched {
        return None;
    }
    let end = start + ub.len();
    if end == bytes.len() || is_segment_stop(bytes[end]) {
        Some(end)
    } else {
        None
    }
}

fn starts_with_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack[..needle.len()].eq_ignore_ascii_case(needle)
}

fn strip_prefix_ignore_ascii_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if starts_with_ignore_ascii_case(input.as_bytes(), prefix.as_bytes()) {
        Some(&input[prefix.len()..])
    } else {
        None
    }
}

/// Replaces occurrences of `needle` with `replacement`. For ASCII usernames, requires
/// non-alphanumeric boundaries on both sides so short usernames (`"an"`, `"le"`, `"it"`,
/// `"ex"`) cannot corrupt unrelated English words or log keywords.
fn replace_username_bounded(input: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return input.to_owned();
    }

    if needle.is_ascii() {
        let nb = needle.as_bytes();
        let ib = input.as_bytes();
        let mut out = String::with_capacity(input.len());
        let mut i = 0usize;
        while i < ib.len() {
            if i + nb.len() <= ib.len() && ib[i..i + nb.len()].eq_ignore_ascii_case(nb) {
                let end = i + nb.len();
                let left_ok = i == 0 || !ib[i - 1].is_ascii_alphanumeric();
                let right_ok = end == ib.len() || !ib[end].is_ascii_alphanumeric();
                if left_ok && right_ok {
                    out.push_str(replacement);
                    i = end;
                    continue;
                }
            }
            let ch = input[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
        }
        return out;
    }

    // Fallback for non-ASCII usernames (exact substring match).
    input.replace(needle, replacement)
}

/// Formats current UTC system time as `YYYY-MM-DDTHH:MM:SSZ` without external crates.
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

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wolf_shell_flight_{label}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn sanitize_redacts_windows_and_unix_paths_and_username() {
        let win_prefix = format!("{}:\\{}\\{}", 'C', "Users", "Alice");
        let win_input =
            format!("save failed at {win_prefix}\\AppData\\Roaming\\Save\\SaveData01.sav");
        let win = sanitize_line(&win_input, Some("Alice"));
        assert_eq!(
            win,
            r"save failed at <HOME>\AppData\Roaming\Save\SaveData01.sav"
        );
        assert!(!win.contains("Alice"));

        let mac_prefix = format!("/{}/{}", "Users", "Bob");
        let mac = sanitize_line(
            &format!("opened {mac_prefix}/Documents/game/Data"),
            Some("Bob"),
        );
        assert_eq!(mac, "opened <HOME>/Documents/game/Data");
        assert!(!mac.contains("Bob"));

        let linux_prefix = format!("/{}/{}", "home", "charlie");
        let linux = sanitize_line(
            &format!("cfg={linux_prefix}/.config/wolf/frontend.cfg"),
            Some("charlie"),
        );
        assert_eq!(linux, "cfg=<HOME>/.config/wolf/frontend.cfg");
        assert!(!linux.contains("charlie"));

        let standalone_user = sanitize_line("user SAMPLEUSER logged in", Some("sampleuser"));
        assert_eq!(standalone_user, "user <USER> logged in");

        let env_input = format!(
            "USERNAME=Alice USERPROFILE={win_prefix} HOME=/{}/{} ok",
            "home", "alice"
        );
        let env_leak = sanitize_line(&env_input, Some("Alice"));
        assert_eq!(env_leak, "<ENV> <ENV> <ENV> ok");
    }

    #[test]
    fn ring_buffer_caps_at_32_entries() {
        let dir = unique_temp_dir("cap32");
        let mut rec = CrashFlightRecorder::begin_session_with_username(&dir, None).unwrap();
        for i in 0..50 {
            rec.record_buffered(&format!("event-{i}"));
        }
        assert_eq!(rec.entries().len(), MAX_ENTRIES);
        assert!(rec.entries().front().unwrap().contains("event-18"));
        assert!(rec.entries().back().unwrap().contains("event-49"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn serialized_output_never_exceeds_8_kib() {
        let dir = unique_temp_dir("cap8k");
        let mut rec = CrashFlightRecorder::begin_session_with_username(&dir, None).unwrap();
        let chunk = "x".repeat(600);
        for i in 0..32 {
            rec.record_buffered(&format!("big-{i}-{chunk}"));
        }
        let payload = rec.serialized();
        assert!(
            payload.len() <= MAX_BYTES,
            "payload exceeded 8 KiB: {}",
            payload.len()
        );
        assert!(rec.entries().len() <= MAX_ENTRIES);
        assert!(payload.contains("big-31-"));

        // Even a single massive entry stays within MAX_BYTES on a valid UTF-8 boundary.
        let huge = "あ".repeat(5000);
        rec.record_buffered(&huge);
        assert!(rec.serialized().len() <= MAX_BYTES);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unclean_previous_exit_is_preserved_to_last_crash_log() {
        let dir = unique_temp_dir("unclean");
        {
            let mut first =
                CrashFlightRecorder::begin_session_with_username(&dir, Some("Alice".to_owned()))
                    .unwrap();
            assert!(!first.had_unclean_exit());
            let win_prefix = format!("{}:\\{}\\{}", 'C', "Users", "Alice");
            first.record(&format!("loaded {win_prefix}\\Save\\SaveData01.sav"));
            // Drop without calling mark_clean_exit() to simulate a crash.
        }

        let second =
            CrashFlightRecorder::begin_session_with_username(&dir, Some("Alice".to_owned()))
                .unwrap();
        assert!(second.had_unclean_exit());
        let crash_text = second.last_crash_log().expect("last crash log captured");
        assert!(crash_text.contains(r"<HOME>\Save\SaveData01.sav"));
        assert!(!crash_text.contains("Alice"));
        assert!(second.last_crash_path().is_file());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_exit_does_not_trigger_crash_preservation() {
        let dir = unique_temp_dir("clean");
        {
            let mut first = CrashFlightRecorder::begin_session_with_username(&dir, None).unwrap();
            first.record("scene=title");
            first.mark_clean_exit();
        }

        let second = CrashFlightRecorder::begin_session_with_username(&dir, None).unwrap();
        assert!(!second.had_unclean_exit());
        assert!(!second.last_crash_path().exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_clean_exit_substring_usernames_do_not_corrupt_clean_exit_or_timestamp() {
        for user in ["an", "le", "it", "ex", "clean", "exit", "t", "z"] {
            let dir = unique_temp_dir(&format!("short_user_{user}"));
            {
                let mut first =
                    CrashFlightRecorder::begin_session_with_username(&dir, Some(user.to_owned()))
                        .unwrap();
                first.record(&format!("user {user} opened scene=title"));
                first.mark_clean_exit();

                // Verify the trailing clean_exit line keeps its intact UTC timestamp and marker.
                let last_line = first.entries().back().expect("clean exit line").clone();
                assert!(
                    last_line.contains(CLEAN_EXIT_MARKER),
                    "username '{user}' corrupted clean_exit marker in: {last_line}"
                );
                assert!(
                    split_timestamp_header(&last_line).is_some(),
                    "username '{user}' corrupted timestamp header in: {last_line}"
                );

                // Subsequent late records after mark_clean_exit must not overwrite the marker.
                first.record("late suspend event");
                assert_eq!(
                    first.entries().back().map(String::as_str),
                    Some(last_line.as_str())
                );
            }

            let second =
                CrashFlightRecorder::begin_session_with_username(&dir, Some(user.to_owned()))
                    .unwrap();
            assert!(
                !second.had_unclean_exit(),
                "username '{user}' caused false unclean-exit detection"
            );
            assert!(!second.last_crash_path().exists());
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn sanitize_redacts_spaced_usernames_backslash_users_and_extra_env_vars() {
        let spaced_win = format!(
            "save failed at {}:\\{}\\{}\\AppData\\Roaming\\Save\\SaveData01.sav",
            'C', "Users", "John Doe"
        );
        let cleaned = sanitize_line(&spaced_win, Some("John Doe"));
        assert_eq!(
            cleaned,
            r"save failed at <HOME>\AppData\Roaming\Save\SaveData01.sav"
        );
        assert!(!cleaned.contains("John"));
        assert!(!cleaned.contains("Doe"));

        // Unknown spaced username in a Windows path still redacts both words before `\`.
        let unknown_spaced = format!(
            "file={}:\x5c{}\x5c{}\x5cAppData\x5cLocal\x5cTemp\x5cx.tmp",
            'C', "USERS", "Jane Smith"
        );
        let cleaned_unknown = sanitize_line(&unknown_spaced, None);
        assert_eq!(cleaned_unknown, r"file=<HOME>\AppData\Local\Temp\x.tmp");
        assert!(!cleaned_unknown.contains("Jane"));
        assert!(!cleaned_unknown.contains("Smith"));

        // Bare `\Users\` (case-insensitive) such as Windows HOMEPATH values.
        let backslash_users = sanitize_line(r"path \uSeRs\Alice\Documents\file.txt", None);
        assert_eq!(backslash_users, r"path <HOME>\Documents\file.txt");

        // Extended environment assignments (`APPDATA`, `LOCALAPPDATA`, `TEMP`, `TMP`, etc.).
        let env_line = format!(
            "APPDATA={}:\\Users\\John Doe\\AppData\\Roaming LOCALAPPDATA=D:\\Cache\\Local TEMP=E:\\TmpDir TMP=F:\\Tmp HOMEPATH=\\Users\\John Doe USERNAME=John Doe ok",
            'C'
        );
        let cleaned_env = sanitize_line(&env_line, Some("John Doe"));
        assert_eq!(cleaned_env, "<ENV> <ENV> <ENV> <ENV> <ENV> <ENV> ok");

        // Raw env directory values outside the default Users root are scrubbed when passed via env_paths.
        let env_paths = vec![
            (
                r"D:\Profiles\Secret\AppData\Roaming".to_owned(),
                "<APPDATA>",
            ),
            (r"E:\CustomScratch\Temp".to_owned(), "<TEMP>"),
            (r"D:\Profiles\Secret".to_owned(), "<HOME>"),
        ];
        let raw_path_line =
            r"wrote D:\Profiles\Secret\AppData\Roaming\cfg and E:/CustomScratch/Temp/a.tmp";
        let scrubbed = sanitize_line_with_env_paths(raw_path_line, None, &env_paths);
        assert_eq!(scrubbed, r"wrote <APPDATA>\cfg and <TEMP>/a.tmp");
        assert!(!scrubbed.contains("Secret"));
        assert!(!scrubbed.contains("CustomScratch"));
    }

    #[test]
    fn sanitize_redacts_windows_unc_and_device_paths_without_mangling_urls() {
        let unc_user = format!(r"opened \\nas01\share\{}\{}\doc.txt", "Users", "Alice");
        let cleaned_unc_user = sanitize_line(&unc_user, None);
        assert_eq!(cleaned_unc_user, r"opened <HOME>\doc.txt");
        assert!(!cleaned_unc_user.contains("nas01"));
        assert!(!cleaned_unc_user.contains("share"));
        assert!(!cleaned_unc_user.contains("Alice"));

        let unc_ip = sanitize_line(r"loaded \\192.168.1.10\backup\SaveData01.sav", None);
        assert_eq!(unc_ip, r"loaded <UNC>\SaveData01.sav");
        assert!(!unc_ip.contains("192.168.1.10"));
        assert!(!unc_ip.contains("backup"));

        let unc_game = sanitize_line(r"\\nas01\games\ImoutoLife\Save\SaveData01.sav", None);
        assert_eq!(unc_game, r"<UNC>\ImoutoLife\Save\SaveData01.sav");

        let dev_drive = format!(r"\\?\{}:\{}\{}\AppData", 'C', "Users", "Alice");
        let cleaned_dev_drive = sanitize_line(&dev_drive, None);
        assert_eq!(cleaned_dev_drive, r"<HOME>\AppData");
        assert!(!cleaned_dev_drive.contains("Alice"));
        assert!(!cleaned_dev_drive.contains("Users"));

        let dot_dev_drive = format!(r"\\.\{}:\{}\{}\AppData", 'C', "Users", "Alice");
        assert_eq!(sanitize_line(&dot_dev_drive, None), r"<HOME>\AppData");

        let dev_unc = sanitize_line(r"\\?\UNC\fileserver\share\Save\System.sav", None);
        assert_eq!(dev_unc, r"<UNC>\Save\System.sav");
        assert!(!dev_unc.contains("fileserver"));
        assert!(!dev_unc.contains("share"));

        let dev_unc_user = format!(
            r"\\?\unc\fileserver\share\{}\{}\Save\System.sav",
            "Users", "Alice"
        );
        let cleaned_dev_unc_user = sanitize_line(&dev_unc_user, None);
        assert_eq!(cleaned_dev_unc_user, r"<HOME>\Save\System.sav");
        assert!(!cleaned_dev_unc_user.contains("fileserver"));
        assert!(!cleaned_dev_unc_user.contains("Alice"));

        let fwd_unc_user = format!("//nas02/share/{}/{}/file.log", "Users", "Bob");
        let cleaned_fwd_unc = sanitize_line(&fwd_unc_user, None);
        assert_eq!(cleaned_fwd_unc, "<HOME>/file.log");
        assert!(!cleaned_fwd_unc.contains("nas02"));
        assert!(!cleaned_fwd_unc.contains("share"));
        assert!(!cleaned_fwd_unc.contains("Bob"));

        let unc_home = format!(r"\\nas01\share\{}\{}\cfg.ini", "home", "charlie");
        assert_eq!(sanitize_line(&unc_home, None), r"<HOME>\cfg.ini");

        let unc_users_share = format!(r"\\nas01\{}\{}\doc.txt", "Users", "Alice");
        assert_eq!(sanitize_line(&unc_users_share, None), r"<HOME>\doc.txt");

        // URLs with `://` and non-user device drive paths must not be corrupted.
        assert_eq!(
            sanitize_line("fetch https://example.com/path ok", None),
            "fetch https://example.com/path ok"
        );
        let file_url = format!("file:///{}:/{}/{}/doc.txt", 'C', "Users", "Alice");
        assert_eq!(sanitize_line(&file_url, None), "file:///<HOME>/doc.txt");
        assert_eq!(
            sanitize_line(r"\\?\C:\Games\ImoutoLife\Data", None),
            r"\\?\C:\Games\ImoutoLife\Data"
        );
    }

    #[test]
    fn redact_user_paths_preserves_non_file_urls() {
        for user in [Some("Alice"), Some("bob"), Some("other"), None] {
            assert_eq!(
                redact_user_paths("https://example.com/Users/Alice/x", user),
                "https://example.com/Users/Alice/x"
            );
            assert_eq!(
                redact_user_paths("https://example.com/api/home/bob?q=1", user),
                "https://example.com/api/home/bob?q=1"
            );
            assert_eq!(
                redact_user_paths("https://example.com/api/Users/123", user),
                "https://example.com/api/Users/123"
            );
            assert_eq!(
                redact_user_paths("HTTPS://EXAMPLE.COM/USERS/Alice/x", user),
                "HTTPS://EXAMPLE.COM/USERS/Alice/x"
            );
            assert_eq!(
                redact_user_paths("ftp://host/home/bob/f", user),
                "ftp://host/home/bob/f"
            );
            assert_eq!(
                redact_user_paths("ws://host/Users/bob", user),
                "ws://host/Users/bob"
            );
            assert_eq!(
                redact_user_paths("wss://host/home/bob?next=/Users/Alice", user),
                "wss://host/home/bob?next=/Users/Alice"
            );
        }
        assert_eq!(
            sanitize_line("https://example.com/Users/Alice/x", None),
            "https://example.com/Users/Alice/x"
        );
    }

    #[test]
    fn redact_user_paths_keeps_file_urls_and_scans_local_paths_after_urls() {
        let win_url_prefix = format!("{}:/{}/{}", 'C', "Users", "Alice");
        let win_native_prefix = format!("{}:\\{}\\{}", 'C', "Users", "Alice");
        let linux_prefix = format!("/{}/{}", "home", "bob");
        let file_url = format!("file:///{win_url_prefix}/doc.txt");
        for user in [Some("Alice"), Some("bob"), None] {
            assert_eq!(redact_user_paths(&file_url, user), "file:///<HOME>/doc.txt");
            assert_eq!(
                redact_user_paths(
                    &format!(
                        r"open https://example.com/Users/Alice/x failed at {win_native_prefix}\a.txt"
                    ),
                    user,
                ),
                r"open https://example.com/Users/Alice/x failed at <HOME>\a.txt"
            );
            assert_eq!(
                redact_user_paths(
                    &format!("see (https://example.com/Users/Alice/x), then {linux_prefix}/f.txt"),
                    user,
                ),
                "see (https://example.com/Users/Alice/x), then <HOME>/f.txt"
            );
        }
        assert_eq!(
            sanitize_line(&file_url, Some("Alice")),
            "file:///<HOME>/doc.txt"
        );
        assert_eq!(
            redact_user_paths(
                r#"url="https://example.com/Users/Alice/x" path=\Users\Alice\f.txt"#,
                Some("Alice"),
            ),
            r#"url="https://example.com/Users/Alice/x" path=<HOME>\f.txt"#
        );
        assert_eq!(
            redact_user_paths(
                r"\\server\share\file.txt and https://example.com/Users/Alice",
                None,
            ),
            r"<UNC>\file.txt and https://example.com/Users/Alice"
        );
        assert_eq!(
            redact_user_paths("//server/share/file.txt https://example.com/home/bob", None),
            "<UNC>/file.txt https://example.com/home/bob"
        );
    }

    #[test]
    fn replace_path_prefix_handles_non_ascii_with_ascii_case_folding_and_segment_boundaries() {
        let prefix = format!(r"{}:\{}\妹妹", 'C', "Users");
        let lower_match = format!(r"{}:\{}\妹妹\Save\System.sav", 'c', "users");
        assert_eq!(
            replace_path_prefix(&lower_match, &prefix, "<HOME>"),
            r"<HOME>\Save\System.sav"
        );

        let false_prefix_ascii = format!(r"{}:\{}\妹妹Backup\file.txt", 'C', "Users");
        assert_eq!(
            replace_path_prefix(&false_prefix_ascii, &prefix, "<HOME>"),
            false_prefix_ascii
        );

        let false_prefix_cjk = format!(r"{}:\{}\妹妹备份\file.txt", 'C', "Users");
        assert_eq!(
            replace_path_prefix(&false_prefix_cjk, &prefix, "<HOME>"),
            false_prefix_cjk
        );

        // End-to-end env_paths sanitization preserves segment boundaries and handles `/` variants.
        let env_paths = vec![(prefix, "<HOME>")];
        let fwd_lower = format!("{}/{}/妹妹/Save/System.sav", "c:", "users");
        assert_eq!(
            sanitize_line_with_env_paths(&fwd_lower, None, &env_paths),
            "<HOME>/Save/System.sav"
        );
        assert_eq!(
            sanitize_line_with_env_paths(&false_prefix_ascii, None, &env_paths),
            r"<HOME>\file.txt"
        );
    }

    #[test]
    fn degrades_to_memory_only_when_directory_cannot_be_created() {
        let root = unique_temp_dir("blocked_dir");
        let blocker = root.join("not_a_dir");
        fs::write(&blocker, b"blocker").expect("create regular file blocker");
        let unwritable_dir = blocker.join("nested_flight_dir");

        let mut rec = CrashFlightRecorder::begin_session_with_username(
            &unwritable_dir,
            Some("Alice".to_owned()),
        )
        .expect("degraded flight recorder must not fail fatally");
        assert!(!rec.is_persistence_enabled());
        assert!(!rec.has_pending_flush());

        rec.record("open entry=menu");
        rec.record("resize 1280x720");
        rec.mark_clean_exit();
        rec.flush().expect("memory-only flush is a no-op");

        let serialized = rec.serialized();
        assert!(serialized.contains("[boot] session started"));
        assert!(serialized.contains("open entry=menu"));
        assert!(serialized.contains("resize 1280x720"));
        assert!(serialized.contains(CLEAN_EXIT_MARKER));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn degrades_to_memory_only_when_crash_archive_or_log_write_fails() {
        let dir = unique_temp_dir("unwritable_archive");
        // Seed an unclean log, but block `last_crash_flight.log` with a directory so
        // atomic replacement fails deterministically on Windows and Unix.
        fs::write(
            dir.join(FLIGHT_LOG_FILENAME),
            "2026-01-01T00:00:00Z +0.0s [boot] session started by Alice\n",
        )
        .expect("seed unclean log");
        fs::create_dir(dir.join(LAST_CRASH_FILENAME)).expect("block last_crash_flight.log");

        let mut rec = CrashFlightRecorder::begin_session_with_username(&dir, Some("Alice".into()))
            .expect("archive write failure must degrade rather than fail");
        assert!(!rec.is_persistence_enabled());
        assert!(rec.had_unclean_exit());
        let crash_log = rec
            .last_crash_log()
            .expect("last_crash_log must remain preserved in memory");
        assert!(crash_log.contains("<USER>"));
        assert!(!crash_log.contains("Alice"));

        rec.record("first_frame_done");
        rec.mark_clean_exit();
        assert!(rec.serialized().contains("first_frame_done"));
        assert!(rec.serialized().contains(CLEAN_EXIT_MARKER));

        let _ = fs::remove_dir_all(&dir);

        // Also verify initial flight_recorder.log write failure degrades cleanly.
        let dir2 = unique_temp_dir("unwritable_log");
        fs::create_dir(dir2.join(FLIGHT_LOG_FILENAME)).expect("block flight_recorder.log");
        let mut rec2 = CrashFlightRecorder::begin_session_with_username(&dir2, None)
            .expect("initial flight log write failure must degrade cleanly");
        assert!(!rec2.is_persistence_enabled());
        rec2.record("open entry=boot");
        rec2.mark_clean_exit();
        assert!(rec2.serialized().contains("open entry=boot"));
        assert!(rec2.serialized().contains(CLEAN_EXIT_MARKER));

        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn flush_throttles_non_critical_events_while_flushing_critical_events_immediately() {
        let dir = unique_temp_dir("throttle");
        let mut rec = CrashFlightRecorder::begin_session_with_username(&dir, None).unwrap();
        assert!(rec.is_persistence_enabled());
        assert!(!rec.has_pending_flush());

        let initial_disk = fs::read_to_string(rec.flight_log_path()).expect("read initial log");
        assert!(initial_disk.contains("[boot] session started"));

        // Non-critical high-frequency events buffer in memory without immediate disk flushes.
        rec.record("resize 1280x720");
        rec.record("focus gained");
        rec.record("throttle idle=true");
        rec.record("input mouse_move");
        assert!(rec.has_pending_flush());

        let during_throttle = fs::read_to_string(rec.flight_log_path()).expect("read log");
        assert!(!during_throttle.contains("resize 1280x720"));
        assert!(!during_throttle.contains("focus gained"));
        assert!(rec.serialized().contains("resize 1280x720"));
        assert!(rec.serialized().contains("input mouse_move"));

        // A critical lifecycle event flushes immediately along with buffered non-critical lines.
        for critical in [
            "open entry=menu headless=true",
            "game_data_loaded",
            "font_loaded primary=true",
            "audio_init_done enabled=false",
            "boot_done entry=menu",
            "window_created 1024x576 scale=1.00",
            "renderer_init_begin",
            "renderer_init_done backend=gl",
            "first_frame_done",
            "pause app_paused",
            "renderer device_lost_rebuilt",
            "panic hook_test",
            "error io_test",
            "crash test",
            "shutdown reason=clean_exit",
        ] {
            rec.record(critical);
            assert!(
                !rec.has_pending_flush(),
                "critical event '{critical}' must flush immediately"
            );
            let disk = fs::read_to_string(rec.flight_log_path()).expect("read flushed log");
            assert!(
                disk.contains(critical),
                "critical event '{critical}' missing from disk log"
            );
        }

        let after_critical = fs::read_to_string(rec.flight_log_path()).expect("read log");
        assert!(after_critical.contains("resize 1280x720"));
        assert!(after_critical.contains("input mouse_move"));

        // Non-critical event flushes once the throttle interval elapses.
        rec.record("resize 1600x900");
        assert!(rec.has_pending_flush());
        rec.last_flush_at =
            Instant::now().checked_sub(FLUSH_THROTTLE_INTERVAL + Duration::from_millis(50));
        rec.record("focus lost");
        assert!(!rec.has_pending_flush());
        let after_interval = fs::read_to_string(rec.flight_log_path()).expect("read log");
        assert!(after_interval.contains("resize 1600x900"));
        assert!(after_interval.contains("focus lost"));

        // mark_clean_exit flushes any trailing non-critical lines together with [clean_exit].
        rec.record("resize 1920x1080");
        assert!(rec.has_pending_flush());
        rec.mark_clean_exit();
        assert!(!rec.has_pending_flush());
        let final_disk = fs::read_to_string(rec.flight_log_path()).expect("read final log");
        assert!(final_disk.contains("resize 1920x1080"));
        assert!(final_disk.contains(CLEAN_EXIT_MARKER));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_redacts_ios_device_and_simulator_container_uuid_paths() {
        let ios_data = "/var/mobile/Containers/Data/Application/12345678-1234-1234-1234-123456789ABC/Documents/Save/System.sav";
        assert_eq!(
            sanitize_line(ios_data, None),
            "<SANDBOX>/Documents/Save/System.sav"
        );

        let ios_private_data = "/private/var/mobile/Containers/Data/Application/ABCDEF01-2345-6789-ABCD-EF0123456789/Library/Caches/a.bin";
        assert_eq!(
            sanitize_line(ios_private_data, None),
            "<SANDBOX>/Library/Caches/a.bin"
        );

        let ios_bundle = "/var/mobile/Containers/Bundle/Application/11111111-2222-3333-4444-555555555555/ImoutoLife.app/Data";
        assert_eq!(
            sanitize_line(ios_bundle, None),
            "<SANDBOX>/ImoutoLife.app/Data"
        );

        let ios_modern_bundle = "/private/var/containers/Bundle/Application/AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE/ImoutoLife.app";
        assert_eq!(
            sanitize_line(ios_modern_bundle, None),
            "<SANDBOX>/ImoutoLife.app"
        );

        let sim_container = concat!(
            "/Users/",
            "Alice/Library/Developer/CoreSimulator/Devices/00001111-2222-3333-4444-555566667777/data/Containers/Data/Application/99998888-7777-6666-5555-444433332222/Documents/Save/SaveData01.sav"
        );
        let cleaned_sim = sanitize_line(sim_container, Some("Alice"));
        assert!(!cleaned_sim.contains("Alice"));
        assert!(!cleaned_sim.contains("00001111-2222-3333-4444-555566667777"));
        assert!(!cleaned_sim.contains("99998888-7777-6666-5555-444433332222"));
        assert!(cleaned_sim.ends_with("<SANDBOX>/Documents/Save/SaveData01.sav"));

        let sim_device = concat!(
            "/Users/",
            "Alice/Library/Developer/CoreSimulator/Devices/00001111-2222-3333-4444-555566667777/data/tmp/log.txt"
        );
        let cleaned_sim_dev = sanitize_line(sim_device, Some("Alice"));
        assert!(!cleaned_sim_dev.contains("00001111-2222-3333-4444-555566667777"));
        assert!(cleaned_sim_dev.ends_with("<SANDBOX>/data/tmp/log.txt"));
    }

    #[test]
    fn startup_old_log_read_is_capped_to_tail_64_kib() {
        let dir = unique_temp_dir("tail_64k");
        let log_path = dir.join(FLIGHT_LOG_FILENAME);

        let mut huge = String::new();
        // Prefix far beyond 64 KiB that must be skipped during startup tail read.
        for i in 0..2000 {
            huge.push_str(&format!(
                "2026-01-01T00:00:00Z +0.0s old-line-{i:04} {}\n",
                "x".repeat(48)
            ));
        }
        assert!(huge.len() > MAX_STARTUP_LOG_READ_BYTES * 2);
        huge.push_str("2026-01-01T00:05:00Z +300.0s crash tail-marker-unique\n");
        fs::write(&log_path, &huge).expect("write oversized log");

        let tail = read_log_tail_lossy(&log_path, MAX_STARTUP_LOG_READ_BYTES).expect("read tail");
        assert!(tail.len() <= MAX_STARTUP_LOG_READ_BYTES);
        assert!(!tail.contains("old-line-0000"));
        assert!(tail.contains("tail-marker-unique"));

        let rec = CrashFlightRecorder::begin_session_with_username(&dir, None).unwrap();
        assert!(rec.had_unclean_exit());
        let archived = rec.last_crash_log().expect("archived crash tail");
        assert!(archived.contains("tail-marker-unique"));
        assert!(!archived.contains("old-line-0000"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    fn try_symlink_file(src: &Path, dst: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(src, dst)
    }

    #[cfg(windows)]
    fn try_symlink_file(src: &Path, dst: &Path) -> io::Result<()> {
        std::os::windows::fs::symlink_file(src, dst)
    }

    #[cfg(unix)]
    fn try_symlink_dir(src: &Path, dst: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(src, dst)
    }

    #[cfg(windows)]
    fn try_symlink_dir(src: &Path, dst: &Path) -> io::Result<()> {
        std::os::windows::fs::symlink_dir(src, dst)
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn flight_symlink_log_target_is_never_overwritten_or_archived() {
        let root = unique_temp_dir("symlink_flight_log");
        let dir = root.join("logs");
        fs::create_dir_all(&dir).unwrap();
        let victim = root.join("external_victim.log");
        let victim_content = "EXTERNAL TARGET CONTENT WITHOUT CLEAN MARKER\n";
        fs::write(&victim, victim_content).unwrap();
        let flight_link = dir.join(FLIGHT_LOG_FILENAME);

        if let Err(err) = try_symlink_file(&victim, &flight_link) {
            eprintln!("skipping flight log symlink test: symlink unavailable ({err})");
            let _ = fs::remove_dir_all(&root);
            return;
        }

        let mut rec = CrashFlightRecorder::begin_session_with_username(&dir, Some("Alice".into()))
            .expect("session degrades to memory-only rather than failing");
        assert!(!rec.is_persistence_enabled());
        assert!(!rec.had_unclean_exit());
        assert!(rec.last_crash_log().is_none());
        assert_eq!(fs::read_to_string(&victim).unwrap(), victim_content);
        assert!(fs::symlink_metadata(&flight_link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!rec.last_crash_path().exists());

        rec.record("open entry=title");
        rec.mark_clean_exit();
        rec.flush().unwrap();
        assert_eq!(fs::read_to_string(&victim).unwrap(), victim_content);
        assert!(rec.serialized().contains(CLEAN_EXIT_MARKER));
        drop(rec);

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn flight_symlink_crash_log_is_never_read_or_overwritten() {
        let root = unique_temp_dir("symlink_crash_log");

        let dir_a = root.join("archive_target");
        fs::create_dir_all(&dir_a).unwrap();
        fs::write(
            dir_a.join(FLIGHT_LOG_FILENAME),
            "2026-01-01T00:00:00Z +0.0s [boot] real unclean session Alice\n",
        )
        .unwrap();
        let victim_a = root.join("victim_a.log");
        fs::write(&victim_a, "VICTIM A UNCHANGED").unwrap();
        let crash_link_a = dir_a.join(LAST_CRASH_FILENAME);
        if let Err(err) = try_symlink_file(&victim_a, &crash_link_a) {
            eprintln!("skipping crash log symlink test: symlink unavailable ({err})");
            let _ = fs::remove_dir_all(&root);
            return;
        }
        let rec_a = CrashFlightRecorder::begin_session_with_username(&dir_a, Some("Alice".into()))
            .expect("archive failure degrades cleanly");
        assert!(rec_a.had_unclean_exit());
        assert!(rec_a.last_crash_log().is_some());
        assert!(!rec_a.is_persistence_enabled());
        assert_eq!(fs::read_to_string(&victim_a).unwrap(), "VICTIM A UNCHANGED");
        assert!(fs::symlink_metadata(&crash_link_a)
            .unwrap()
            .file_type()
            .is_symlink());
        drop(rec_a);

        let dir_b = root.join("read_target");
        fs::create_dir_all(&dir_b).unwrap();
        let victim_b = root.join("victim_b.log");
        fs::write(
            &victim_b,
            "2026-01-01T00:00:00Z +0.0s external crash payload\n",
        )
        .unwrap();
        let crash_link_b = dir_b.join(LAST_CRASH_FILENAME);
        if let Err(err) = try_symlink_file(&victim_b, &crash_link_b) {
            eprintln!("skipping crash log read symlink test: symlink unavailable ({err})");
            let _ = fs::remove_dir_all(&root);
            return;
        }
        let rec_b = CrashFlightRecorder::begin_session_with_username(&dir_b, None)
            .expect("normal session starts");
        assert!(!rec_b.had_unclean_exit());
        assert!(rec_b.last_crash_log().is_none());
        assert!(rec_b.is_persistence_enabled());
        assert_eq!(
            fs::read_to_string(&victim_b).unwrap(),
            "2026-01-01T00:00:00Z +0.0s external crash payload\n"
        );
        assert!(fs::symlink_metadata(&crash_link_b)
            .unwrap()
            .file_type()
            .is_symlink());
        drop(rec_b);

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn flight_symlink_log_directory_is_refused_for_persistence() {
        let root = unique_temp_dir("symlink_flight_dir");
        let outside_dir = root.join("outside_logs");
        fs::create_dir_all(&outside_dir).unwrap();
        let outside_log = outside_dir.join(FLIGHT_LOG_FILENAME);
        fs::write(&outside_log, "OUTSIDE DIRECTORY LOG UNCHANGED\n").unwrap();
        let link_dir = root.join("linked_logs");

        if let Err(err) = try_symlink_dir(&outside_dir, &link_dir) {
            eprintln!("skipping dir symlink test: dir symlink unavailable ({err})");
            let _ = fs::remove_dir_all(&root);
            return;
        }

        let mut rec = CrashFlightRecorder::begin_session_with_username(&link_dir, None)
            .expect("linked log dir degrades to memory-only");
        assert!(!rec.is_persistence_enabled());
        assert!(!rec.had_unclean_exit());
        assert!(rec.last_crash_log().is_none());

        rec.record("open entry=menu");
        rec.mark_clean_exit();
        rec.flush().unwrap();

        assert_eq!(
            fs::read_to_string(&outside_log).unwrap(),
            "OUTSIDE DIRECTORY LOG UNCHANGED\n"
        );
        assert!(!outside_dir.join(LAST_CRASH_FILENAME).exists());
        assert_eq!(fs::read_dir(&outside_dir).unwrap().count(), 1);
        drop(rec);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn flight_regular_logs_still_rotate_and_replace_cleanly() {
        let dir = unique_temp_dir("regular_rotation");
        let log_path = dir.join(FLIGHT_LOG_FILENAME);
        let crash_path = dir.join(LAST_CRASH_FILENAME);
        fs::write(
            &log_path,
            "2026-01-01T00:00:00Z +0.0s [boot] unclean run from Alice\n",
        )
        .unwrap();
        fs::write(&crash_path, "STALE PREVIOUS CRASH CONTENT").unwrap();

        let mut rec =
            CrashFlightRecorder::begin_session_with_username(&dir, Some("Alice".into())).unwrap();
        assert!(rec.had_unclean_exit());
        assert!(rec.is_persistence_enabled());
        rec.mark_clean_exit();

        let archived = fs::read_to_string(&crash_path).unwrap();
        assert!(archived.contains("unclean run from"), "{archived}");
        assert!(archived.contains("<USER>"), "{archived}");
        assert!(!archived.contains("Alice"), "{archived}");
        assert!(
            !archived.contains("STALE PREVIOUS CRASH CONTENT"),
            "{archived}"
        );

        for path in [&log_path, &crash_path] {
            let meta = fs::symlink_metadata(path).unwrap();
            assert!(meta.is_file() && !meta.file_type().is_symlink());
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        drop(rec);

        let _ = fs::remove_dir_all(&dir);
    }
}
