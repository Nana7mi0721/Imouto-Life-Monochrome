//! Zero-copy memory-mapped font loading and desktop / mobile (Android, iOS) CJK font discovery.
//!
//! Large system font collections (such as Windows `msyhbd.ttc` at ~17 MB or Android
//! `NotoSansCJK*.ttc` at 18–35 MB) are mapped read-only via `memmap2` and exposed as
//! `Arc<dyn AsRef<[u8]> + Send + Sync>` so `wolf-render` (`#![forbid(unsafe_code)]`)
//! can hand them straight to `fontdb::Source::Binary` with zero heap duplication.

use std::fs::{self, File};
use std::io::{self, Read};
use std::ops::Deref;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

type FontBytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// Upper bound for initial `Vec::with_capacity` pre-allocation when heap-reading a font.
const MAX_HEAP_PREALLOC_BYTES: u64 = 64 * 1024 * 1024;

/// Files at or above this threshold (4 MiB) inside read-only system font directories
/// are loaded via read-only `mmap`. Smaller or user-writable bundled fonts (such as
/// `data_root/Lolita.ttf` at ~772 KiB) are always read into a heap `Vec<u8>` to avoid
/// POSIX `SIGBUS` UB and Windows file locking on writable directories.
pub const MMAP_THRESHOLD_BYTES: u64 = 4 * 1024 * 1024;

/// Preferred Windows CJK system font filenames in descending priority.
pub const WINDOWS_FONT_CANDIDATES: &[&str] =
    &["msyhbd.ttc", "msyh.ttc", "YuGothB.ttc", "msgothic.ttc"];

/// Preferred Windows symbol fallback font filenames (covers geometric UI glyphs like `▶`).
pub const WINDOWS_SYMBOL_FALLBACK_CANDIDATES: &[&str] = &["seguisym.ttf", "seguiemj.ttf"];

/// Standard and OEM Android system CJK font paths in descending priority for lazy fallback.
pub const ANDROID_CJK_CANDIDATES: &[&str] = &[
    "/system/fonts/NotoSansSC-Regular.otf",
    "/system/fonts/NotoSansSC-Regular.ttf",
    "/system/fonts/NotoSansCJK-Bold.ttc",
    "/system/fonts/NotoSansCJK-Regular.ttc",
    "/system/fonts/MiSansVF.ttf",
    "/system/fonts/HarmonyOS_Sans_SC_Regular.ttf",
    "/system/fonts/OPPOSans-Regular.ttf",
    "/system/fonts/SysFont-Regular.ttf",
    "/system/fonts/NotoSansJP-Regular.otf",
    "/system/fonts/DroidSansFallback.ttf",
];

/// Read-only system font directory prefixes eligible for `mmap` on POSIX / Android / macOS.
const POSIX_READONLY_FONT_PREFIXES: &[&str] = &[
    "/system/fonts/",
    "/system/product/fonts/",
    "/vendor/fonts/",
    "/usr/share/fonts/",
    "/System/Library/Fonts/",
    "/Library/Fonts/",
];

/// Filename substrings hinting at CJK / OEM fallback faces when scanning `/system/fonts`.
const CJK_FALLBACK_NAME_HINTS: &[&str] = &[
    "cjk",
    "notosanssc",
    "notosansjp",
    "hans",
    "misans",
    "harmony",
    "opposans",
    "sysfont",
    "fallback",
    "sourcehan",
    "pingfang",
    "wqy",
    "heiti",
    "songti",
];

/// Known bundled font filenames checked under `data_root` and `data_root/Font(s)`.
pub const BUNDLED_FONT_CANDIDATES: &[&str] = &[
    "Lolita.ttf",
    "NotoSansCJKsc-Bold.otf",
    "07やさしさゴシックボールド.ttf",
    "07yasashi.ttf",
    "◆GenJyuuGothicX-P-Bold.ttf",
    "GenJyuuGothicXPB.ttf",
    "MSGOTHIC.TTF",
];

const MACOS_CJK_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/PingFang.ttc",
    "/System/Library/Fonts/STHeiti Medium.ttc",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    "/Library/Fonts/Arial Unicode.ttf",
];

/// Fixed iOS system PingFang font paths in descending priority (iOS keeps PingFang
/// under `LanguageSupport` or `Core`, not directly in `/System/Library/Fonts/`).
pub const IOS_CJK_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/LanguageSupport/PingFang.ttc",
    "/System/Library/Fonts/Core/PingFang.ttc",
];

const LINUX_CJK_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
];

/// Read-only memory-mapped font backing buffer.
#[derive(Debug)]
pub struct MmapFont(memmap2::Mmap);

impl MmapFont {
    /// Length of the mapped font file in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns true if the mapping has zero length.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl AsRef<[u8]> for MmapFont {
    fn as_ref(&self) -> &[u8] {
        self.0.as_ref()
    }
}

impl Deref for MmapFont {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Returns true when a font file of `byte_len` bytes meets the `mmap` size threshold.
#[must_use]
pub const fn prefers_mmap(byte_len: u64) -> bool {
    byte_len >= MMAP_THRESHOLD_BYTES
}

/// Returns true when `path` resides inside an OS-managed read-only system font
/// directory (safe for read-only `mmap` without risk of external truncation/`SIGBUS`
/// or locking files in user-writable `data_root`).
#[must_use]
pub fn is_system_readonly_font_path(path: &Path) -> bool {
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return false;
    }

    let raw = path.to_string_lossy();
    let normalized = raw.replace('\\', "/");
    if POSIX_READONLY_FONT_PREFIXES
        .iter()
        .any(|prefix| normalized.starts_with(prefix))
    {
        return true;
    }

    // Windows system fonts (`%WINDIR%\Fonts\...`, excluding user-writable `%LOCALAPPDATA%`).
    let lower = normalized.to_ascii_lowercase();
    if lower.starts_with("c:/windows/fonts/") {
        return true;
    }
    if let Some(windir) = std::env::var_os("WINDIR").filter(|v| !v.is_empty()) {
        let mut sys_fonts = PathBuf::from(windir)
            .join("Fonts")
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        if !sys_fonts.ends_with('/') {
            sys_fonts.push('/');
        }
        if lower.starts_with(&sys_fonts) {
            return true;
        }
    }
    false
}

/// Returns true when `path` should be loaded via read-only `mmap`: both at or above
/// [`MMAP_THRESHOLD_BYTES`] (4 MiB) and located in a read-only system font directory.
#[must_use]
pub fn prefers_mmap_for_path(path: &Path, byte_len: u64) -> bool {
    prefers_mmap(byte_len) && is_system_readonly_font_path(path)
}

fn map_opened_font_file(file: &File, path: &Path) -> io::Result<FontBytes> {
    if !is_system_readonly_font_path(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to mmap font outside read-only system font directories: {}",
                path.display()
            ),
        ));
    }

    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot map a non-regular font path",
        ));
    }
    if meta.len() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cannot map an empty font file",
        ));
    }

    #[allow(unsafe_code)]
    let mmap = {
        // SAFETY: `path` is validated by `is_system_readonly_font_path` to reside inside
        // an OS-managed read-only system font directory (preventing concurrent user
        // modification or truncation), `file` is an already-opened read-only handle
        // verified via `file.metadata()` to be a non-empty regular file, and the
        // mapping is never mutated.
        unsafe { memmap2::Mmap::map(file)? }
    };

    let font: FontBytes = Arc::new(MmapFont(mmap));
    Ok(font)
}

/// Maps `path` read-only into memory and wraps it as an `Arc<dyn AsRef<[u8]> + Send + Sync>`.
///
/// Only paths inside OS-managed read-only system font directories (as verified by
/// [`is_system_readonly_font_path`]) are accepted; all other paths fail immediately
/// with [`io::ErrorKind::PermissionDenied`].
pub fn map_font_file(path: &Path) -> io::Result<Arc<dyn AsRef<[u8]> + Send + Sync>> {
    if !is_system_readonly_font_path(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to mmap font outside read-only system font directories: {}",
                path.display()
            ),
        ));
    }
    let file = File::open(path)?;
    map_opened_font_file(&file, path)
}

/// Loads a font file into a shared byte source for `fontdb::Source::Binary`.
///
/// Opens `path` once and inspects `file.metadata()` on that handle to avoid
/// `stat -> open` TOCTOU races. Only large (`>= 4 MiB`) read-only system fonts are
/// memory-mapped (falling back to reading the same open handle if `mmap` fails);
/// user-writable bundled fonts (such as `data_root/Lolita.ttf`) are always read
/// into `Arc<Vec<u8>>` to avoid `SIGBUS` on file replacement and Windows file locking.
pub fn load_font_source(path: &Path) -> io::Result<Arc<dyn AsRef<[u8]> + Send + Sync>> {
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "font path is not a regular file",
        ));
    }
    if prefers_mmap_for_path(path, meta.len()) {
        if let Ok(mapped) = map_opened_font_file(&file, path) {
            return Ok(mapped);
        }
    }
    let initial_cap = usize::try_from(meta.len().min(MAX_HEAP_PREALLOC_BYTES)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(initial_cap);
    file.read_to_end(&mut bytes)?;
    let font: FontBytes = Arc::new(bytes);
    Ok(font)
}

/// Discovers the best desktop CJK font file for `data_root`.
///
/// Precedence:
/// 1. Windows system fonts (`%WINDIR%\Fonts\msyhbd.ttc`, `msyh.ttc`, `YuGothB.ttc`, `msgothic.ttc`).
/// 2. Bundled fonts under `data_root` (`Lolita.ttf`, `data_root/Font/*.ttf`, `data_root/Fonts/*.ttf`).
/// 3. macOS / Linux system CJK fallbacks.
#[must_use]
pub fn discover_desktop_font(data_root: &Path) -> Option<PathBuf> {
    let system_dirs = windows_system_font_dirs();
    discover_font_in(data_root, &system_dirs).or_else(discover_posix_cjk_font)
}

/// Discovers the primary font file for `data_root`.
///
/// All platforms (desktop and mobile/touch) prefer bundled subset fonts under
/// `data_root`, `data_root/Font`, and `data_root/Fonts` (`Lolita.ttf`, etc.) first so
/// startup avoids eagerly parsing 18–35 MB system `.ttc` collections and typography stays
/// unified across desktop and mobile. Only when no bundled font is present does discovery
/// fall back to system CJK fonts (Android `/system/fonts`, Windows `%WINDIR%\Fonts`,
/// iOS PingFang fixed paths / CoreText, or macOS / Linux POSIX CJK paths).
#[must_use]
pub fn discover_primary_font(data_root: &Path, touch_mode: bool) -> Option<PathBuf> {
    let _ = touch_mode;
    let system_dirs = windows_system_font_dirs();
    discover_bundled_font(data_root)
        .or_else(|| {
            if cfg!(target_os = "android") {
                discover_android_cjk_fallback()
            } else {
                None
            }
        })
        .or_else(|| {
            if cfg!(target_os = "ios") {
                discover_ios_cjk_fallback()
            } else {
                None
            }
        })
        .or_else(|| discover_windows_font_in(&system_dirs))
        .or_else(discover_posix_cjk_font)
}

/// Deterministic primary font discovery over explicit system font directories and
/// `data_root`, preferring bundled fonts before system CJK fonts on all platforms.
///
/// Exposed for unit testing without depending on host OS fonts.
#[must_use]
pub fn discover_primary_font_in(
    data_root: &Path,
    windows_font_dirs: &[PathBuf],
    touch_mode: bool,
) -> Option<PathBuf> {
    let _ = touch_mode;
    discover_bundled_font(data_root).or_else(|| discover_windows_font_in(windows_font_dirs))
}

/// Returns the first candidate path that exists as a regular file, for lazy on-demand
/// `mmap` CJK fallback loading when `TextStats::missing` reports uncovered code points.
#[must_use]
pub fn discover_cjk_fallback_in(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|path| path.is_file()).cloned()
}

/// Discovers the first available Android system CJK font from [`ANDROID_CJK_CANDIDATES`],
/// falling back to scanning `/system/fonts` for OEM CJK faces.
#[must_use]
pub fn discover_android_cjk_fallback() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = ANDROID_CJK_CANDIDATES.iter().map(PathBuf::from).collect();
    discover_cjk_fallback_in(&candidates)
        .or_else(|| discover_cjk_fallback_in_dir(Path::new("/system/fonts")))
}

/// Deterministic iOS CJK fallback selection over explicit candidate paths: returns
/// the first path that exists as a regular file, in slice order.
#[must_use]
pub fn discover_ios_cjk_fallback_in(candidates: &[PathBuf]) -> Option<PathBuf> {
    discover_cjk_fallback_in(candidates)
}

/// Discovers the iOS system CJK fallback font (PingFang).
///
/// Checks [`IOS_CJK_CANDIDATES`] fixed paths first (`LanguageSupport` then `Core`),
/// then on iOS resolves a PingFang font file URL through CoreText `CTFontCopyAttribute`
/// (`kCTFontURLAttribute`). Compiled on all platforms; on non-iOS hosts only the fixed
/// paths are probed (no CoreText linkage).
#[must_use]
pub fn discover_ios_cjk_fallback() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = IOS_CJK_CANDIDATES.iter().map(PathBuf::from).collect();
    if let Some(path) = discover_ios_cjk_fallback_in(&candidates) {
        return Some(path);
    }
    #[cfg(target_os = "ios")]
    {
        if let Some(path) = imp::discover_pingfang_font_path() {
            return Some(path);
        }
    }
    None
}

/// Scans `dir` for a CJK/OEM fallback font: checks known Android/OEM filenames first,
/// then filename keyword hints, and finally probes remaining font files for CJK glyph
/// coverage (`汉` / `妹`) so non-Latin OEM faces are still discovered.
#[must_use]
pub fn discover_cjk_fallback_in_dir(dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }

    // 1. Known Android / OEM filenames in priority order.
    for full in ANDROID_CJK_CANDIDATES {
        if let Some(name) = Path::new(full).file_name() {
            let path = dir.join(name);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return None;
    };
    let mut fonts: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_font_extension(p))
        .collect();
    fonts.sort();

    // 2. Filename hint pass (fast, avoids parsing Latin-only fonts).
    for path in &fonts {
        let lower = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if CJK_FALLBACK_NAME_HINTS
            .iter()
            .any(|hint| lower.contains(hint))
        {
            return Some(path.clone());
        }
    }

    // 3. Fallback glyph-coverage probe for arbitrary OEM font names.
    for path in fonts {
        let Ok(src) = load_font_source(&path) else {
            continue;
        };
        let bytes = (*src).as_ref();
        if font_covers_cjk_sample(bytes) {
            return Some(path);
        }
    }
    None
}

/// Fast SFNT/TTC header validation + CJK glyph coverage probe (`汉`/`妹`).
///
/// Guards against `wolf_render::missing_glyphs` returning an empty vec on unparseable
/// blobs by verifying the SFNT/TTC magic header and probing an unmapped sentinel code
/// point (`U+10FFFD`) to confirm the font actually parsed.
fn font_covers_cjk_sample(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    let magic = &bytes[0..4];
    let valid_magic = magic == [0, 1, 0, 0]
        || magic == b"OTTO"
        || magic == b"true"
        || magic == b"typ1"
        || magic == b"ttcf";
    if !valid_magic {
        return false;
    }
    // `missing_glyphs` returns empty on parse error; a real parsed font reports the sentinel as missing.
    if wolf_render::missing_glyphs(bytes, "\u{10FFFD}", 16.0).is_empty() {
        return false;
    }
    wolf_render::missing_glyphs(bytes, "汉妹", 16.0).is_empty()
}

/// Discovers a lightweight Windows symbol fallback font (such as `seguisym.ttf`) to
/// cover geometric UI glyphs (`▶`/`◀`) omitted by `msyhbd.ttc`.
#[must_use]
pub fn discover_windows_symbol_fallback() -> Option<PathBuf> {
    let dirs = windows_system_font_dirs();
    discover_windows_symbol_fallback_in(&dirs)
}

/// Deterministic symbol fallback discovery over explicit Windows font directories.
#[must_use]
pub fn discover_windows_symbol_fallback_in(windows_font_dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in windows_font_dirs {
        for name in WINDOWS_SYMBOL_FALLBACK_CANDIDATES {
            let path = dir.join(name);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// Deterministic font discovery over explicit system font directories and `data_root`.
///
/// Exposed for unit testing without depending on host OS fonts.
#[must_use]
pub fn discover_font_in(data_root: &Path, windows_font_dirs: &[PathBuf]) -> Option<PathBuf> {
    discover_windows_font_in(windows_font_dirs).or_else(|| discover_bundled_font(data_root))
}

/// Discovers the highest-priority Windows CJK system font inside `windows_font_dirs`.
#[must_use]
pub fn discover_windows_font_in(windows_font_dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in windows_font_dirs {
        for name in WINDOWS_FONT_CANDIDATES {
            let path = dir.join(name);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn discover_bundled_font(data_root: &Path) -> Option<PathBuf> {
    // 1. Known bundled faces in `data_root`, `data_root/Font`, and `data_root/Fonts`.
    let bundled_dirs = [
        data_root.to_path_buf(),
        data_root.join("Font"),
        data_root.join("Fonts"),
    ];
    for dir in &bundled_dirs {
        for name in BUNDLED_FONT_CANDIDATES {
            let path = dir.join(name);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    // 2. Any remaining `.ttf` / `.ttc` / `.otf` inside `data_root/Font` or `data_root/Fonts`.
    for dir in [data_root.join("Font"), data_root.join("Fonts")] {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut fonts: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && is_font_extension(p))
            .collect();
        fonts.sort();
        if let Some(first) = fonts.into_iter().next() {
            return Some(first);
        }
    }

    None
}

/// Discovers the first available macOS / iOS / Linux system CJK font for lazy `mmap` fallback.
/// On iOS, probes [`IOS_CJK_CANDIDATES`] and CoreText PingFang resolution first.
#[must_use]
pub fn discover_posix_cjk_font() -> Option<PathBuf> {
    #[cfg(target_os = "ios")]
    {
        if let Some(path) = discover_ios_cjk_fallback() {
            return Some(path);
        }
    }
    for candidate in MACOS_CJK_CANDIDATES
        .iter()
        .chain(LINUX_CJK_CANDIDATES.iter())
    {
        let path = Path::new(candidate);
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    None
}

/// Returns candidate Windows font directories (`%WINDIR%\Fonts` first, followed by
/// per-user `%LOCALAPPDATA%\Microsoft\Windows\Fonts` if present). Returns empty on
/// non-Windows targets.
#[must_use]
pub fn windows_system_font_dirs() -> Vec<PathBuf> {
    if !cfg!(target_os = "windows") {
        return Vec::new();
    }
    let mut dirs = Vec::new();
    match std::env::var_os("WINDIR").filter(|v| !v.is_empty()) {
        Some(windir) => dirs.push(PathBuf::from(windir).join("Fonts")),
        None => dirs.push(PathBuf::from(r"C:\Windows\Fonts")),
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        let user_fonts = PathBuf::from(local)
            .join("Microsoft")
            .join("Windows")
            .join("Fonts");
        if user_fonts.is_dir() {
            dirs.push(user_fonts);
        }
    }
    dirs
}

fn is_font_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("ttf")
                || ext.eq_ignore_ascii_case("ttc")
                || ext.eq_ignore_ascii_case("otf")
        })
}

#[cfg(target_os = "ios")]
mod imp {
    #![allow(unsafe_code)]

    use std::ffi::{c_char, c_void, CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_URL_POSIX_PATH_STYLE: isize = 0;
    const FONT_PATH_BUF_BYTES: usize = 1024;

    const PINGFANG_POSTSCRIPT_NAMES: [&[u8]; 2] =
        [b"PingFangSC-Semibold\0", b"PingFangSC-Regular\0"];

    #[link(name = "CoreText", kind = "framework")]
    extern "C" {
        static kCTFontURLAttribute: *mut c_void;
        fn CTFontCreateWithName(name: *mut c_void, size: f64, matrix: *const c_void)
            -> *mut c_void;
        fn CTFontCopyAttribute(font: *mut c_void, attribute: *mut c_void) -> *mut c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const c_char,
            encoding: u32,
        ) -> *mut c_void;
        fn CFURLCopyFileSystemPath(url: *mut c_void, style: isize) -> *mut c_void;
        fn CFStringGetCString(
            string: *mut c_void,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> bool;
        fn CFRelease(cf: *mut c_void);
    }

    pub(super) fn discover_pingfang_font_path() -> Option<PathBuf> {
        for name in PINGFANG_POSTSCRIPT_NAMES {
            if let Some(path) = font_path_for_postscript_name(name) {
                return Some(path);
            }
        }
        None
    }

    fn font_path_for_postscript_name(name: &[u8]) -> Option<PathBuf> {
        // SAFETY: `name` is a static NUL-terminated UTF-8 C string. Every Create/Copy
        // result below is a +1 retained CF object released via `CFRelease` exactly once
        // before any subsequent branch/return, so no early return can leak a CF ref.
        unsafe {
            let cf_name = CFStringCreateWithCString(
                ptr::null(),
                name.as_ptr().cast::<c_char>(),
                K_CF_STRING_ENCODING_UTF8,
            );
            if cf_name.is_null() {
                return None;
            }
            let font = CTFontCreateWithName(cf_name, 12.0, ptr::null());
            CFRelease(cf_name);
            if font.is_null() {
                return None;
            }

            let url = CTFontCopyAttribute(font, kCTFontURLAttribute);
            CFRelease(font);
            if url.is_null() {
                return None;
            }

            let path_str = CFURLCopyFileSystemPath(url, K_CF_URL_POSIX_PATH_STYLE);
            CFRelease(url);
            if path_str.is_null() {
                return None;
            }

            let mut buf = [0 as c_char; FONT_PATH_BUF_BYTES];
            let ok = CFStringGetCString(
                path_str,
                buf.as_mut_ptr(),
                FONT_PATH_BUF_BYTES as isize,
                K_CF_STRING_ENCODING_UTF8,
            );
            CFRelease(path_str);
            if !ok {
                return None;
            }

            let bytes = CStr::from_ptr(buf.as_ptr()).to_bytes();
            if bytes.is_empty() {
                return None;
            }
            let path = PathBuf::from(OsStr::from_bytes(bytes));
            let under_system_fonts = path.starts_with(Path::new("/System/Library/Fonts"));
            if under_system_fonts && super::is_font_extension(&path) && path.is_file() {
                Some(path)
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wolf_shell_font_{label}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn load_font_source_reads_writable_fonts_and_restricts_mmap_to_system_paths() {
        let dir = unique_temp_dir("threshold");

        // Bundled ~772 KiB Lolita.ttf is below 4 MiB and in a user-writable dir -> heap read.
        let small_path = dir.join("Lolita.ttf");
        let small_data = vec![0xABu8; 772 * 1024];
        fs::write(&small_path, &small_data).unwrap();
        assert!(!prefers_mmap(small_data.len() as u64));
        assert!(!prefers_mmap_for_path(&small_path, small_data.len() as u64));
        let small_src = load_font_source(&small_path).expect("load bundled font");
        assert_eq!((*small_src).as_ref(), small_data.as_slice());

        // Even a >= 4 MiB file in a user-writable temp dir must NOT be mmap'd.
        let large_path = dir.join("large_writable.ttc");
        let large_len = (MMAP_THRESHOLD_BYTES as usize) + 4096;
        let large_data: Vec<u8> = (0..large_len).map(|i| (i % 251) as u8).collect();
        fs::write(&large_path, &large_data).unwrap();
        assert!(prefers_mmap(large_data.len() as u64));
        assert!(!is_system_readonly_font_path(&large_path));
        assert!(!prefers_mmap_for_path(&large_path, large_data.len() as u64));
        let large_src = load_font_source(&large_path).expect("heap-read writable large font");
        assert_eq!((*large_src).as_ref().len(), large_len);
        assert_eq!((*large_src).as_ref(), large_data.as_slice());

        // Direct `map_font_file` enforces the read-only system font allowlist.
        let writable_err = match map_font_file(&large_path) {
            Ok(_) => panic!("writable path must fail mmap"),
            Err(err) => err,
        };
        assert_eq!(writable_err.kind(), io::ErrorKind::PermissionDenied);
        let dir_err = match map_font_file(&dir) {
            Ok(_) => panic!("directory must fail mmap"),
            Err(err) => err,
        };
        assert_eq!(dir_err.kind(), io::ErrorKind::PermissionDenied);

        // Internal `map_opened_font_file` maps an already-opened handle when given an
        // approved read-only system path.
        let open_large = File::open(&large_path).expect("open large font");
        let mapped = map_opened_font_file(&open_large, Path::new("/system/fonts/large.ttc"))
            .expect("mmap opened regular file");
        assert_eq!((*mapped).as_ref(), large_data.as_slice());

        // Read-only system font paths qualify for mmap when >= 4 MiB.
        assert!(is_system_readonly_font_path(Path::new(
            "/system/fonts/NotoSansCJK-Regular.ttc"
        )));
        assert!(is_system_readonly_font_path(Path::new(
            r"C:\Windows\Fonts\msyhbd.ttc"
        )));
        assert!(is_system_readonly_font_path(Path::new(
            "/System/Library/Fonts/PingFang.ttc"
        )));
        assert!(!is_system_readonly_font_path(Path::new(
            "work/Data/Lolita.ttf"
        )));
        assert!(!is_system_readonly_font_path(Path::new(
            "/system/fonts/../../tmp/evil.ttf"
        )));

        drop(mapped);
        drop(open_large);
        drop(large_src);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn map_font_file_rejects_writable_temp_file_with_permission_denied() {
        let dir = unique_temp_dir("reject_writable");
        let small = dir.join("bundled.ttf");
        let large = dir.join("large_writable.ttc");
        fs::write(&small, b"bundled-font-bytes").unwrap();
        fs::write(&large, vec![0xCDu8; (MMAP_THRESHOLD_BYTES as usize) + 1024]).unwrap();

        for path in [&small, &large, &dir] {
            let err = match map_font_file(path) {
                Ok(_) => panic!("expected PermissionDenied for {}", path.display()),
                Err(err) => err,
            };
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }

        let traversal = Path::new("/system/fonts/../../tmp/escaped.ttf");
        let err = match map_font_file(traversal) {
            Ok(_) => panic!("expected PermissionDenied for traversal path"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_font_source_uses_heap_path_for_small_and_large_writable_files() {
        let dir = unique_temp_dir("heap_writable");

        let small_path = dir.join("small_bundled.ttf");
        let small_data = vec![0x5Au8; 64 * 1024];
        fs::write(&small_path, &small_data).unwrap();

        let large_path = dir.join("large_writable.ttc");
        let large_len = (MMAP_THRESHOLD_BYTES as usize) + 8192;
        let large_data: Vec<u8> = (0..large_len).map(|i| ((i * 31) % 251) as u8).collect();
        fs::write(&large_path, &large_data).unwrap();

        let small_src = load_font_source(&small_path).expect("load small writable font");
        let large_src = load_font_source(&large_path).expect("load large writable font");
        assert_eq!((*small_src).as_ref(), small_data.as_slice());
        assert_eq!((*large_src).as_ref(), large_data.as_slice());

        // Truncating and deleting the backing files while holding the returned sources
        // succeeds on Windows (no active mmap lock) and preserves all bytes without SIGBUS.
        fs::write(&small_path, b"").expect("truncate small writable font");
        fs::write(&large_path, b"").expect("truncate large writable font");
        fs::remove_file(&small_path).expect("remove small writable font");
        fs::remove_file(&large_path).expect("remove large writable font");
        assert_eq!((*small_src).as_ref(), small_data.as_slice());
        assert_eq!((*large_src).as_ref(), large_data.as_slice());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn map_font_file_rejects_empty_files() {
        let dir = unique_temp_dir("empty");
        let empty = dir.join("empty.ttf");
        fs::write(&empty, b"").unwrap();

        let perm_err = match map_font_file(&empty) {
            Ok(_) => panic!("writable empty file must fail mmap"),
            Err(err) => err,
        };
        assert_eq!(perm_err.kind(), io::ErrorKind::PermissionDenied);

        let file = File::open(&empty).expect("open empty file");
        let err = match map_opened_font_file(&file, Path::new("/system/fonts/empty.ttf")) {
            Ok(_) => panic!("empty file must fail mmap"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        drop(file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discover_font_in_follows_system_then_bundled_precedence() {
        let dir = unique_temp_dir("discover");
        let sys_dir = dir.join("sysfonts");
        let data_root = dir.join("Data");
        let font_sub = data_root.join("Font");
        fs::create_dir_all(&sys_dir).unwrap();
        fs::create_dir_all(&font_sub).unwrap();

        // Empty directories return None.
        assert_eq!(
            discover_font_in(&data_root, std::slice::from_ref(&sys_dir)),
            None
        );

        // Fallback custom font in data_root/Font/*.ttf.
        let custom = font_sub.join("CustomCJK.ttf");
        fs::write(&custom, b"dummy").unwrap();
        assert_eq!(
            discover_font_in(&data_root, std::slice::from_ref(&sys_dir)),
            Some(custom.clone())
        );

        // Bundled data_root/Lolita.ttf takes priority over arbitrary Font/*.ttf.
        let lolita = data_root.join("Lolita.ttf");
        fs::write(&lolita, b"dummy").unwrap();
        assert_eq!(
            discover_font_in(&data_root, std::slice::from_ref(&sys_dir)),
            Some(lolita.clone())
        );

        // Windows system font msyh.ttc takes priority over bundled Lolita.ttf.
        let msyh = sys_dir.join("msyh.ttc");
        fs::write(&msyh, b"dummy").unwrap();
        assert_eq!(
            discover_font_in(&data_root, std::slice::from_ref(&sys_dir)),
            Some(msyh.clone())
        );

        // msyhbd.ttc takes priority over msyh.ttc.
        let msyhbd = sys_dir.join("msyhbd.ttc");
        fs::write(&msyhbd, b"dummy").unwrap();
        assert_eq!(discover_font_in(&data_root, &[sys_dir]), Some(msyhbd));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discover_primary_font_in_prefers_bundled_over_system_on_all_platforms() {
        let dir = unique_temp_dir("primary_precedence");
        let sys_dir = dir.join("sysfonts");
        let data_root = dir.join("Data");
        let font_sub = data_root.join("Font");
        fs::create_dir_all(&sys_dir).unwrap();
        fs::create_dir_all(&font_sub).unwrap();

        let msyh = sys_dir.join("msyh.ttc");
        fs::write(&msyh, b"system-msyh").unwrap();

        // When no bundled font exists, both desktop and mobile fall back to system CJK fonts.
        assert_eq!(
            discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), false),
            Some(msyh.clone())
        );
        assert_eq!(
            discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), true),
            Some(msyh)
        );

        let msyhbd = sys_dir.join("msyhbd.ttc");
        fs::write(&msyhbd, b"system-ttc").unwrap();
        assert_eq!(
            discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), false),
            Some(msyhbd.clone())
        );
        assert_eq!(
            discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), true),
            Some(msyhbd)
        );

        // Once a bundled font exists in data_root/Font, both desktop and touch prefer it over system fonts.
        let custom = font_sub.join("CustomSubset.ttf");
        fs::write(&custom, b"bundled-custom").unwrap();
        assert_eq!(
            discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), false),
            Some(custom.clone())
        );
        assert_eq!(
            discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), true),
            Some(custom)
        );

        // Named bundled Lolita.ttf wins over arbitrary Font/*.ttf and system fonts on all platforms.
        let lolita = data_root.join("Lolita.ttf");
        fs::write(&lolita, b"bundled-lolita").unwrap();
        assert_eq!(
            discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), false),
            Some(lolita.clone())
        );
        assert_eq!(
            discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), true),
            Some(lolita)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discover_cjk_fallback_in_selects_first_existing_and_roundtrips_mmap() {
        let dir = unique_temp_dir("cjk_fallback");
        let missing = dir.join("NotoSansCJK-Regular.ttc");
        let present_first = dir.join("NotoSansCJK-Bold.ttc");
        let present_second = dir.join("DroidSansFallback.ttf");

        let payload_len = (MMAP_THRESHOLD_BYTES as usize) + 8192;
        let payload: Vec<u8> = (0..payload_len).map(|i| ((i * 17) % 251) as u8).collect();
        fs::write(&present_first, &payload).unwrap();
        fs::write(&present_second, b"secondary-fallback").unwrap();

        // Non-existent list returns None.
        assert_eq!(
            discover_cjk_fallback_in(std::slice::from_ref(&missing)),
            None
        );

        // Directory entries are ignored; first existing regular file wins.
        let found = discover_cjk_fallback_in(&[
            dir.clone(),
            missing,
            present_first.clone(),
            present_second,
        ]);
        assert_eq!(found, Some(present_first));

        // Lazy-loaded fallback at or above MMAP_THRESHOLD_BYTES maps cleanly with zero-copy access.
        let fallback_path = found.expect("fallback font path");
        assert!(prefers_mmap(payload.len() as u64));
        let mapped = load_font_source(&fallback_path).expect("mmap lazy CJK fallback");
        assert_eq!((*mapped).as_ref(), payload.as_slice());

        // Verify Android candidate table covers AOSP + OEM paths under `/system/fonts/`.
        assert!(ANDROID_CJK_CANDIDATES.len() >= 10);
        assert!(ANDROID_CJK_CANDIDATES
            .iter()
            .all(|p| p.starts_with("/system/fonts/")));
        assert!(ANDROID_CJK_CANDIDATES.contains(&"/system/fonts/MiSansVF.ttf"));
        assert!(ANDROID_CJK_CANDIDATES.contains(&"/system/fonts/HarmonyOS_Sans_SC_Regular.ttf"));
        assert!(ANDROID_CJK_CANDIDATES.contains(&"/system/fonts/OPPOSans-Regular.ttf"));
        assert!(ANDROID_CJK_CANDIDATES.contains(&"/system/fonts/SysFont-Regular.ttf"));

        drop(mapped);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discover_cjk_fallback_in_dir_finds_oem_and_hinted_fonts() {
        let dir = unique_temp_dir("oem_scan");

        // Empty dir returns None.
        assert_eq!(discover_cjk_fallback_in_dir(&dir), None);

        // Non-CJK Latin font is not matched by hint pass.
        fs::write(dir.join("Roboto-Regular.ttf"), b"not-a-real-ttf").unwrap();
        assert_eq!(discover_cjk_fallback_in_dir(&dir), None);

        // OEM font matched via filename hint.
        let custom_oem = dir.join("VendorHansFallback.ttf");
        fs::write(&custom_oem, b"oem-hinted").unwrap();
        assert_eq!(discover_cjk_fallback_in_dir(&dir), Some(custom_oem.clone()));

        // Known OEM candidate (`MiSansVF.ttf`) takes priority over generic hint.
        let misans = dir.join("MiSansVF.ttf");
        fs::write(&misans, b"misans").unwrap();
        assert_eq!(discover_cjk_fallback_in_dir(&dir), Some(misans));

        // Higher-priority candidate (`NotoSansSC-Regular.ttf`) wins over `MiSansVF.ttf`.
        let noto_sc = dir.join("NotoSansSC-Regular.ttf");
        fs::write(&noto_sc, b"noto-sc").unwrap();
        assert_eq!(discover_cjk_fallback_in_dir(&dir), Some(noto_sc));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundled_font_candidates_prioritize_lolita_then_noto_sc() {
        assert_eq!(BUNDLED_FONT_CANDIDATES[0], "Lolita.ttf");
        assert_eq!(BUNDLED_FONT_CANDIDATES[1], "NotoSansCJKsc-Bold.otf");

        let dir = unique_temp_dir("bundled_noto_priority");
        let font_sub = dir.join("Font");
        fs::create_dir_all(&font_sub).unwrap();

        let jp_bundled = font_sub.join("07やさしさゴシックボールド.ttf");
        fs::write(&jp_bundled, b"jp-bundled").unwrap();

        // NotoSansCJKsc-Bold.otf injected at data_root root outranks data_root/Font/*.ttf.
        let noto = dir.join("NotoSansCJKsc-Bold.otf");
        fs::write(&noto, b"noto-sc").unwrap();
        assert_eq!(discover_bundled_font(&dir), Some(noto.clone()));

        // Lolita.ttf stays highest priority over NotoSansCJKsc-Bold.otf.
        let lolita = dir.join("Lolita.ttf");
        fs::write(&lolita, b"lolita").unwrap();
        assert_eq!(discover_bundled_font(&dir), Some(lolita));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ios_cjk_fallback_in_respects_priority_and_regular_files() {
        assert_eq!(
            IOS_CJK_CANDIDATES,
            &[
                "/System/Library/Fonts/LanguageSupport/PingFang.ttc",
                "/System/Library/Fonts/Core/PingFang.ttc",
            ]
        );

        let dir = unique_temp_dir("ios_cjk_fallback");
        let language_support_dir = dir.join("LanguageSupport");
        fs::create_dir_all(&language_support_dir).unwrap();

        let language_support = language_support_dir.join("PingFang.ttc");
        let core = dir.join("Core").join("PingFang.ttc");
        let core_parent = core.parent().unwrap();
        fs::create_dir_all(core_parent).unwrap();

        let ordered = vec![language_support.clone(), core.clone()];
        assert_eq!(discover_ios_cjk_fallback_in(&ordered), None);

        fs::write(&core, b"core-pingfang").unwrap();
        assert_eq!(discover_ios_cjk_fallback_in(&ordered), Some(core.clone()));

        // Higher-priority candidate wins once both exist; directories are skipped.
        fs::write(&language_support, b"ls-pingfang").unwrap();
        assert_eq!(
            discover_ios_cjk_fallback_in(&ordered),
            Some(language_support.clone())
        );
        assert_eq!(
            discover_ios_cjk_fallback_in(&[
                language_support_dir,
                core.clone(),
                language_support.clone(),
            ]),
            Some(core)
        );
        assert_eq!(discover_ios_cjk_fallback_in(&[]), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    fn discover_ios_cjk_fallback_returns_none_on_non_apple_hosts() {
        assert_eq!(discover_ios_cjk_fallback(), None);
    }
}
