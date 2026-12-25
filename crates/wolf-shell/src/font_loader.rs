//! Zero-copy memory-mapped font loading and desktop CJK font discovery.
//!
//! Large system font collections (such as Windows `msyhbd.ttc` at ~17 MB or Android
//! `NotoSansCJK*.ttc` at 18–35 MB) are mapped read-only via `memmap2` and exposed as
//! `Arc<dyn AsRef<[u8]> + Send + Sync>` so `wolf-render` (`#![forbid(unsafe_code)]`)
//! can hand them straight to `fontdb::Source::Binary` with zero heap duplication.

use std::fs::{self, File};
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Files at or above this threshold (256 KiB) are loaded via read-only `mmap`.
/// Smaller bundled subset fonts are read into a heap `Vec<u8>` to avoid Windows file
/// locking on tiny local assets.
pub const MMAP_THRESHOLD_BYTES: u64 = 256 * 1024;

/// Preferred Windows CJK system font filenames in descending priority.
pub const WINDOWS_FONT_CANDIDATES: &[&str] =
    &["msyhbd.ttc", "msyh.ttc", "YuGothB.ttc", "msgothic.ttc"];

/// Standard Android system CJK font paths in descending priority for lazy fallback.
pub const ANDROID_CJK_CANDIDATES: &[&str] = &[
    "/system/fonts/NotoSansCJK-Regular.ttc",
    "/system/fonts/NotoSansCJK-Bold.ttc",
    "/system/fonts/NotoSansSC-Regular.otf",
    "/system/fonts/NotoSansJP-Regular.otf",
    "/system/fonts/DroidSansFallback.ttf",
];

/// Known bundled font filenames checked under `data_root` and `data_root/Font(s)`.
pub const BUNDLED_FONT_CANDIDATES: &[&str] = &[
    "Lolita.ttf",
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

/// Returns true when a font file of `byte_len` bytes should be memory-mapped instead
/// of copied into heap memory.
#[must_use]
pub const fn prefers_mmap(byte_len: u64) -> bool {
    byte_len >= MMAP_THRESHOLD_BYTES
}

/// Maps `path` read-only into memory and wraps it as an `Arc<dyn AsRef<[u8]> + Send + Sync>`.
pub fn map_font_file(path: &Path) -> io::Result<Arc<dyn AsRef<[u8]> + Send + Sync>> {
    let file = File::open(path)?;
    if file.metadata()?.len() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cannot map an empty font file",
        ));
    }

    #[allow(unsafe_code)]
    let mmap = {
        // SAFETY: `file` is opened strictly read-only, the mapping is never mutated,
        // and desktop/Android system or bundled font files are immutable for the
        // lifetime of the process.
        unsafe { memmap2::Mmap::map(&file)? }
    };

    let font: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(MmapFont(mmap));
    Ok(font)
}

/// Loads a font file into a shared byte source for `fontdb::Source::Binary`.
///
/// Files at or above [`MMAP_THRESHOLD_BYTES`] (256 KiB) are zero-copy memory-mapped;
/// smaller bundled fonts are read into `Arc<Vec<u8>>` to avoid Windows file locking.
pub fn load_font_source(path: &Path) -> io::Result<Arc<dyn AsRef<[u8]> + Send + Sync>> {
    let meta = fs::metadata(path)?;
    if prefers_mmap(meta.len()) {
        map_font_file(path)
    } else {
        let bytes = fs::read(path)?;
        let font: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(bytes);
        Ok(font)
    }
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

/// Discovers the primary font file for `data_root`, taking mobile/touch startup latency
/// into account.
///
/// * When `touch_mode || cfg!(target_os = "android")`, checks bundled fonts under
///   `data_root`, `data_root/Font`, and `data_root/Fonts` FIRST (so mobile devices boot
///   immediately with the lightweight bundled subset font instead of eagerly parsing an
///   18–35 MB system `.ttc`), falling back to system CJK fonts only if no bundled font
///   is present.
/// * On desktop (`!touch_mode && !cfg!(target_os = "android")`), preserves the exact
///   [`discover_desktop_font`] precedence (`system > bundled > POSIX CJK`).
#[must_use]
pub fn discover_primary_font(data_root: &Path, touch_mode: bool) -> Option<PathBuf> {
    if touch_mode || cfg!(target_os = "android") {
        let system_dirs = windows_system_font_dirs();
        discover_bundled_font(data_root)
            .or_else(|| {
                if cfg!(target_os = "android") {
                    discover_android_cjk_fallback()
                } else {
                    None
                }
            })
            .or_else(|| discover_windows_font_in(&system_dirs))
            .or_else(discover_posix_cjk_font)
    } else {
        discover_desktop_font(data_root)
    }
}

/// Deterministic primary font discovery over explicit system font directories and
/// `data_root`, switching precedence between mobile (`bundled > system`) and desktop
/// (`system > bundled`).
///
/// Exposed for unit testing without depending on host OS fonts.
#[must_use]
pub fn discover_primary_font_in(
    data_root: &Path,
    windows_font_dirs: &[PathBuf],
    touch_mode: bool,
) -> Option<PathBuf> {
    if touch_mode || cfg!(target_os = "android") {
        discover_bundled_font(data_root).or_else(|| discover_windows_font_in(windows_font_dirs))
    } else {
        discover_font_in(data_root, windows_font_dirs)
    }
}

/// Returns the first candidate path that exists as a regular file, for lazy on-demand
/// `mmap` CJK fallback loading when `TextStats::missing` reports uncovered code points.
#[must_use]
pub fn discover_cjk_fallback_in(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|path| path.is_file()).cloned()
}

/// Discovers the first available Android system CJK font from [`ANDROID_CJK_CANDIDATES`]
/// for lazy on-demand `mmap` fallback loading.
#[must_use]
pub fn discover_android_cjk_fallback() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = ANDROID_CJK_CANDIDATES.iter().map(PathBuf::from).collect();
    discover_cjk_fallback_in(&candidates)
}

/// Deterministic font discovery over explicit system font directories and `data_root`.
///
/// Exposed for unit testing without depending on host OS fonts.
#[must_use]
pub fn discover_font_in(data_root: &Path, windows_font_dirs: &[PathBuf]) -> Option<PathBuf> {
    discover_windows_font_in(windows_font_dirs).or_else(|| discover_bundled_font(data_root))
}

fn discover_windows_font_in(windows_font_dirs: &[PathBuf]) -> Option<PathBuf> {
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

fn discover_posix_cjk_font() -> Option<PathBuf> {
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

fn windows_system_font_dirs() -> Vec<PathBuf> {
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
    fn load_font_source_reads_small_files_and_mmaps_large_files() {
        let dir = unique_temp_dir("threshold");

        let small_path = dir.join("small.ttf");
        let small_data = b"small-subset-font-bytes".to_vec();
        fs::write(&small_path, &small_data).unwrap();
        assert!(!prefers_mmap(small_data.len() as u64));
        let small_src = load_font_source(&small_path).expect("load small font");
        assert_eq!((*small_src).as_ref(), small_data.as_slice());

        let large_path = dir.join("large.ttc");
        let large_len = (MMAP_THRESHOLD_BYTES as usize) + 4096;
        let large_data: Vec<u8> = (0..large_len).map(|i| (i % 251) as u8).collect();
        fs::write(&large_path, &large_data).unwrap();
        assert!(prefers_mmap(large_data.len() as u64));
        let large_src = load_font_source(&large_path).expect("mmap large font");
        assert_eq!((*large_src).as_ref().len(), large_len);
        assert_eq!((*large_src).as_ref(), large_data.as_slice());

        // Drop the mmap handle before removing the directory on Windows.
        drop(large_src);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn map_font_file_rejects_empty_files() {
        let dir = unique_temp_dir("empty");
        let empty = dir.join("empty.ttf");
        fs::write(&empty, b"").unwrap();
        let err = match map_font_file(&empty) {
            Ok(_) => panic!("empty file must fail mmap"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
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
    fn discover_primary_font_in_prefers_bundled_on_mobile_and_system_on_desktop() {
        let dir = unique_temp_dir("primary_precedence");
        let sys_dir = dir.join("sysfonts");
        let data_root = dir.join("Data");
        let font_sub = data_root.join("Font");
        fs::create_dir_all(&sys_dir).unwrap();
        fs::create_dir_all(&font_sub).unwrap();

        let msyhbd = sys_dir.join("msyhbd.ttc");
        fs::write(&msyhbd, b"system-ttc").unwrap();

        // With no bundled font present, mobile touch mode falls back to system font.
        assert_eq!(
            discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), true),
            Some(msyhbd.clone())
        );

        // Once a bundled font exists in data_root/Font, touch mode prefers it over system fonts.
        let custom = font_sub.join("CustomSubset.ttf");
        fs::write(&custom, b"bundled-custom").unwrap();
        assert_eq!(
            discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), true),
            Some(custom.clone())
        );

        // Named bundled Lolita.ttf wins over arbitrary Font/*.ttf in touch mode.
        let lolita = data_root.join("Lolita.ttf");
        fs::write(&lolita, b"bundled-lolita").unwrap();
        assert_eq!(
            discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), true),
            Some(lolita.clone())
        );

        // Desktop mode (when not compiled for Android) keeps system-first precedence.
        if !cfg!(target_os = "android") {
            assert_eq!(
                discover_primary_font_in(&data_root, std::slice::from_ref(&sys_dir), false),
                Some(msyhbd)
            );
        }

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

        // Verify Android candidate table stays non-empty and rooted under `/system/fonts/`.
        assert!(ANDROID_CJK_CANDIDATES.len() >= 5);
        assert!(ANDROID_CJK_CANDIDATES
            .iter()
            .all(|p| p.starts_with("/system/fonts/")));

        drop(mapped);
        let _ = fs::remove_dir_all(&dir);
    }
}
