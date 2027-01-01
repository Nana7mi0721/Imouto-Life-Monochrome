//! Cross-platform native file open/save dialog wrapper for `wolf-shell`.
//!
//! Uses `rfd::FileDialog` on desktop platforms (Windows `IFileDialog`, macOS
//! `NSOpenPanel`/`NSSavePanel`, Linux `xdg-portal` without `gtk3`). Mobile
//! targets (Android/iOS) return an error because they use platform document
//! pickers (SAF / `UIDocumentPickerViewController`).
//!
//! Pure Win32 filter encoding, cross-platform extension extraction, and
//! filename sanitization helpers remain available and testable on every target.

use std::path::{Path, PathBuf};

/// Purpose and filter preset for [`pick_file`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileDialogKind {
    /// Open an existing save archive (`.zip`) or single WOLF save (`.sav`).
    OpenSaveOrZip,
    /// Save a full save-directory `.zip` archive with a suggested filename.
    SaveZip { default_name: String },
    /// Save a single `.sav` file with a suggested filename.
    SaveSingleSav { default_name: String },
}

/// Filter pairs for opening either a `.zip` archive or a single `.sav` file.
const OPEN_SAVE_OR_ZIP_FILTERS: &[(&str, &str)] = &[
    ("存档文件 (*.zip;*.sav)", "*.zip;*.sav"),
    ("ZIP 存档包 (*.zip)", "*.zip"),
    ("单个存档 (*.sav)", "*.sav"),
    ("所有文件 (*.*)", "*.*"),
];

/// Filter pairs for exporting a `.zip` archive.
const SAVE_ZIP_FILTERS: &[(&str, &str)] =
    &[("ZIP 存档包 (*.zip)", "*.zip"), ("所有文件 (*.*)", "*.*")];

/// Filter pairs for exporting a single `.sav` file.
const SAVE_SINGLE_SAV_FILTERS: &[(&str, &str)] =
    &[("WOLF 存档 (*.sav)", "*.sav"), ("所有文件 (*.*)", "*.*")];

/// Returns the `(label, pattern)` filter pairs associated with `kind`.
#[must_use]
pub const fn filter_pairs_for(kind: &FileDialogKind) -> &'static [(&'static str, &'static str)] {
    match kind {
        FileDialogKind::OpenSaveOrZip => OPEN_SAVE_OR_ZIP_FILTERS,
        FileDialogKind::SaveZip { .. } => SAVE_ZIP_FILTERS,
        FileDialogKind::SaveSingleSav { .. } => SAVE_SINGLE_SAV_FILTERS,
    }
}

/// Returns the Win32 default file extension (without leading dot) for save dialogs.
#[must_use]
pub const fn default_extension_for(kind: &FileDialogKind) -> Option<&'static str> {
    match kind {
        FileDialogKind::OpenSaveOrZip => None,
        FileDialogKind::SaveZip { .. } => Some("zip"),
        FileDialogKind::SaveSingleSav { .. } => Some("sav"),
    }
}

/// Returns the localized dialog window title for `kind`.
#[must_use]
pub const fn dialog_title_for(kind: &FileDialogKind) -> &'static str {
    match kind {
        FileDialogKind::OpenSaveOrZip => "选择要导入的存档文件",
        FileDialogKind::SaveZip { .. } => "导出全部存档 (ZIP)",
        FileDialogKind::SaveSingleSav { .. } => "导出单个存档 (.sav)",
    }
}

/// Encodes `(label, pattern)` pairs into a double-NUL-terminated UTF-16 buffer
/// suitable for `OPENFILENAMEW::lpstrFilter` (`"Label\0*.ext\0...\0\0"`).
///
/// Embedded NUL characters inside any label or pattern are stripped so the
/// Win32 filter list cannot terminate prematurely.
#[must_use]
pub fn encode_win32_filter(pairs: &[(&str, &str)]) -> Vec<u16> {
    if pairs.is_empty() {
        return vec![0, 0];
    }
    let mut out = Vec::new();
    for &(label, pattern) in pairs {
        out.extend(label.encode_utf16().filter(|&u| u != 0));
        out.push(0);
        out.extend(pattern.encode_utf16().filter(|&u| u != 0));
        out.push(0);
    }
    out.push(0);
    out
}

/// Extracts bare file extensions (without `*.` prefix) from a Win32-style
/// semicolon-delimited filter pattern (e.g. `"*.zip;*.sav"` -> `["zip", "sav"]`).
///
/// Wildcard-all entries (`"*.*"`, `"*"`) and empty segments are skipped so the
/// result can be passed directly to `rfd::FileDialog::add_filter` without
/// producing invalid extensions on macOS `setAllowedFileTypes` or XDG portals.
#[cfg_attr(
    any(target_os = "android", target_os = "ios", target_env = "ohos"),
    allow(dead_code)
)]
fn extract_filter_extensions(pattern: &str) -> Vec<&str> {
    pattern
        .split(';')
        .map(str::trim)
        .filter_map(|token| {
            if token.is_empty() || token == "*" || token == "*.*" {
                return None;
            }
            let ext = token
                .strip_prefix("*.")
                .or_else(|| token.strip_prefix('.'))
                .unwrap_or(token)
                .trim();
            if ext.is_empty() || ext == "*" {
                None
            } else {
                Some(ext)
            }
        })
        .collect()
}

/// Sanitizes a suggested default filename for pre-filling a save dialog buffer.
///
/// Discards any leading directory components (`/` or `\`), strips control
/// characters and Windows-reserved filename symbols (`<>:"|?*`), trims
/// whitespace and trailing dots, and returns `fallback` when the sanitized
/// result is empty or a dot entry.
#[must_use]
pub fn sanitize_default_filename(raw: &str, fallback: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut cleaned = String::with_capacity(base.len());
    for ch in base.chars() {
        let disallowed =
            matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\0') || ch.is_control();
        if !disallowed {
            cleaned.push(ch);
        }
    }
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Opens a native OS file picker for `kind`, optionally starting inside `initial_dir`.
///
/// Returns:
/// - `Ok(Some(path))` when the user confirmed a file path.
/// - `Ok(None)` when the user dismissed or cancelled the dialog.
/// - `Err(message)` when the platform dialog is unavailable (for example on mobile).
pub fn pick_file(
    kind: FileDialogKind,
    initial_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    pick_file_with_owner(kind, initial_dir, None)
}

/// Opens a native OS file picker for `kind`, optionally starting inside `initial_dir`.
///
/// `owner_hwnd` is retained for API compatibility with host callers; this crate
/// enforces `#![deny(unsafe_code)]`, so the cross-platform `rfd::FileDialog`
/// backend attaches any parent window provided via [`with_parent_window`] or
/// [`pick_file_with_parent`] without borrowing a raw `HWND` via `unsafe`.
///
/// On Windows, the process working directory is captured before invoking the
/// dialog and restored unconditionally on return so relative paths never drift.
pub fn pick_file_with_owner(
    kind: FileDialogKind,
    initial_dir: Option<&Path>,
    owner_hwnd: Option<isize>,
) -> Result<Option<PathBuf>, String> {
    platform_impl::pick_file(kind, initial_dir, owner_hwnd)
}

/// Opens a native OS file picker parented to `parent` via safe `HasWindowHandle` /
/// `HasDisplayHandle` bounds (zero `unsafe`), keeping the dialog above fullscreen
/// or borderless windows.
#[cfg(not(target_env = "ohos"))]
pub fn pick_file_with_parent(
    kind: FileDialogKind,
    initial_dir: Option<&Path>,
    parent: Option<&winit::window::Window>,
) -> Result<Option<PathBuf>, String> {
    platform_impl::pick_file_with_parent(kind, initial_dir, parent)
}

#[cfg(all(
    not(target_env = "ohos"),
    any(target_os = "windows", target_os = "macos", target_os = "linux")
))]
thread_local! {
    static ACTIVE_PARENT_WINDOW: std::cell::RefCell<Option<std::sync::Arc<winit::window::Window>>> =
        const { std::cell::RefCell::new(None) };
}

/// Temporarily binds `parent` as the safe parent window for any nested
/// [`pick_file_with_owner`] calls on the current thread, restoring the previous
/// binding on return or unwind.
#[cfg(not(target_env = "ohos"))]
pub fn with_parent_window<R>(
    parent: Option<&std::sync::Arc<winit::window::Window>>,
    f: impl FnOnce() -> R,
) -> R {
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    {
        let prev = ACTIVE_PARENT_WINDOW
            .with(|slot| std::mem::replace(&mut *slot.borrow_mut(), parent.cloned()));
        let _restore = RestoreGuard::new(move || {
            ACTIVE_PARENT_WINDOW.with(|slot| {
                *slot.borrow_mut() = prev;
            });
        });
        f()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = parent;
        f()
    }
}

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
fn with_linux_portal<T>(
    available: Option<bool>,
    select: impl FnOnce() -> Option<T>,
) -> Result<Option<T>, String> {
    if available == Some(false) {
        return Err("请启用 xdg-desktop-portal；关闭提示返回游戏，存档未改动。".into());
    }
    Ok(select())
}

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
const MAX_PORTAL_STDERR_BYTES: u64 = 4096;

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
const PORTAL_PROBE_TIMEOUT_MS: u64 = 800;

/// Keep `busctl`'s internal D-Bus timeout strictly below [`PORTAL_PROBE_TIMEOUT_MS`]
/// so `busctl` exits cleanly on timeout before `poll_portal_probe` kills the child.
#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
const BUSCTL_PROBE_TIMEOUT_MS: u64 = 750;

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
fn busctl_probe_timeout_arg() -> String {
    format!("--timeout={BUSCTL_PROBE_TIMEOUT_MS}ms")
}

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
static PORTAL_AVAILABLE_CACHE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
fn cached_portal_availability(
    cache: &std::sync::atomic::AtomicBool,
    probe: impl FnOnce() -> Option<bool>,
) -> Option<bool> {
    use std::sync::atomic::Ordering;

    if cache.load(Ordering::Relaxed) {
        return Some(true);
    }
    let result = probe();
    if result == Some(true) {
        cache.store(true, Ordering::Relaxed);
    }
    result
}

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
fn linux_portal_available() -> Option<bool> {
    cached_portal_availability(&PORTAL_AVAILABLE_CACHE, probe_linux_portal_uncached)
}

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
fn probe_linux_portal_uncached() -> Option<bool> {
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let busctl_timeout = busctl_probe_timeout_arg();
    let probes: [(&str, &[&str]); 2] = [
        (
            "/usr/bin/gdbus",
            &[
                "call",
                "--session",
                "--dest",
                "org.freedesktop.portal.Desktop",
                "--object-path",
                "/org/freedesktop/portal/desktop",
                "--method",
                "org.freedesktop.DBus.Properties.Get",
                "org.freedesktop.portal.FileChooser",
                "version",
            ],
        ),
        (
            "/usr/bin/busctl",
            &[
                "--user",
                busctl_timeout.as_str(),
                "get-property",
                "org.freedesktop.portal.Desktop",
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.FileChooser",
                "version",
            ],
        ),
    ];
    for (program, args) in probes {
        let mut child = match Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => continue,
        };
        // Probe only the portal property, never open a window or print D-Bus addresses.
        return poll_portal_probe(&mut child, Duration::from_millis(PORTAL_PROBE_TIMEOUT_MS));
    }
    // Some minimal systems lack both optional probe utilities; keep the rfd backend usable.
    None
}

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
fn read_bounded_stderr(child: &mut std::process::Child) -> String {
    use std::io::Read;

    let Some(stderr) = child.stderr.take() else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = stderr.take(MAX_PORTAL_STDERR_BYTES).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
fn poll_portal_probe(
    child: &mut std::process::Child,
    timeout: std::time::Duration,
) -> Option<bool> {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stderr = if status.success() {
                    String::new()
                } else {
                    read_bounded_stderr(child)
                };
                return portal_probe_result(Some(status.success()), &stderr);
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return portal_probe_result(None, "");
            }
        }
    }
}

/// Maps a probe exit status and bounded `stderr` output to portal availability.
///
/// Only a confirmed portal interface maps to `Some(true)`. Normal non-zero exits
/// map to `Some(false)` **only** when `stderr` explicitly reports a missing D-Bus
/// service signature (`ServiceUnknown`, `NameHasNoOwner`, `UnknownObject`).
/// Timeouts, spawn failures, and unrecognized errors return `None` so callers fall
/// back to `rfd::FileDialog`.
#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
fn portal_probe_result(exit_success: Option<bool>, stderr: &str) -> Option<bool> {
    match exit_success {
        Some(true) => Some(true),
        Some(false) if is_missing_portal_dbus_error(stderr) => Some(false),
        Some(false) | None => None,
    }
}

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
fn is_missing_portal_dbus_error(stderr: &str) -> bool {
    stderr.contains("ServiceUnknown")
        || stderr.contains("NameHasNoOwner")
        || stderr.contains("UnknownObject")
}

#[cfg(any(
    test,
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
#[cfg_attr(not(test), allow(dead_code))]
fn portal_probe_availability(exit_success: Option<bool>) -> Option<bool> {
    portal_probe_result(exit_success, "")
}

/// RAII drop guard running a cleanup closure unconditionally on return or unwind.
struct RestoreGuard<F: FnOnce()> {
    on_drop: Option<F>,
}

impl<F: FnOnce()> RestoreGuard<F> {
    fn new(on_drop: F) -> Self {
        Self {
            on_drop: Some(on_drop),
        }
    }
}

impl<F: FnOnce()> Drop for RestoreGuard<F> {
    fn drop(&mut self) {
        if let Some(f) = self.on_drop.take() {
            f();
        }
    }
}

/// Captures `std::env::current_dir()` and restores it unconditionally when dropped.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn capture_cwd_guard() -> RestoreGuard<impl FnOnce()> {
    let saved = std::env::current_dir().ok();
    RestoreGuard::new(move || {
        if let Some(dir) = saved {
            let _ = std::env::set_current_dir(dir);
        }
    })
}

#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
))]
mod platform_impl {
    use std::path::{Path, PathBuf};

    use super::{
        dialog_title_for, extract_filter_extensions, filter_pairs_for, sanitize_default_filename,
        FileDialogKind,
    };

    pub(super) fn pick_file(
        kind: FileDialogKind,
        initial_dir: Option<&Path>,
        _owner_hwnd: Option<isize>,
    ) -> Result<Option<PathBuf>, String> {
        let scoped_parent = super::ACTIVE_PARENT_WINDOW.with(|slot| slot.borrow().clone());
        pick_file_with_parent(kind, initial_dir, scoped_parent.as_deref())
    }

    pub(super) fn pick_file_with_parent(
        kind: FileDialogKind,
        initial_dir: Option<&Path>,
        parent: Option<&winit::window::Window>,
    ) -> Result<Option<PathBuf>, String> {
        if cfg!(all(target_os = "linux", not(target_env = "ohos"))) {
            super::with_linux_portal(super::linux_portal_available(), || {
                select_file(kind, initial_dir, parent)
            })
        } else {
            Ok(select_file(kind, initial_dir, parent))
        }
    }

    fn select_file(
        kind: FileDialogKind,
        initial_dir: Option<&Path>,
        parent: Option<&winit::window::Window>,
    ) -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        let _cwd_guard = super::capture_cwd_guard();

        let mut dialog = rfd::FileDialog::new().set_title(dialog_title_for(&kind));
        if let Some(window) = parent {
            dialog = dialog.set_parent(window);
        }
        if let Some(dir) = initial_dir.filter(|dir| dir.is_dir()) {
            dialog = dialog.set_directory(dir);
        }

        for &(label, pattern) in filter_pairs_for(&kind) {
            let exts = extract_filter_extensions(pattern);
            if !exts.is_empty() {
                dialog = dialog.add_filter(label, &exts);
            }
        }

        match &kind {
            FileDialogKind::OpenSaveOrZip => dialog.pick_file(),
            FileDialogKind::SaveZip { default_name } => dialog
                .set_file_name(sanitize_default_filename(default_name, "saves.zip"))
                .save_file(),
            FileDialogKind::SaveSingleSav { default_name } => dialog
                .set_file_name(sanitize_default_filename(default_name, "SaveData01.sav"))
                .save_file(),
        }
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "ohos"))
)))]
mod platform_impl {
    use std::path::{Path, PathBuf};

    use super::FileDialogKind;

    pub(super) fn pick_file(
        _kind: FileDialogKind,
        _initial_dir: Option<&Path>,
        _owner_hwnd: Option<isize>,
    ) -> Result<Option<PathBuf>, String> {
        Err("native desktop file dialog is not used on mobile platforms".to_string())
    }

    #[cfg(not(target_env = "ohos"))]
    pub(super) fn pick_file_with_parent(
        kind: FileDialogKind,
        initial_dir: Option<&Path>,
        _parent: Option<&winit::window::Window>,
    ) -> Result<Option<PathBuf>, String> {
        pick_file(kind, initial_dir, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_portal_returns_recovery_instructions_without_opening_a_dialog() {
        let error =
            with_linux_portal::<PathBuf>(Some(false), || panic!("unavailable portal")).unwrap_err();
        assert!(error.contains("xdg-desktop-portal"));
        assert!(error.contains("返回游戏"));
        assert!(error.contains("存档未改动"));
    }

    #[test]
    fn portal_recovery_instructions_fit_the_rendered_session_toast() {
        let error =
            with_linux_portal::<PathBuf>(Some(false), || panic!("unavailable portal")).unwrap_err();
        for prefix in ["无法打开保存对话框：", "无法打开文件对话框："] {
            let message = format!("{prefix}{error}");
            let mut overlay = crate::ui_state::OverlayState::new();
            overlay.show_toast(&message, 3.5);
            let frame = crate::ui_render::build_ui_overlay(
                &overlay,
                &crate::config::FrontendConfig::default(),
                &[],
                false,
                crate::ui_render::ViewportTransform::identity(),
                None,
            );
            assert!(frame.text_items.iter().any(|item| item.text == message));
        }
    }

    #[test]
    fn portal_cancellation_is_preserved_without_reporting_an_error() {
        for available in [Some(true), None] {
            let result = with_linux_portal::<PathBuf>(available, || None);
            assert_eq!(result, Ok(None));
        }
    }

    #[test]
    fn portal_selection_keeps_unicode_paths_when_optional_probes_are_absent() {
        let path = PathBuf::from("中文 存档/SaveData01.sav");
        for available in [Some(true), None] {
            assert_eq!(
                with_linux_portal(available, || Some(path.clone())),
                Ok(Some(path.clone()))
            );
        }
    }

    #[test]
    fn busctl_probe_timeout_does_not_exceed_outer_probe_timeout() {
        const {
            assert!(BUSCTL_PROBE_TIMEOUT_MS > 0);
            assert!(BUSCTL_PROBE_TIMEOUT_MS <= PORTAL_PROBE_TIMEOUT_MS);
        }
        let arg = busctl_probe_timeout_arg();
        let ms: u64 = arg
            .strip_prefix("--timeout=")
            .and_then(|rest| rest.strip_suffix("ms"))
            .expect("busctl timeout flag must use --timeout=<N>ms")
            .parse()
            .expect("numeric millisecond timeout");
        assert_eq!(ms, BUSCTL_PROBE_TIMEOUT_MS);
        assert!(ms <= PORTAL_PROBE_TIMEOUT_MS);
    }

    #[test]
    fn portal_probe_timeout_and_failure_fall_back_to_rfd_selection() {
        assert_eq!(portal_probe_availability(Some(true)), Some(true));
        assert_eq!(portal_probe_availability(Some(false)), None);
        assert_eq!(portal_probe_availability(None), None);

        let probes = [
            portal_probe_availability(None),
            portal_probe_availability(Some(false)),
            portal_probe_availability(Some(true)),
        ];
        for probe in probes {
            assert_ne!(probe, Some(false));
            let called = std::cell::Cell::new(false);
            let result = with_linux_portal::<PathBuf>(probe, || {
                called.set(true);
                Some(PathBuf::from("fallback/存档.sav"))
            });
            assert!(
                called.get(),
                "fallback rfd selection must run for {probe:?}"
            );
            assert_eq!(result, Ok(Some(PathBuf::from("fallback/存档.sav"))));
        }
    }

    #[test]
    fn portal_probe_result_maps_missing_dbus_signatures_only() {
        for stderr in [
            "Error: GDBus.Error:org.freedesktop.DBus.Error.ServiceUnknown: The name was not provided",
            "Failed to get property version: NameHasNoOwner",
            "org.freedesktop.DBus.Error.UnknownObject: /org/freedesktop/portal/desktop",
        ] {
            assert_eq!(portal_probe_result(Some(false), stderr), Some(false));
        }

        // Unknown stderr, empty stderr, and timeouts fall back to rfd (`None`).
        for stderr in [
            "",
            "Failed to connect to user scope bus via local transport",
            "Error: GDBus.Error:org.freedesktop.DBus.Error.Timeout",
        ] {
            assert_eq!(portal_probe_result(Some(false), stderr), None);
        }
        assert_eq!(portal_probe_result(None, "ServiceUnknown"), None);
        assert_eq!(
            portal_probe_result(Some(true), "ServiceUnknown"),
            Some(true)
        );
    }

    #[test]
    fn portal_probe_cache_persists_only_confirmed_availability() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let cache = AtomicBool::new(false);
        let calls = AtomicUsize::new(0);

        let r1 = cached_portal_availability(&cache, || {
            calls.fetch_add(1, Ordering::Relaxed);
            None
        });
        assert_eq!(r1, None);
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        let r2 = cached_portal_availability(&cache, || {
            calls.fetch_add(1, Ordering::Relaxed);
            Some(false)
        });
        assert_eq!(r2, Some(false));
        assert_eq!(calls.load(Ordering::Relaxed), 2);

        let r3 = cached_portal_availability(&cache, || {
            calls.fetch_add(1, Ordering::Relaxed);
            Some(true)
        });
        assert_eq!(r3, Some(true));
        assert_eq!(calls.load(Ordering::Relaxed), 3);

        // Once confirmed, subsequent calls must not spawn another probe.
        let r4 = cached_portal_availability(&cache, || {
            calls.fetch_add(1, Ordering::Relaxed);
            panic!("confirmed portal must be served from cache");
        });
        assert_eq!(r4, Some(true));
        assert_eq!(calls.load(Ordering::Relaxed), 3);
    }

    fn decode_utf16_lossy(units: &[u16]) -> String {
        String::from_utf16_lossy(units)
    }

    #[test]
    fn encode_win32_filter_produces_double_nul_terminated_utf16_pairs() {
        let encoded = encode_win32_filter(&[("ZIP Archive", "*.zip"), ("All Files", "*.*")]);
        let expected: Vec<u16> = "ZIP Archive\0*.zip\0All Files\0*.*\0\0"
            .encode_utf16()
            .collect();
        assert_eq!(encoded, expected);
        assert_eq!(&encoded[encoded.len() - 2..], &[0, 0]);
    }

    #[test]
    fn encode_win32_filter_handles_empty_unicode_and_embedded_nuls() {
        assert_eq!(encode_win32_filter(&[]), vec![0, 0]);

        let encoded = encode_win32_filter(&[("存档\0包", "*.zip\0")]);
        assert_eq!(decode_utf16_lossy(&encoded), "存档包\0*.zip\0\0");
        // Verify exactly 3 NUL terminators: after label, after pattern, and list end.
        assert_eq!(encoded.iter().filter(|&&u| u == 0).count(), 3);
    }

    #[test]
    fn sanitize_default_filename_strips_paths_controls_and_invalid_chars() {
        assert_eq!(
            sanitize_default_filename("SaveData01.sav", "fallback.sav"),
            "SaveData01.sav"
        );
        assert_eq!(
            sanitize_default_filename("../dir\\bad:name*?.zip", "saves.zip"),
            "badname.zip"
        );
        assert_eq!(
            sanitize_default_filename("  trailing.  ", "saves.zip"),
            "trailing"
        );
        assert_eq!(
            sanitize_default_filename("///:::***", "saves.zip"),
            "saves.zip"
        );
        assert_eq!(sanitize_default_filename("..", "saves.zip"), "saves.zip");
        assert_eq!(
            sanitize_default_filename("a\0b\nc.sav", "fallback.sav"),
            "abc.sav"
        );
    }

    #[test]
    fn file_dialog_kind_filter_pairs_extensions_and_titles_are_consistent() {
        let open = FileDialogKind::OpenSaveOrZip;
        let open_pairs = filter_pairs_for(&open);
        assert_eq!(open_pairs[0].1, "*.zip;*.sav");
        assert_eq!(default_extension_for(&open), None);
        assert!(!dialog_title_for(&open).is_empty());

        let save_zip = FileDialogKind::SaveZip {
            default_name: "backup.zip".to_owned(),
        };
        let zip_pairs = filter_pairs_for(&save_zip);
        assert_eq!(zip_pairs[0].1, "*.zip");
        assert_eq!(default_extension_for(&save_zip), Some("zip"));
        assert!(!dialog_title_for(&save_zip).is_empty());

        let save_sav = FileDialogKind::SaveSingleSav {
            default_name: "SaveData01.sav".to_owned(),
        };
        let sav_pairs = filter_pairs_for(&save_sav);
        assert_eq!(sav_pairs[0].1, "*.sav");
        assert_eq!(default_extension_for(&save_sav), Some("sav"));
        assert!(!dialog_title_for(&save_sav).is_empty());

        // Every preset filter pair set encodes with a valid double-NUL trailer.
        for kind in [&open, &save_zip, &save_sav] {
            let encoded = encode_win32_filter(filter_pairs_for(kind));
            assert!(encoded.len() >= 4);
            assert_eq!(&encoded[encoded.len() - 2..], &[0, 0]);
        }
    }

    #[test]
    fn extract_filter_extensions_parses_patterns_and_skips_wildcards() {
        assert_eq!(extract_filter_extensions("*.zip;*.sav"), vec!["zip", "sav"]);
        assert_eq!(extract_filter_extensions("*.zip"), vec!["zip"]);
        assert_eq!(
            extract_filter_extensions(" *.sav ; *.* ; * ; "),
            vec!["sav"]
        );
        assert_eq!(extract_filter_extensions(".sav;zip"), vec!["sav", "zip"]);
        assert!(extract_filter_extensions("*.*").is_empty());
        assert!(extract_filter_extensions("*").is_empty());
        assert!(extract_filter_extensions("").is_empty());

        let open_exts: Vec<Vec<&str>> = filter_pairs_for(&FileDialogKind::OpenSaveOrZip)
            .iter()
            .map(|&(_, pat)| extract_filter_extensions(pat))
            .filter(|v| !v.is_empty())
            .collect();
        assert_eq!(
            open_exts,
            vec![vec!["zip", "sav"], vec!["zip"], vec!["sav"]]
        );
    }

    #[test]
    fn restore_guard_runs_on_normal_return_error_and_panic() {
        use std::cell::Cell;

        let restored = Cell::new(0u32);
        {
            let _guard = RestoreGuard::new(|| restored.set(restored.get() + 1));
        }
        assert_eq!(restored.get(), 1);

        let err_res: Result<(), &str> = {
            let _guard = RestoreGuard::new(|| restored.set(restored.get() + 1));
            Err("dialog cancelled or failed")
        };
        assert!(err_res.is_err());
        assert_eq!(restored.get(), 2);

        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = RestoreGuard::new(|| restored.set(restored.get() + 1));
            panic!("simulated unwind");
        }));
        assert!(panic_res.is_err());
        assert_eq!(restored.get(), 3);
    }
}
