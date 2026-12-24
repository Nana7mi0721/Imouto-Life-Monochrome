//! Front-end configuration (`frontend.cfg`) parser, atomic writer, and legacy Godot discovery.
//!
//! Stores host-only display and convenience preferences. Gameplay state and retail
//! audio/key settings remain exclusively inside the WOLF save files.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::cli::{EyeCarePreset, FpsTier, ScalePreset};

/// Canonical filename for frontend preferences.
pub const CONFIG_FILENAME: &str = "frontend.cfg";

/// Minimum valid daily auto-save slot number.
pub const AUTO_SAVE_SLOT_MIN: u32 = 1;

/// Maximum valid daily auto-save slot number.
pub const AUTO_SAVE_SLOT_MAX: u32 = 4;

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
    /// Daily auto-save slot (`None` = disabled, `Some(1..=4)` = target slot).
    pub auto_save_slot: Option<u32>,
    /// Whether to restore desktop window position and size across launches.
    pub remember_window: bool,
    /// Optional explicit idle-throttle preference (`None` defers to platform default).
    pub idle_throttle: Option<bool>,
    /// Presentation refresh tier.
    pub fps_tier: FpsTier,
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
            scale_mode: ScalePreset::Integer,
            auto_save_slot: Some(1),
            remember_window: true,
            idle_throttle: None,
            fps_tier: FpsTier::High,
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
                    if let Some(scale) = ScalePreset::parse(val) {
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
                "window_rect" | "window_position" => {
                    if val.is_empty() || val.eq_ignore_ascii_case("none") {
                        cfg.window_rect = None;
                    } else if let Some(rect) = WindowRect::parse(val) {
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

    /// Atomically writes `frontend.cfg` via a sibling `.tmp` file and rename.
    pub fn save_atomic(&self, path: &Path) -> io::Result<()> {
        write_text_atomic(path, &self.serialize())
    }
}

/// Builds the expected legacy Godot `frontend.cfg` path inside a Windows `APPDATA` root.
#[must_use]
pub fn legacy_godot_config_in_appdata(appdata: &Path) -> PathBuf {
    appdata
        .join("Godot")
        .join("app_userdata")
        .join("妹！生活 ～单色～")
        .join(CONFIG_FILENAME)
}

/// Probes for a legacy Windows Godot `frontend.cfg` under
/// `%APPDATA%\Godot\app_userdata\妹！生活 ～单色～\frontend.cfg`.
#[must_use]
pub fn discover_legacy_godot_config() -> Option<PathBuf> {
    if !cfg!(target_os = "windows") {
        return None;
    }
    let appdata = std::env::var_os("APPDATA").filter(|v| !v.is_empty())?;
    let candidate = legacy_godot_config_in_appdata(Path::new(&appdata));
    candidate.is_file().then_some(candidate)
}

/// Writes UTF-8 text atomically using a sibling `.tmp` file followed by rename.
///
/// Shared by `config` and `flight_recorder` to guarantee crash-safe persistence on
/// Windows and POSIX filesystems alike.
pub(crate) fn write_text_atomic(target: &Path, content: &str) -> io::Result<()> {
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = sibling_with_suffix(target, ".tmp");
    {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        file.flush()?;
    }

    match fs::rename(&tmp_path, target) {
        Ok(()) => Ok(()),
        Err(_) if target.exists() => {
            // Fallback swap when the target cannot be overwritten directly by rename.
            let swap_path = sibling_with_suffix(target, ".swap.tmp");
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
        let parsed = FrontendConfig::parse(legacy);
        assert_eq!(parsed.eye_care, EyeCarePreset::Night);
        assert_eq!(parsed.scale_mode, ScalePreset::FitNearest);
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
        assert!(!sibling_with_suffix(&path, ".tmp").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_godot_path_matches_windows_appdata_layout() {
        let base = PathBuf::from("C:/Users/Test/AppData/Roaming");
        let expected = base
            .join("Godot")
            .join("app_userdata")
            .join("妹！生活 ～单色～")
            .join("frontend.cfg");
        assert_eq!(legacy_godot_config_in_appdata(&base), expected);
    }
}
