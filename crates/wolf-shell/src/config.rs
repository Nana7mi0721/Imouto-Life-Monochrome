//! Front-end configuration (`frontend.cfg`) parser, atomic writer, and legacy Godot discovery.
//!
//! Stores host-only display and convenience preferences. Gameplay state and retail
//! audio/key settings remain exclusively inside the WOLF save files.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::cli::{EyeCarePreset, FpsTier, LaunchOptions, ScalePreset};
use crate::frame_pacing::RefreshCap;

/// Canonical filename for frontend preferences.
pub const CONFIG_FILENAME: &str = "frontend.cfg";

/// Minimum valid daily auto-save slot number.
pub const AUTO_SAVE_SLOT_MIN: u32 = 1;

/// Maximum valid daily auto-save slot number.
pub const AUTO_SAVE_SLOT_MAX: u32 = 20;

/// Default desktop window width in pixels (native logical width), used when migrating
/// legacy Godot `window_position="x,y"` entries that only stored position.
pub const DEFAULT_WINDOW_WIDTH: u32 = 1024;

/// Default desktop window height in pixels (native logical height), used when migrating
/// legacy Godot `window_position="x,y"` entries that only stored position.
pub const DEFAULT_WINDOW_HEIGHT: u32 = 576;

/// Process-local monotonic counter for collision-free atomic temp files.
static ATOMIC_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Saved desktop window outer geometry in physical pixels.
///
/// Only persisted when the window is neither minimized nor maximized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowRect {
    /// Window X coordinate (may be negative on secondary monitors).
    pub x: i32,
    /// Window Y coordinate (may be negative on secondary monitors).
    pub y: i32,
    /// Window width in pixels.
    pub width: u32,
    /// Window height in pixels.
    pub height: u32,
}

impl WindowRect {
    /// Returns true if width and height are non-zero.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.width > 0 && self.height > 0
    }

    /// Parses `"x,y,width,height"`.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let stripped = unquote(raw.trim());
        let mut parts = stripped.split(',').map(str::trim);
        let x = parts.next()?.parse::<i32>().ok()?;
        let y = parts.next()?.parse::<i32>().ok()?;
        let width = parts.next()?.parse::<u32>().ok()?;
        let height = parts.next()?.parse::<u32>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let rect = Self {
            x,
            y,
            width,
            height,
        };
        rect.is_valid().then_some(rect)
    }

    /// Parses legacy Godot position formats (`"x,y"` or `Vector2i(x, y)`) and fills in the
    /// native `1024x576` default window dimensions.
    #[must_use]
    pub fn parse_legacy_position(raw: &str) -> Option<Self> {
        let stripped = unquote(raw.trim()).trim();
        let coords = if stripped.len() >= 10
            && stripped[..9].eq_ignore_ascii_case("vector2i(")
            && stripped.ends_with(')')
        {
            &stripped[9..stripped.len() - 1]
        } else {
            stripped
        };
        let mut parts = coords.split(',').map(str::trim);
        let x = parts.next()?.parse::<i32>().ok()?;
        let y = parts.next()?.parse::<i32>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            x,
            y,
            width: DEFAULT_WINDOW_WIDTH,
            height: DEFAULT_WINDOW_HEIGHT,
        })
    }

    /// Formats as `"x,y,width,height"`.
    #[must_use]
    pub fn format(self) -> String {
        format!("{},{},{},{}", self.x, self.y, self.width, self.height)
    }
}

/// Host shell preferences persisted to `frontend.cfg`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontendConfig {
    /// Multiplicative eye-care tone preset.
    pub eye_care: EyeCarePreset,
    /// Logical-to-window scaling mode.
    pub scale_mode: ScalePreset,
    /// Daily auto-save slot (`None` = disabled, `Some(1..=20)` = target slot).
    pub auto_save_slot: Option<u32>,
    /// Whether to restore desktop window position and size across launches.
    pub remember_window: bool,
    /// Optional explicit idle-throttle preference (`None` defers to platform default).
    pub idle_throttle: Option<bool>,
    /// Presentation refresh tier (legacy `fps_tier`; `med`/`low` select 30/15 Hz power steps).
    pub fps_tier: FpsTier,
    /// Presentation FPS cap (`target_fps=auto|60|80|90|120`); `Auto` follows platform default.
    pub target_fps: RefreshCap,
    /// Last non-minimized, non-maximized window rectangle.
    pub window_rect: Option<WindowRect>,
    /// Launch in borderless fullscreen.
    pub fullscreen: bool,
    /// Show FPS telemetry in the desktop window title bar.
    pub show_fps_title: bool,
    /// Whether the quick dock is visible (on touch / mobile sessions).
    pub dock_visible: bool,
    /// Marker recording that one-time migration from legacy Godot config completed.
    pub migrated_from_godot: bool,
}

impl Default for FrontendConfig {
    fn default() -> Self {
        Self {
            eye_care: EyeCarePreset::Off,
            scale_mode: ScalePreset::FitNearest,
            auto_save_slot: Some(1),
            remember_window: true,
            idle_throttle: None,
            fps_tier: FpsTier::High,
            target_fps: RefreshCap::Auto,
            window_rect: None,
            fullscreen: false,
            show_fps_title: false,
            dock_visible: true,
            migrated_from_godot: false,
        }
    }
}

impl FrontendConfig {
    /// Records the window geometry only when `remember_window` is enabled and the
    /// window is in a normal (non-minimized, non-maximized) state.
    pub fn record_window_rect(&mut self, rect: WindowRect, minimized: bool, maximized: bool) {
        if self.remember_window && !minimized && !maximized && rect.is_valid() {
            self.window_rect = Some(rect);
        }
    }

    /// Parses an INI-formatted `frontend.cfg` string.
    ///
    /// Unknown keys, comments, and unrelated sections are silently ignored so forward-
    /// and backward-compatible configs load cleanly. Legacy Godot `FrontendConfig.gd`
    /// keys (`filter_mode`, `touch_dock`, `window_position`) are also accepted.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        Self::parse_with_scale(text, ScalePreset::parse)
    }

    fn parse_godot(text: &str) -> Self {
        let mut cfg = Self::parse_with_scale(text, |value| match value {
            "0" => Some(ScalePreset::FitNearest),
            "1" => Some(ScalePreset::FitLinear),
            _ => ScalePreset::parse(value),
        });
        cfg.migrated_from_godot = true;
        cfg
    }

    fn parse_with_scale(text: &str, parse_scale: fn(&str) -> Option<ScalePreset>) -> Self {
        let mut cfg = Self::default();
        let mut in_frontend_section = true;

        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let section = line[1..line.len() - 1].trim();
                in_frontend_section = section.eq_ignore_ascii_case("frontend");
                continue;
            }
            if !in_frontend_section {
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                continue;
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = unquote(raw_val.trim());

            match key.as_str() {
                "eye_care" | "filter_mode" => {
                    if let Some(preset) = EyeCarePreset::parse(val) {
                        cfg.eye_care = preset;
                    }
                }
                "scale_mode" => {
                    if let Some(scale) = parse_scale(val) {
                        cfg.scale_mode = scale;
                    }
                }
                "auto_save_slot" => {
                    let lower = val.to_ascii_lowercase();
                    if matches!(lower.as_str(), "0" | "off" | "none" | "false") {
                        cfg.auto_save_slot = None;
                    } else if let Ok(slot) = lower.parse::<u32>() {
                        if slot == 0 {
                            cfg.auto_save_slot = None;
                        } else {
                            cfg.auto_save_slot =
                                Some(slot.clamp(AUTO_SAVE_SLOT_MIN, AUTO_SAVE_SLOT_MAX));
                        }
                    }
                }
                "remember_window" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.remember_window = b;
                    }
                }
                "idle_throttle" => {
                    let lower = val.to_ascii_lowercase();
                    if matches!(lower.as_str(), "" | "auto" | "default" | "none") {
                        cfg.idle_throttle = None;
                    } else if let Some(b) = parse_bool(val) {
                        cfg.idle_throttle = Some(b);
                    }
                }
                "fps_tier" => {
                    if let Some(tier) = FpsTier::parse(val) {
                        cfg.fps_tier = tier;
                    }
                }
                "target_fps" => {
                    if let Some(cap) = RefreshCap::parse(val) {
                        cfg.target_fps = cap;
                    }
                }
                "window_rect" | "window_position" => {
                    if val.is_empty() || val.eq_ignore_ascii_case("none") {
                        cfg.window_rect = None;
                    } else if let Some(rect) =
                        WindowRect::parse(val).or_else(|| WindowRect::parse_legacy_position(val))
                    {
                        cfg.window_rect = Some(rect);
                    }
                }
                "fullscreen" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.fullscreen = b;
                    }
                }
                "show_fps_title" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.show_fps_title = b;
                    }
                }
                "dock_visible" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.dock_visible = b;
                    }
                }
                // Godot's `touch_dock`: 0 = auto-fade visible, 1 = hidden.
                "touch_dock" => {
                    if let Ok(code) = val.parse::<i32>() {
                        cfg.dock_visible = code == 0;
                    }
                }
                "migrated_from_godot" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.migrated_from_godot = b;
                    }
                }
                _ => {}
            }
        }

        cfg
    }

    /// Serializes this configuration to canonical INI text under `[frontend]`.
    #[must_use]
    pub fn serialize(&self) -> String {
        let mut out = String::from("[frontend]\n");
        out.push_str(&format!("eye_care={}\n", self.eye_care.as_str()));
        out.push_str(&format!("scale_mode={}\n", self.scale_mode.as_str()));
        match self.auto_save_slot {
            Some(slot) => out.push_str(&format!(
                "auto_save_slot={}\n",
                slot.clamp(AUTO_SAVE_SLOT_MIN, AUTO_SAVE_SLOT_MAX)
            )),
            None => out.push_str("auto_save_slot=0\n"),
        }
        out.push_str(&format!("remember_window={}\n", self.remember_window));
        match self.idle_throttle {
            Some(v) => out.push_str(&format!("idle_throttle={v}\n")),
            None => out.push_str("idle_throttle=auto\n"),
        }
        out.push_str(&format!("fps_tier={}\n", self.fps_tier.as_str()));
        out.push_str(&format!("target_fps={}\n", self.target_fps.as_str()));
        if let Some(rect) = self.window_rect.filter(|r| r.is_valid()) {
            out.push_str(&format!("window_rect={}\n", rect.format()));
        } else {
            out.push_str("window_rect=\n");
        }
        out.push_str(&format!("fullscreen={}\n", self.fullscreen));
        out.push_str(&format!("show_fps_title={}\n", self.show_fps_title));
        out.push_str(&format!("dock_visible={}\n", self.dock_visible));
        out.push_str(&format!(
            "migrated_from_godot={}\n",
            self.migrated_from_godot
        ));
        out
    }

    /// Loads and parses `frontend.cfg` from `path`.
    pub fn load(path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        Ok(Self::parse(&text))
    }

    /// Loads `frontend.cfg` from `path`, falling back to defaults if the file is absent.
    #[must_use]
    pub fn load_or_default(path: &Path) -> Self {
        Self::load(path).unwrap_or_default()
    }

    pub(crate) fn load_or_migrate(
        path: &Path,
        legacy_godot: Option<&Path>,
        headless: bool,
    ) -> Self {
        if path.is_file() {
            return Self::load_or_default(path);
        }
        let Some(text) = legacy_godot.and_then(|legacy| fs::read_to_string(legacy).ok()) else {
            return Self::default();
        };
        let migrated = Self::parse_godot(&text);
        if !headless {
            let _ = migrated.save_atomic(path);
        }
        migrated
    }

    /// Atomically writes `frontend.cfg` via a sibling `.tmp` file and rename.
    pub fn save_atomic(&self, path: &Path) -> io::Result<()> {
        write_text_atomic(path, &self.serialize())
    }
}

/// Tracks one-shot CLI configuration overrides so transient command-line flags affect the
/// running session without silently overwriting the user's persisted `frontend.cfg`.
///
/// When the user interactively edits a field during the session (e.g. via hotkeys or the
/// quick-settings panel), call the corresponding `clear_*` method so the interactive
/// change is persisted on exit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CliConfigOverrides {
    /// One-shot `--scale` override.
    pub scale_mode: Option<ScalePreset>,
    /// One-shot `--eye-care` override.
    pub eye_care: Option<EyeCarePreset>,
    /// One-shot `--fps-tier` override.
    pub fps_tier: Option<FpsTier>,
    /// One-shot `--fullscreen` override.
    pub fullscreen: bool,
    /// One-shot `--window-size` override (takes precedence over fullscreen).
    pub window_size: Option<(u32, u32)>,
}

impl CliConfigOverrides {
    /// Captures display-related CLI overrides from parsed [`LaunchOptions`].
    #[must_use]
    pub const fn from_launch_options(opts: &LaunchOptions) -> Self {
        Self {
            scale_mode: opts.scale,
            eye_care: opts.eye_care,
            fps_tier: opts.fps_tier,
            fullscreen: opts.fullscreen,
            window_size: opts.window_size,
        }
    }

    /// Returns a runtime copy of `persisted` with any active CLI overrides applied.
    #[must_use]
    pub fn apply(&self, persisted: &FrontendConfig) -> FrontendConfig {
        let mut effective = persisted.clone();
        if let Some(scale) = self.scale_mode {
            effective.scale_mode = scale;
        }
        if let Some(eye_care) = self.eye_care {
            effective.eye_care = eye_care;
        }
        if let Some(fps_tier) = self.fps_tier {
            effective.fps_tier = fps_tier;
        }
        if self.fullscreen {
            effective.fullscreen = true;
        }
        if self.window_size.is_some() {
            effective.fullscreen = false;
        }
        effective
    }

    /// Produces the [`FrontendConfig`] to persist to disk by taking `runtime` and
    /// restoring any fields that are still actively overridden by CLI flags from
    /// `persisted`.
    #[must_use]
    pub fn merge_for_save(
        &self,
        persisted: &FrontendConfig,
        runtime: &FrontendConfig,
    ) -> FrontendConfig {
        let mut out = runtime.clone();
        if self.scale_mode.is_some() {
            out.scale_mode = persisted.scale_mode;
        }
        if self.eye_care.is_some() {
            out.eye_care = persisted.eye_care;
        }
        if self.fps_tier.is_some() {
            out.fps_tier = persisted.fps_tier;
            out.target_fps = persisted.target_fps;
        }
        if self.fullscreen {
            out.fullscreen = persisted.fullscreen;
        }
        if self.window_size.is_some() {
            out.window_rect = persisted.window_rect;
            out.fullscreen = persisted.fullscreen;
        }
        out
    }

    /// Marks `scale_mode` as interactively modified so future saves persist it.
    pub fn clear_scale(&mut self) {
        self.scale_mode = None;
    }

    /// Marks `eye_care` as interactively modified so future saves persist it.
    pub fn clear_eye_care(&mut self) {
        self.eye_care = None;
    }

    /// Marks `fps_tier` as interactively modified so future saves persist it.
    pub fn clear_fps_tier(&mut self) {
        self.fps_tier = None;
    }

    /// Marks `fullscreen` as interactively modified so future saves persist it.
    pub fn clear_fullscreen(&mut self) {
        self.fullscreen = false;
    }
}

/// Builds the expected legacy Godot `frontend.cfg` path inside a Windows `APPDATA` root.
#[must_use]
pub fn legacy_godot_config_in_appdata(appdata: &Path) -> PathBuf {
    appdata
        .join("Godot")
        .join("app_userdata")
        .join(crate::platform::LEGACY_GODOT_APP_NAME)
        .join(CONFIG_FILENAME)
}

/// Probes for a legacy Godot `frontend.cfg` in the platform's Godot `app_userdata`
/// directory (Windows `%APPDATA%`, macOS `~/Library/Application Support`, Linux
/// `$XDG_DATA_HOME` / `~/.local/share`).
#[must_use]
pub fn discover_legacy_godot_config() -> Option<PathBuf> {
    use crate::platform::{CurrentPlatform, PlatformServices};

    CurrentPlatform::legacy_godot_config()
}

/// Returns `true` when `meta` describes a symlink (or, on Windows, any reparse point).
pub(crate) fn is_symlink_or_reparse_meta(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn check_target_not_symlink(target: &Path) -> io::Result<()> {
    match fs::symlink_metadata(target) {
        Ok(meta) => {
            if is_symlink_or_reparse_meta(&meta) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "refusing to overwrite symlink or reparse point: {}",
                        target.display()
                    ),
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Writes UTF-8 text atomically using a unique PID/sequence sibling `.tmp` file followed
/// by rename, cleaning up the temporary file on any write or rename failure.
///
/// Fails closed if `target` is a symlink or (on Windows) a reparse point.
/// Shared by `config` and `flight_recorder` to guarantee crash-safe persistence on
/// Windows and POSIX filesystems alike without concurrent `.tmp` collisions.
pub(crate) fn write_text_atomic(target: &Path, content: &str) -> io::Result<()> {
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    check_target_not_symlink(target)?;

    let pid = std::process::id();
    let seq = ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = sibling_with_suffix(target, &format!(".{pid}.{seq}.tmp"));

    let write_res = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = check_target_not_symlink(target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let rename_res = match fs::rename(&tmp_path, target) {
        Ok(()) => Ok(()),
        Err(_) if target.exists() => {
            if let Err(err) = check_target_not_symlink(target) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
            // Fallback swap when the target cannot be overwritten directly by rename.
            let swap_path = sibling_with_suffix(target, &format!(".{pid}.{seq}.swap.tmp"));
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
        sync_parent_dir_best_effort(target);
    }
    rename_res
}

/// Best-effort parent directory fsync after an atomic rename so directory entries
/// survive power loss on POSIX filesystems. Ignored where directory handles cannot
/// be opened or synced (e.g. Windows).
pub(crate) fn sync_parent_dir_best_effort(target: &Path) {
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn unquote(raw: &str) -> &str {
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        &raw[1..raw.len() - 1]
    } else {
        raw
    }
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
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
            "wolf_shell_config_{label}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn roundtrip_preserves_every_field() {
        let original = FrontendConfig {
            eye_care: EyeCarePreset::WarmPaper,
            scale_mode: ScalePreset::FitLinear,
            auto_save_slot: Some(3),
            remember_window: false,
            idle_throttle: Some(true),
            fps_tier: FpsTier::Low,
            target_fps: RefreshCap::Hz80,
            window_rect: Some(WindowRect {
                x: -1200,
                y: 80,
                width: 1024,
                height: 576,
            }),
            fullscreen: true,
            show_fps_title: true,
            dock_visible: false,
            migrated_from_godot: true,
        };

        let serialized = original.serialize();
        let parsed = FrontendConfig::parse(&serialized);
        assert_eq!(parsed, original);
    }

    #[test]
    fn roundtrip_with_none_options() {
        let original = FrontendConfig {
            auto_save_slot: None,
            idle_throttle: None,
            window_rect: None,
            ..FrontendConfig::default()
        };
        let parsed = FrontendConfig::parse(&original.serialize());
        assert_eq!(parsed, original);
    }

    #[test]
    fn ignores_unknown_keys_comments_and_other_sections() {
        let text = "\
# leading comment
; another comment
[other]
fullscreen = true
eye_care = night

[frontend]
eye_care = night
unknown_key = some_value
auto_save_slot = 99
remember_window = 0
malformed_line_without_equals
";
        let parsed = FrontendConfig::parse(text);
        assert_eq!(parsed.eye_care, EyeCarePreset::Night);
        assert!(!parsed.fullscreen);
        assert_eq!(parsed.auto_save_slot, Some(AUTO_SAVE_SLOT_MAX));
        assert!(!parsed.remember_window);
    }

    #[test]
    fn parses_legacy_godot_keys() {
        let legacy = "\
[frontend]
filter_mode=2
scale_mode=1
auto_save_slot=0
touch_dock=1
remember_window=1
window_position=\"100,200,1024,576\"
";
        let parsed = FrontendConfig::parse_godot(legacy);
        assert_eq!(parsed.eye_care, EyeCarePreset::Night);
        assert_eq!(parsed.scale_mode, ScalePreset::FitLinear);
        assert_eq!(parsed.auto_save_slot, None);
        assert!(!parsed.dock_visible);
        assert!(parsed.remember_window);
        assert_eq!(
            parsed.window_rect,
            Some(WindowRect {
                x: 100,
                y: 200,
                width: 1024,
                height: 576,
            })
        );
    }

    #[test]
    fn record_window_rect_skips_minimized_maximized_and_disabled() {
        let mut cfg = FrontendConfig::default();
        let rect = WindowRect {
            x: 10,
            y: 20,
            width: 1024,
            height: 576,
        };
        cfg.record_window_rect(rect, true, false);
        assert_eq!(cfg.window_rect, None);

        cfg.record_window_rect(rect, false, true);
        assert_eq!(cfg.window_rect, None);

        cfg.record_window_rect(
            WindowRect {
                x: 0,
                y: 0,
                width: 0,
                height: 576,
            },
            false,
            false,
        );
        assert_eq!(cfg.window_rect, None);

        cfg.record_window_rect(rect, false, false);
        assert_eq!(cfg.window_rect, Some(rect));

        cfg.remember_window = false;
        cfg.record_window_rect(
            WindowRect {
                x: 50,
                y: 60,
                width: 2048,
                height: 1152,
            },
            false,
            false,
        );
        assert_eq!(cfg.window_rect, Some(rect));
    }

    #[test]
    fn atomic_save_and_overwrite_work_in_temp_dir() {
        let dir = unique_temp_dir("atomic");
        let path = dir.join("nested").join(CONFIG_FILENAME);

        let first = FrontendConfig {
            eye_care: EyeCarePreset::WarmPaper,
            fullscreen: true,
            ..FrontendConfig::default()
        };
        first.save_atomic(&path).expect("first atomic save");
        assert_eq!(FrontendConfig::load(&path).expect("load first"), first);

        let second = FrontendConfig {
            eye_care: EyeCarePreset::Night,
            fullscreen: false,
            auto_save_slot: Some(4),
            ..FrontendConfig::default()
        };
        second.save_atomic(&path).expect("overwrite atomic save");
        assert_eq!(FrontendConfig::load(&path).expect("load second"), second);
        let leftovers: Vec<_> = fs::read_dir(dir.join("nested"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_legacy_godot_two_tuple_and_vector2i_window_positions() {
        let two_tuple = "\
[frontend]
window_position=\"120,240\"
";
        assert_eq!(
            FrontendConfig::parse(two_tuple).window_rect,
            Some(WindowRect {
                x: 120,
                y: 240,
                width: DEFAULT_WINDOW_WIDTH,
                height: DEFAULT_WINDOW_HEIGHT,
            })
        );

        let negative_two_tuple = "\
[frontend]
window_position=\"-1200, 80\"
";
        assert_eq!(
            FrontendConfig::parse(negative_two_tuple).window_rect,
            Some(WindowRect {
                x: -1200,
                y: 80,
                width: DEFAULT_WINDOW_WIDTH,
                height: DEFAULT_WINDOW_HEIGHT,
            })
        );

        let vector2i_unquoted = "\
[frontend]
window_position=Vector2i(320, 180)
";
        assert_eq!(
            FrontendConfig::parse(vector2i_unquoted).window_rect,
            Some(WindowRect {
                x: 320,
                y: 180,
                width: DEFAULT_WINDOW_WIDTH,
                height: DEFAULT_WINDOW_HEIGHT,
            })
        );

        let vector2i_quoted = "\
[frontend]
window_position=\"vector2i(-50, 40)\"
";
        assert_eq!(
            FrontendConfig::parse(vector2i_quoted).window_rect,
            Some(WindowRect {
                x: -50,
                y: 40,
                width: DEFAULT_WINDOW_WIDTH,
                height: DEFAULT_WINDOW_HEIGHT,
            })
        );

        assert_eq!(WindowRect::parse_legacy_position("120"), None);
        assert_eq!(WindowRect::parse_legacy_position("120,240,1024"), None);
        assert_eq!(WindowRect::parse_legacy_position("Vector2i(a, b)"), None);
    }

    #[test]
    fn cli_config_overrides_do_not_pollute_persisted_config_unless_cleared() {
        let persisted = FrontendConfig {
            eye_care: EyeCarePreset::Off,
            scale_mode: ScalePreset::Integer,
            fps_tier: FpsTier::High,
            fullscreen: false,
            ..FrontendConfig::default()
        };
        let opts = LaunchOptions {
            scale: Some(ScalePreset::FitLinear),
            eye_care: Some(EyeCarePreset::Night),
            fps_tier: Some(FpsTier::Low),
            fullscreen: true,
            ..LaunchOptions::default()
        };

        let mut overrides = CliConfigOverrides::from_launch_options(&opts);
        let mut runtime = overrides.apply(&persisted);
        assert_eq!(runtime.scale_mode, ScalePreset::FitLinear);
        assert_eq!(runtime.eye_care, EyeCarePreset::Night);
        assert_eq!(runtime.fps_tier, FpsTier::Low);
        assert!(runtime.fullscreen);

        // User moves window without touching CLI-overridden fields.
        let moved = WindowRect {
            x: 200,
            y: 150,
            width: 1280,
            height: 720,
        };
        runtime.window_rect = Some(moved);
        let to_save = overrides.merge_for_save(&persisted, &runtime);
        assert_eq!(to_save.scale_mode, ScalePreset::Integer);
        assert_eq!(to_save.eye_care, EyeCarePreset::Off);
        assert_eq!(to_save.fps_tier, FpsTier::High);
        assert!(!to_save.fullscreen);
        assert_eq!(to_save.window_rect, Some(moved));

        // User interactively changes fps_tier -> clearing override allows it to persist.
        runtime.fps_tier = FpsTier::Med;
        overrides.clear_fps_tier();
        let to_save_after_edit = overrides.merge_for_save(&persisted, &runtime);
        assert_eq!(to_save_after_edit.fps_tier, FpsTier::Med);
        assert_eq!(to_save_after_edit.eye_care, EyeCarePreset::Off);
        assert!(!to_save_after_edit.fullscreen);
    }

    #[test]
    fn default_scale_mode_is_fit_nearest_and_explicit_integer_is_preserved() {
        let default_cfg = FrontendConfig::default();
        assert_eq!(default_cfg.scale_mode, ScalePreset::FitNearest);

        let parsed_explicit = FrontendConfig::parse("[frontend]\nscale_mode=integer\n");
        assert_eq!(parsed_explicit.scale_mode, ScalePreset::Integer);

        let parsed_legacy_zero = FrontendConfig::parse("[frontend]\nscale_mode=0\n");
        assert_eq!(parsed_legacy_zero.scale_mode, ScalePreset::Integer);

        let roundtripped = FrontendConfig::parse(&parsed_explicit.serialize());
        assert_eq!(roundtripped.scale_mode, ScalePreset::Integer);
    }

    #[test]
    fn auto_save_slot_supports_slots_1_through_20_and_clamps_out_of_range() {
        assert_eq!(AUTO_SAVE_SLOT_MIN, 1);
        assert_eq!(AUTO_SAVE_SLOT_MAX, 20);

        for (raw, expected) in [
            ("0", None),
            ("off", None),
            ("1", Some(1)),
            ("5", Some(5)),
            ("15", Some(15)),
            ("20", Some(20)),
            ("21", Some(20)),
            ("99", Some(20)),
        ] {
            let parsed = FrontendConfig::parse(&format!("[frontend]\nauto_save_slot={raw}\n"));
            assert_eq!(
                parsed.auto_save_slot, expected,
                "unexpected parsed auto_save_slot for raw={raw:?}"
            );
        }

        // Slots 5..=20 roundtrip without silent clamping to 4.
        for slot in [1, 5, 12, 20] {
            let cfg = FrontendConfig {
                auto_save_slot: Some(slot),
                ..FrontendConfig::default()
            };
            let text = cfg.serialize();
            assert!(text.contains(&format!("auto_save_slot={slot}\n")));
            assert_eq!(FrontendConfig::parse(&text).auto_save_slot, Some(slot));
        }

        // Out-of-range manual value clamps to AUTO_SAVE_SLOT_MAX on serialize.
        let overflow = FrontendConfig {
            auto_save_slot: Some(21),
            ..FrontendConfig::default()
        };
        assert!(overflow.serialize().contains("auto_save_slot=20\n"));
    }

    #[test]
    fn desktop_parity_godot_scale_migrates_only_from_the_discovered_file() {
        use crate::platform::paths::{PathEnvironment, PathLayout};

        let dir = unique_temp_dir("godot_scale");
        let env = PathEnvironment {
            cwd: dir.clone(),
            exe_dir: dir.clone(),
            app_data: Some(dir.join("Roaming")),
            local_app_data: Some(dir.join("Local")),
            ..Default::default()
        };
        fs::write(dir.join("CommonEvent.dat"), []).unwrap();
        let mut opts = LaunchOptions {
            data_root: Some(dir.clone()),
            ..Default::default()
        };
        let paths = env.resolve(PathLayout::Windows, &opts).unwrap();
        let legacy = dir.join("Roaming/Godot/app_userdata/妹！生活 ～单色～/frontend.cfg");
        assert_eq!(paths.legacy_config.as_deref(), Some(legacy.as_path()));
        let current = paths.config_dir.join(CONFIG_FILENAME);
        let load = |headless| {
            FrontendConfig::load_or_migrate(&current, paths.legacy_config.as_deref(), headless)
        };
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, "[frontend]\nscale_mode=0\n").unwrap();
        assert_eq!(load(true).scale_mode, ScalePreset::FitNearest);
        assert!(!current.exists());

        let old_text = "[frontend]\nscale_mode=1\n[other]\nscale_mode=0\n";
        fs::write(&legacy, old_text).unwrap();
        let migrated = load(false);
        assert!(migrated.migrated_from_godot);
        assert_eq!(migrated.scale_mode, ScalePreset::FitLinear);
        assert_eq!(FrontendConfig::load(&current).unwrap(), migrated);
        assert_eq!(fs::read_to_string(&legacy).unwrap(), old_text);

        for (value, expected) in [
            ("0", ScalePreset::Integer),
            ("1", ScalePreset::FitNearest),
            ("2", ScalePreset::FitLinear),
        ] {
            let text = format!("[frontend]\nmigrated_from_godot=true\nscale_mode={value}\n");
            fs::write(&current, text).unwrap();
            assert_eq!(load(false).scale_mode, expected);
            let cli = crate::cli::parse_args([format!("--scale={value}")]).unwrap();
            assert_eq!(cli.scale, Some(expected));
            let overrides = CliConfigOverrides::from_launch_options(&cli);
            let runtime = overrides.apply(&migrated);
            assert_eq!(runtime.scale_mode, expected);
            assert_eq!(overrides.merge_for_save(&migrated, &runtime), migrated);
        }
        opts.config_dir = Some(dir.join("explicit"));
        let explicit = env.resolve(PathLayout::Windows, &opts).unwrap();
        assert!(explicit.legacy_config.is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_godot_path_matches_windows_appdata_layout() {
        let base = PathBuf::from("mock_appdata").join("Roaming");
        let expected = base
            .join("Godot")
            .join("app_userdata")
            .join("妹！生活 ～单色～")
            .join("frontend.cfg");
        assert_eq!(legacy_godot_config_in_appdata(&base), expected);
    }

    #[test]
    fn window_size_override_forces_windowed_and_preserves_persisted_geometry_on_save() {
        let saved_rect = WindowRect {
            x: 120,
            y: 80,
            width: 1920,
            height: 1080,
        };
        let persisted = FrontendConfig {
            fullscreen: true,
            window_rect: Some(saved_rect),
            show_fps_title: false,
            ..FrontendConfig::default()
        };
        let opts = LaunchOptions {
            fullscreen: true,
            window_size: Some((1024, 576)),
            ..LaunchOptions::default()
        };

        let overrides = CliConfigOverrides::from_launch_options(&opts);
        assert_eq!(overrides.window_size, Some((1024, 576)));

        let mut runtime = overrides.apply(&persisted);
        assert!(!runtime.fullscreen);

        // Runtime resize/move and unrelated toggle during the CLI-overridden session.
        runtime.window_rect = Some(WindowRect {
            x: 0,
            y: 0,
            width: 1024,
            height: 576,
        });
        runtime.show_fps_title = true;

        let to_save = overrides.merge_for_save(&persisted, &runtime);
        assert!(to_save.fullscreen);
        assert_eq!(to_save.window_rect, Some(saved_rect));
        assert!(to_save.show_fps_title);
    }

    #[test]
    fn write_text_atomic_rejects_symlink_target() {
        let dir = unique_temp_dir("atomic_symlink");
        let real_target = dir.join("real.cfg");
        let link_target = dir.join("link.cfg");
        fs::write(&real_target, "original").expect("write real target");

        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&real_target, &link_target);
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&real_target, &link_target);
        #[cfg(not(any(unix, windows)))]
        let created: io::Result<()> = Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symlinks unsupported on target",
        ));

        if let Err(err) = created {
            eprintln!("skipping symlink test: {err}");
            let _ = fs::remove_dir_all(&dir);
            return;
        }

        let err = write_text_atomic(&link_target, "overwritten")
            .expect_err("symlink target must be rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            fs::read_to_string(&real_target).expect("read real target"),
            "original"
        );
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Returns `true` when `frontend.cfg` text explicitly assigns `target_key` inside
/// the `[frontend]` section (ignoring blank lines and `#` / `;` comments).
#[must_use]
pub fn config_text_has_frontend_key(text: &str, target_key: &str) -> bool {
    let mut in_frontend_section = true;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = line[1..line.len() - 1].trim();
            in_frontend_section = section.eq_ignore_ascii_case("frontend");
            continue;
        }
        if !in_frontend_section {
            continue;
        }
        if let Some((raw_key, _)) = line.split_once('=') {
            if raw_key.trim().eq_ignore_ascii_case(target_key) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod target_fps_config_tests {
    use super::*;

    #[test]
    fn target_fps_round_trips_and_legacy_fps_tier_reads() {
        let mut cfg = FrontendConfig {
            target_fps: RefreshCap::Hz120,
            fps_tier: FpsTier::High,
            ..FrontendConfig::default()
        };
        let text = cfg.serialize();
        assert!(text.contains("target_fps=120\n"));
        assert_eq!(FrontendConfig::parse(&text), cfg);

        cfg.target_fps = RefreshCap::Hz60;
        assert_eq!(cfg.target_fps.as_str(), "60");
        assert_eq!(
            FrontendConfig::parse(&cfg.serialize()).target_fps,
            RefreshCap::Hz60
        );

        // Legacy config without target_fps defaults to Auto and keeps fps_tier.
        let legacy = "[frontend]\nfps_tier=high\n";
        let parsed = FrontendConfig::parse(legacy);
        assert_eq!(parsed.target_fps, RefreshCap::Auto);
        assert_eq!(parsed.fps_tier, FpsTier::High);
        assert!(config_text_has_frontend_key(legacy, "fps_tier"));
        assert!(!config_text_has_frontend_key(legacy, "target_fps"));

        let med = "[other]\nfps_tier=med\n[frontend]\nfps_tier = low\ntarget_fps = auto\n";
        assert!(config_text_has_frontend_key(med, "fps_tier"));
        assert!(config_text_has_frontend_key(med, "target_fps"));
        let parsed_med = FrontendConfig::parse(med);
        assert_eq!(parsed_med.fps_tier, FpsTier::Low);
        assert_eq!(parsed_med.target_fps, RefreshCap::Auto);

        // CLI --fps-tier override preserves persisted target_fps on save.
        let persisted = FrontendConfig {
            target_fps: RefreshCap::Hz120,
            ..FrontendConfig::default()
        };
        let mut overrides = CliConfigOverrides {
            fps_tier: Some(FpsTier::High),
            ..CliConfigOverrides::default()
        };
        let runtime = overrides.apply(&persisted);
        assert_eq!(runtime.fps_tier, FpsTier::High);
        let saved = overrides.merge_for_save(&persisted, &runtime);
        assert_eq!(saved.target_fps, RefreshCap::Hz120);
        overrides.clear_fps_tier();
        assert_eq!(overrides.fps_tier, None);
    }
}
