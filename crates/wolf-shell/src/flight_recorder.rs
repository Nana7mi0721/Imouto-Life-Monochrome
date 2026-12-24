//! Sanitized ring-buffered crash flight recorder matching the `v0.1.5` protocol.
//!
//! Persists at most 32 entries and 8 KiB UTF-8 to `flight_recorder.log`. On the next
//! startup, if the previous log lacks a `[clean_exit]` marker, it is preserved to
//! `last_crash_flight.log` before the new session begins.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::config::write_text_atomic;

/// Maximum number of retained entries in the ring buffer.
pub const MAX_ENTRIES: usize = 32;

/// Maximum serialized UTF-8 payload size in bytes (8 KiB).
pub const MAX_BYTES: usize = 8192;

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
    had_unclean_exit: bool,
    last_crash_log: Option<String>,
    clean_exit_recorded: bool,
}

impl CrashFlightRecorder {
    /// Starts a new flight-recorder session in `dir`, detecting OS username from the
    /// environment for log sanitization.
    ///
    /// If `dir/flight_recorder.log` already exists without a trailing clean-shutdown
    /// marker, its sanitized contents are preserved to `dir/last_crash_flight.log`.
    pub fn begin_session(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let username = detect_os_username();
        Self::begin_session_with_username(dir, username)
    }

    /// Starts a new session with an explicit username override (useful for tests).
    pub fn begin_session_with_username(
        dir: impl Into<PathBuf>,
        username: Option<String>,
    ) -> io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;

        let flight_path = dir.join(FLIGHT_LOG_FILENAME);
        let crash_path = dir.join(LAST_CRASH_FILENAME);

        let mut had_unclean_exit = false;
        let mut last_crash_log = None;

        if flight_path.is_file() {
            if let Ok(prev_raw) = fs::read_to_string(&flight_path) {
                let last_line = last_non_empty_line(&prev_raw);
                if let Some(line) = last_line {
                    if !has_clean_exit_marker(line) {
                        had_unclean_exit = true;
                        let sanitized = sanitize_multiline(&prev_raw, username.as_deref());
                        if !sanitized.is_empty() {
                            write_text_atomic(&crash_path, &sanitized)?;
                            last_crash_log = Some(sanitized);
                        }
                    }
                }
            }
        }

        if last_crash_log.is_none() && crash_path.is_file() {
            if let Ok(saved_raw) = fs::read_to_string(&crash_path) {
                let sanitized = sanitize_multiline(&saved_raw, username.as_deref());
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
            had_unclean_exit,
            last_crash_log,
            clean_exit_recorded: false,
        };
        recorder.record("[boot] session started");
        Ok(recorder)
    }

    /// Appends a timestamped, sanitized event and flushes the active log to disk.
    pub fn record(&mut self, event: &str) {
        self.record_buffered(event);
        let _ = self.flush();
    }

    /// Appends a timestamped, sanitized event to the in-memory ring without flushing.
    pub fn record_buffered(&mut self, event: &str) {
        let line = self.format_entry(event);
        if has_clean_exit_marker(&line) {
            self.clean_exit_recorded = true;
        }
        self.push_capped(line);
    }

    /// Records the clean-shutdown marker and flushes to disk. Idempotent.
    pub fn mark_clean_exit(&mut self) {
        if self.clean_exit_recorded {
            return;
        }
        self.clean_exit_recorded = true;
        let line = self.format_entry(&format!("{CLEAN_EXIT_MARKER} graceful"));
        self.push_capped(line);
        let _ = self.flush();
    }

    /// Atomically writes the current ring buffer to `flight_recorder.log`.
    pub fn flush(&self) -> io::Result<()> {
        let payload = self.serialized();
        if payload.is_empty() {
            return Ok(());
        }
        write_text_atomic(&self.flight_log_path(), &payload)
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
        let clean = sanitize_line(event, self.username.as_deref());
        let uptime = self.started_at.elapsed().as_secs_f64();
        let utc = format_utc_now();
        let combined = format!("{utc} +{uptime:.1}s {clean}");
        sanitize_line(&combined, self.username.as_deref())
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
    let single_line = raw.replace(['\r', '\n'], " ");
    let mut out = redact_user_paths(single_line.trim());
    out = redact_sandbox_paths(&out);
    out = redact_env_assignments(&out);
    if let Some(user) = username.map(str::trim).filter(|u| !u.is_empty()) {
        out = replace_case_insensitive(&out, user, "<USER>");
    }
    out
}

fn detect_os_username() -> Option<String> {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn has_clean_exit_marker(line: &str) -> bool {
    line.to_ascii_lowercase().contains(CLEAN_EXIT_MARKER)
}

fn last_non_empty_line(raw: &str) -> Option<&str> {
    raw.lines().rev().map(str::trim).find(|l| !l.is_empty())
}

fn sanitize_multiline(raw: &str, username: Option<&str>) -> String {
    let mut lines: VecDeque<String> = VecDeque::new();
    for line in raw.lines() {
        let clean = sanitize_line(line, username);
        if !clean.is_empty() {
            lines.push_back(clean);
            while lines.len() > MAX_ENTRIES {
                lines.pop_front();
            }
        }
    }
    cap_lines_to_bytes(lines.iter().map(String::as_str), MAX_BYTES)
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
/// with `<HOME>`.
fn redact_user_paths(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        // Case 1: Windows drive-rooted user profile prefix (e.g. drive + Users + segment)
        if i + 8 <= len
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && is_path_sep(bytes[i + 2])
            && starts_with_ignore_ascii_case(&bytes[i + 3..], b"users")
            && i + 8 < len
            && is_path_sep(bytes[i + 8])
        {
            if let Some(end) = consume_segment_after_sep(bytes, i + 9) {
                out.push_str("<HOME>");
                i = end;
                continue;
            }
        }

        // Case 2: MSYS / Git-Bash `/c/Users/<user>`
        if i + 9 <= len
            && bytes[i] == b'/'
            && bytes[i + 1].is_ascii_alphabetic()
            && bytes[i + 2] == b'/'
            && starts_with_ignore_ascii_case(&bytes[i + 3..], b"users")
            && i + 8 < len
            && is_path_sep(bytes[i + 8])
        {
            if let Some(end) = consume_segment_after_sep(bytes, i + 9) {
                out.push_str("<HOME>");
                i = end;
                continue;
            }
        }

        // Case 3: Unix `/Users/<user>`
        if i + 7 <= len
            && bytes[i] == b'/'
            && starts_with_ignore_ascii_case(&bytes[i + 1..], b"users")
            && i + 6 < len
            && is_path_sep(bytes[i + 6])
        {
            if let Some(end) = consume_segment_after_sep(bytes, i + 7) {
                out.push_str("<HOME>");
                i = end;
                continue;
            }
        }

        // Case 4: Linux `/home/<user>`
        if i + 6 <= len
            && bytes[i] == b'/'
            && starts_with_ignore_ascii_case(&bytes[i + 1..], b"home")
            && i + 5 < len
            && is_path_sep(bytes[i + 5])
        {
            if let Some(end) = consume_segment_after_sep(bytes, i + 6) {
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

/// Redacts Android sandbox prefixes (`/data/user/<n>/<pkg>`, `/data/data/<pkg>`,
/// `/storage/emulated/<n>`).
fn redact_sandbox_paths(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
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

/// Redacts `USERNAME=...`, `USERPROFILE=...`, and `HOME=...` assignments.
fn redact_env_assignments(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        let at_word_start =
            i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if at_word_start {
            let matched = [b"USERNAME=".as_slice(), b"USERPROFILE=", b"HOME="]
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
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_path_sep(b: u8) -> bool {
    b == b'/' || b == b'\\'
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

fn starts_with_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack[..needle.len()].eq_ignore_ascii_case(needle)
}

fn replace_case_insensitive(input: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return input.to_owned();
    }

    // Fast path for ASCII needles (the common case for OS usernames).
    if needle.is_ascii() {
        let nb = needle.as_bytes();
        let ib = input.as_bytes();
        let mut out = String::with_capacity(input.len());
        let mut i = 0usize;
        while i < ib.len() {
            if i + nb.len() <= ib.len() && ib[i..i + nb.len()].eq_ignore_ascii_case(nb) {
                out.push_str(replacement);
                i += nb.len();
            } else {
                let ch = input[i..].chars().next().unwrap_or('\0');
                out.push(ch);
                i += ch.len_utf8();
            }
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
}
