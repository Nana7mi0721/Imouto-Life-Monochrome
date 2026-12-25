//! Zero-dependency native file open/save dialog wrapper for `wolf-shell`.
//!
//! Uses `comdlg32`'s `GetOpenFileNameW` / `GetSaveFileNameW` directly on Windows
//! without external crates, and provides pure UTF-16 filter encoding and filename
//! sanitization helpers testable on every platform.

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
/// Defaults to no explicit owner window handle (`owner_hwnd = None`). Callers with an
/// active host window should prefer [`pick_file_with_owner`] on Windows so the common
/// dialog is truly modal to the main window.
///
/// Returns:
/// - `Ok(Some(path))` when the user confirmed a file path.
/// - `Ok(None)` when the user dismissed or cancelled the dialog.
/// - `Err(message)` when the platform dialog is unavailable or returned an OS error.
pub fn pick_file(
    kind: FileDialogKind,
    initial_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    pick_file_with_owner(kind, initial_dir, None)
}

/// Opens a native OS file picker for `kind`, optionally starting inside `initial_dir`
/// and parented to `owner_hwnd` (a Win32 `HWND` cast to `isize`).
///
/// On Windows, passing `Some(hwnd)` populates `OPENFILENAMEW.hwndOwner` so the modal
/// dialog stays above fullscreen windows and prevents main-window re-entrancy while the
/// dialog pumps Win32 messages. The process working directory is always captured before
/// invoking the dialog and restored unconditionally on return because `OFN_NOCHANGEDIR`
/// has no effect on `GetOpenFileNameW`.
pub fn pick_file_with_owner(
    kind: FileDialogKind,
    initial_dir: Option<&Path>,
    owner_hwnd: Option<isize>,
) -> Result<Option<PathBuf>, String> {
    platform_impl::pick_file(kind, initial_dir, owner_hwnd)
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

#[cfg(target_os = "windows")]
mod platform_impl {
    use std::ffi::{c_void, OsString};
    use std::mem;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::ptr;

    use super::{
        default_extension_for, dialog_title_for, encode_win32_filter, filter_pairs_for,
        sanitize_default_filename, FileDialogKind,
    };

    const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
    const OFN_EXPLORER: u32 = 0x0008_0000;

    /// UTF-16 file path buffer capacity (32 Ki code units, covering Win32 extended paths).
    const FILE_BUFFER_LEN: usize = 32_768;

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: isize,
        h_instance: isize,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: isize,
        lpfn_hook: *const c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[allow(unsafe_code)]
    #[link(name = "comdlg32")]
    extern "system" {
        fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
        fn GetSaveFileNameW(lpofn: *mut OpenFileNameW) -> i32;
        fn CommDlgExtendedError() -> u32;
    }

    fn encode_wide_nul(text: &str) -> Vec<u16> {
        text.encode_utf16()
            .filter(|&u| u != 0)
            .chain(std::iter::once(0))
            .collect()
    }

    fn encode_path_nul(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .filter(|&u| u != 0)
            .chain(std::iter::once(0))
            .collect()
    }

    fn build_open_file_name_w(
        owner_hwnd: Option<isize>,
        filter_w: &[u16],
        title_w: &[u16],
        def_ext_w: Option<&[u16]>,
        initial_dir_w: Option<&[u16]>,
        file_buf: &mut [u16],
        flags: u32,
    ) -> OpenFileNameW {
        OpenFileNameW {
            l_struct_size: mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: owner_hwnd.unwrap_or(0),
            h_instance: 0,
            lpstr_filter: filter_w.as_ptr(),
            lpstr_custom_filter: ptr::null_mut(),
            n_max_cust_filter: 0,
            n_filter_index: 1,
            lpstr_file: file_buf.as_mut_ptr(),
            n_max_file: file_buf.len() as u32,
            lpstr_file_title: ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: initial_dir_w.map_or(ptr::null(), |v| v.as_ptr()),
            lpstr_title: title_w.as_ptr(),
            flags,
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: def_ext_w.map_or(ptr::null(), |v| v.as_ptr()),
            l_cust_data: 0,
            lpfn_hook: ptr::null(),
            lp_template_name: ptr::null(),
            pv_reserved: ptr::null_mut(),
            dw_reserved: 0,
            flags_ex: 0,
        }
    }

    #[allow(unsafe_code)]
    pub(super) fn pick_file(
        kind: FileDialogKind,
        initial_dir: Option<&Path>,
        owner_hwnd: Option<isize>,
    ) -> Result<Option<PathBuf>, String> {
        // Save CWD before entering `GetOpenFileNameW` / `GetSaveFileNameW` and restore
        // it unconditionally on exit: Microsoft docs note `OFN_NOCHANGEDIR` has no
        // effect for `GetOpenFileNameW`, which would otherwise drift relative save paths.
        let _cwd_guard = super::capture_cwd_guard();

        let filter_w = encode_win32_filter(filter_pairs_for(&kind));
        let title_w = encode_wide_nul(dialog_title_for(&kind));
        let def_ext_w = default_extension_for(&kind).map(encode_wide_nul);
        let initial_dir_w = initial_dir.filter(|dir| dir.is_dir()).map(encode_path_nul);

        let mut file_buf = vec![0u16; FILE_BUFFER_LEN];
        let is_open = match &kind {
            FileDialogKind::OpenSaveOrZip => true,
            FileDialogKind::SaveZip { default_name } => {
                prefill_filename(&mut file_buf, default_name, "saves.zip");
                false
            }
            FileDialogKind::SaveSingleSav { default_name } => {
                prefill_filename(&mut file_buf, default_name, "SaveData01.sav");
                false
            }
        };

        let flags = if is_open {
            OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST
        } else {
            OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_OVERWRITEPROMPT
        };

        let mut ofn = build_open_file_name_w(
            owner_hwnd,
            &filter_w,
            &title_w,
            def_ext_w.as_deref(),
            initial_dir_w.as_deref(),
            &mut file_buf,
            flags,
        );

        // SAFETY: `ofn` matches the exact Win32 `OPENFILENAMEW` layout; all referenced
        // UTF-16 buffers (`filter_w`, `title_w`, `def_ext_w`, `initial_dir_w`, `file_buf`)
        // remain alive and properly NUL-terminated for the entire synchronous Win32 call.
        let ok = unsafe {
            if is_open {
                GetOpenFileNameW(&mut ofn)
            } else {
                GetSaveFileNameW(&mut ofn)
            }
        };

        if ok != 0 {
            let nul_pos = file_buf.iter().position(|&u| u == 0).unwrap_or(0);
            if nul_pos == 0 {
                return Ok(None);
            }
            let selected = OsString::from_wide(&file_buf[..nul_pos]);
            return Ok(Some(PathBuf::from(selected)));
        }

        // SAFETY: `CommDlgExtendedError` reads thread-local common-dialog status with no
        // pointer arguments or aliasing requirements.
        let code = unsafe { CommDlgExtendedError() };
        if code == 0 {
            Ok(None)
        } else {
            Err(format!(
                "系统文件对话框失败 (CommDlgExtendedError = 0x{code:04X})"
            ))
        }
    }

    fn prefill_filename(buf: &mut [u16], raw: &str, fallback: &str) {
        let safe = sanitize_default_filename(raw, fallback);
        let wide: Vec<u16> = safe.encode_utf16().collect();
        let copy_len = wide.len().min(buf.len().saturating_sub(1));
        buf[..copy_len].copy_from_slice(&wide[..copy_len]);
        buf[copy_len] = 0;
    }

    #[cfg(test)]
    mod layout_tests {
        use super::*;

        #[test]
        fn open_file_name_w_matches_win32_abi_size() {
            #[cfg(target_pointer_width = "64")]
            assert_eq!(mem::size_of::<OpenFileNameW>(), 152);
            #[cfg(target_pointer_width = "32")]
            assert_eq!(mem::size_of::<OpenFileNameW>(), 88);
        }

        #[test]
        fn open_file_name_w_populates_owner_hwnd() {
            let filter_w = encode_win32_filter(&[("ZIP", "*.zip")]);
            let title_w = encode_wide_nul("title");
            let mut file_buf = vec![0u16; 64];

            let unowned = build_open_file_name_w(
                None,
                &filter_w,
                &title_w,
                None,
                None,
                &mut file_buf,
                OFN_EXPLORER,
            );
            assert_eq!(unowned.hwnd_owner, 0);

            let owned = build_open_file_name_w(
                Some(0x0012_3456),
                &filter_w,
                &title_w,
                None,
                None,
                &mut file_buf,
                OFN_EXPLORER,
            );
            assert_eq!(owned.hwnd_owner, 0x0012_3456);
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod platform_impl {
    use std::path::{Path, PathBuf};

    use super::FileDialogKind;

    pub(super) fn pick_file(
        _kind: FileDialogKind,
        _initial_dir: Option<&Path>,
        _owner_hwnd: Option<isize>,
    ) -> Result<Option<PathBuf>, String> {
        Err("当前平台暂未接入系统文件选择器".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
