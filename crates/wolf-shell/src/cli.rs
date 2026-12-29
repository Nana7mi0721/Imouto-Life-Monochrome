//! Command-line parsing and display/throttling presets for `wolf-shell`.
//!
//! Aligns with the `v0.1.5` / `ImoutoBench` argument surface and supports both
//! `--flag value` and `--flag=value` syntax.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use wolf_render::ScaleMode;

/// Entry mode selecting where the WOLF runtime begins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EntryMode {
    /// Full boot sequence starting from the title map autorun event.
    #[default]
    Boot,
    /// Jump straight to common event 42 (title menu).
    Menu,
    /// Prime engine coroutines before starting common event 42.
    MenuPrimed,
}

impl EntryMode {
    /// Parses a CLI token (`boot`, `menu`, `menu-primed`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "boot" => Some(Self::Boot),
            "menu" => Some(Self::Menu),
            "menu-primed" | "menu_primed" => Some(Self::MenuPrimed),
            _ => None,
        }
    }

    /// Canonical string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Menu => "menu",
            Self::MenuPrimed => "menu-primed",
        }
    }
}

/// Display refresh pacing tier (`F5` / `W` cycle).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FpsTier {
    /// 60 FPS presentation.
    #[default]
    High,
    /// 30 FPS presentation.
    Med,
    /// 15 FPS presentation.
    Low,
}

impl FpsTier {
    /// Target presentation frames per second.
    #[must_use]
    pub const fn target_fps(self) -> u32 {
        match self {
            Self::High => 60,
            Self::Med => 30,
            Self::Low => 15,
        }
    }

    /// Approximate frame interval in microseconds.
    #[must_use]
    pub const fn frame_interval_us(self) -> u64 {
        match self {
            Self::High => 16_667,
            Self::Med => 33_333,
            Self::Low => 66_667,
        }
    }

    /// Cycles `High -> Med -> Low -> High`.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::High => Self::Med,
            Self::Med => Self::Low,
            Self::Low => Self::High,
        }
    }

    /// Parses a CLI or config token (`high`, `med`, `low`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "high" | "60" => Some(Self::High),
            "med" | "medium" | "30" => Some(Self::Med),
            "low" | "15" => Some(Self::Low),
            _ => None,
        }
    }

    /// Canonical string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Med => "med",
            Self::Low => "low",
        }
    }
}

/// Multiplicative display tone preset for comfortable viewing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EyeCarePreset {
    /// Neutral passthrough (`[1.0, 1.0, 1.0]`).
    #[default]
    Off,
    /// Warm paper tint (`[0.96, 0.92, 0.84]`).
    WarmPaper,
    /// Dimmed night tint (`[0.78, 0.76, 0.72]`).
    Night,
}

impl EyeCarePreset {
    /// RGB multiplier for the multiplicative filter pass.
    #[must_use]
    pub const fn tint_rgb(self) -> [f32; 3] {
        match self {
            Self::Off => [1.0, 1.0, 1.0],
            Self::WarmPaper => [0.96, 0.92, 0.84],
            Self::Night => [0.78, 0.76, 0.72],
        }
    }

    /// Segment index in the quick-settings panel (`0..=2`).
    #[must_use]
    pub const fn as_index(self) -> usize {
        match self {
            Self::Off => 0,
            Self::WarmPaper => 1,
            Self::Night => 2,
        }
    }

    /// Converts a clamped quick-settings segment index to a preset.
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::WarmPaper,
            2 => Self::Night,
            _ => Self::Off,
        }
    }

    /// Parses a CLI or config token (`off`, `warm`, `night`, or `0`/`1`/`2`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "0" => Some(Self::Off),
            "warm" | "warm-paper" | "warm_paper" | "1" => Some(Self::WarmPaper),
            "night" | "dark" | "2" => Some(Self::Night),
            _ => None,
        }
    }

    /// Canonical string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::WarmPaper => "warm",
            Self::Night => "night",
        }
    }
}

/// Logical-to-window scaling mode preset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScalePreset {
    /// Largest whole integer multiple with letterbox bars.
    #[default]
    Integer,
    /// Fractional aspect-preserving fit with nearest sampling.
    FitNearest,
    /// Fractional aspect-preserving fit with linear sampling.
    FitLinear,
}

impl ScalePreset {
    /// Converts to `wolf_render::ScaleMode`.
    #[must_use]
    pub const fn to_render_mode(self) -> ScaleMode {
        match self {
            Self::Integer => ScaleMode::Integer,
            Self::FitNearest => ScaleMode::FitNearest,
            Self::FitLinear => ScaleMode::FitLinear,
        }
    }

    /// Converts from `wolf_render::ScaleMode`.
    #[must_use]
    pub const fn from_render_mode(mode: ScaleMode) -> Self {
        match mode {
            ScaleMode::Integer => Self::Integer,
            ScaleMode::FitNearest => Self::FitNearest,
            ScaleMode::FitLinear => Self::FitLinear,
        }
    }

    /// Segment index (`0..=2`).
    #[must_use]
    pub const fn as_index(self) -> usize {
        match self {
            Self::Integer => 0,
            Self::FitNearest => 1,
            Self::FitLinear => 2,
        }
    }

    /// Converts a segment index (`0..=2`) into a preset.
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::FitNearest,
            2 => Self::FitLinear,
            _ => Self::Integer,
        }
    }

    /// Cycles `Integer -> FitNearest -> FitLinear -> Integer`.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Integer => Self::FitNearest,
            Self::FitNearest => Self::FitLinear,
            Self::FitLinear => Self::Integer,
        }
    }

    /// Parses a CLI or config token (`integer`, `fit-nearest`, `fit-linear`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "integer" | "int" | "sharp" | "0" => Some(Self::Integer),
            "fit-nearest" | "fit_nearest" | "nearest" | "1" => Some(Self::FitNearest),
            "fit-linear" | "fit_linear" | "linear" | "soft" | "2" => Some(Self::FitLinear),
            _ => None,
        }
    }

    /// Canonical string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Integer => "integer",
            Self::FitNearest => "fit-nearest",
            Self::FitLinear => "fit-linear",
        }
    }
}

/// Minimum allowed `--window-size` dimension in pixels.
const WINDOW_SIZE_MIN: u32 = 64;
/// Maximum allowed `--window-size` dimension in pixels.
const WINDOW_SIZE_MAX: u32 = 8192;

/// Parsed command-line launch options for `wolf-shell`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    /// Override for the unpacked game data root.
    pub data_root: Option<PathBuf>,
    /// Override for the save directory.
    pub save_dir: Option<PathBuf>,
    /// Override for the frontend configuration and flight-recorder directory.
    pub config_dir: Option<PathBuf>,
    /// Runtime entry mode.
    pub entry: EntryMode,
    /// Automatically drive the title menu into a new game (for benchmarking).
    pub auto_new_game: bool,
    /// Optional frame budget after which the shell exits cleanly.
    pub frames: Option<u64>,
    /// Optional PNG screenshot capture output path.
    pub capture: Option<PathBuf>,
    /// Optional structured JSON benchmark report output path.
    pub bench_json: Option<PathBuf>,
    /// Enable per-frame performance logging including >16 ms spikes.
    pub log_perf: bool,
    /// Decoded image cache budget override in MiB.
    pub asset_cache_mb: Option<u32>,
    /// Desktop source selection for gamepad and keyboard/mouse templates.
    pub input_mode: crate::input::DesktopInputMode,
    /// Force mobile touch interaction mode.
    pub touch_mode: bool,
    /// Optional scaling preset override.
    pub scale: Option<ScalePreset>,
    /// Launch directly into borderless fullscreen.
    pub fullscreen: bool,
    /// Optional explicit client window size override (`WxH`, forces windowed mode).
    pub window_size: Option<(u32, u32)>,
    /// Optional path to write structured exit-reason JSON on termination.
    pub exit_reason_file: Option<PathBuf>,
    /// Suppress native startup error dialogs.
    pub no_error_dialog: bool,
    /// Optional path to write lightweight diagnostic phase state JSON.
    pub bench_state_file: Option<PathBuf>,
    /// Explicit idle-throttle CLI override (`--idle-throttle` / `--no-idle-throttle`).
    pub idle_throttle: Option<bool>,
    /// Disable audio output and streaming decode.
    pub no_audio: bool,
    /// Optional presentation FPS tier override.
    pub fps_tier: Option<FpsTier>,
    /// Optional eye-care display filter override.
    pub eye_care: Option<EyeCarePreset>,
    /// Print CLI help and exit.
    pub help: bool,
}

/// Usage summary printed when `--help` / `-h` is supplied.
#[must_use]
pub const fn usage() -> &'static str {
    "Usage: wolf-shell [OPTIONS]\n\
     \n\
     Options:\n\
       --data-root <path>            Game data root directory\n\
       --save-dir <path>             Save directory override\n\
       --config-dir <path>           Config and flight-recorder directory\n\
       --entry <boot|menu|menu-primed>\n\
                                     Startup entry point (default: boot)\n\
       --auto-new-game               Drive title menu into a new game\n\
       --frames <n>                  Exit after running N frames\n\
       --capture <path.png>          Save final framebuffer as PNG\n\
       --bench-json <path.json>      Write structured performance benchmark JSON\n\
       --bench-state-file <path>     Write diagnostic phase state JSON on transitions\n\
       --log-perf                    Log frame timing and >16 ms spikes\n\
       --asset-cache-mb <n>          Decoded asset cache budget in MiB\n\
       --input-mode <mixed|gamepad|keyboard-mouse> (desktop, default: mixed)\n\
                                     Steam Input Gamepad template: gamepad (ignores keyboard/mouse)\n\
                                     Desktop template: keyboard-mouse (disables gamepad polling)\n\
       --touch-mode                  Enable touch-first UI and gestures\n\
       --scale <integer|fit-nearest|fit-linear>\n\
                                     Scaling preset override\n\
       --fullscreen                  Start in borderless fullscreen\n\
       --window-size <WxH>           Start windowed with fixed client size (64..=8192)\n\
       --exit-reason-file <path>     Write structured exit-reason JSON on termination\n\
       --no-error-dialog             Suppress native startup error dialogs\n\
       --idle-throttle               Force idle throttling on\n\
       --no-idle-throttle            Force idle throttling off\n\
       --no-audio                    Disable audio backend\n\
       --fps-tier <60|high|med|low>  Presentation tier (60/high lock 60 Hz; med/low 30/15 Hz)\n\
       --eye-care <off|warm|night>   Display tone filter preset\n\
       -h, --help                    Show this help message"
}

/// Parses command-line arguments (excluding the program name `argv[0]`).
///
/// Accepts both `--flag value` and `--flag=value` forms for all value-bearing options.
pub fn parse_args<I>(args: I) -> Result<LaunchOptions, String>
where
    I: IntoIterator<Item = String>,
{
    parse_args_os(args.into_iter().map(OsString::from))
}

/// Parses OS-native command-line arguments (excluding `argv[0]`) without panicking on
/// non-UTF-8 path values.
///
/// Path options (`--data-root`, `--save-dir`, `--config-dir`, `--capture`,
/// `--bench-json`, `--exit-reason-file`, `--bench-state-file`) preserve arbitrary OS
/// paths losslessly in both `--flag <path>` and `--flag=<path>` forms.
pub fn parse_args_os<I>(args: I) -> Result<LaunchOptions, String>
where
    I: IntoIterator<Item = OsString>,
{
    let mut opts = LaunchOptions::default();
    let mut iter = args.into_iter();

    while let Some(arg) = iter.next() {
        let (flag, inline_val) = match split_long_flag_os(&arg) {
            Some((k, v)) => (k, Some(v)),
            None => {
                let Some(flag_str) = arg.to_str() else {
                    return Err(format!("unknown argument '{}'", arg.to_string_lossy()));
                };
                (flag_str.to_owned(), None)
            }
        };

        let mut take_os_value = |name: &str| -> Result<OsString, String> {
            if let Some(v) = inline_val.clone() {
                if v.is_empty() {
                    return Err(format!("option {name} requires a non-empty value"));
                }
                Ok(v)
            } else {
                iter.next()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| format!("option {name} requires a value"))
            }
        };

        let mut take_str_value = |name: &str| -> Result<String, String> {
            let os_val = take_os_value(name)?;
            os_val
                .into_string()
                .map_err(|raw| format!("invalid {name} value '{}'", raw.to_string_lossy()))
        };

        let reject_inline = |name: &str| -> Result<(), String> {
            if inline_val.is_some() {
                Err(format!("flag {name} does not take a value"))
            } else {
                Ok(())
            }
        };

        match flag.as_str() {
            "-h" | "--help" => {
                reject_inline(flag.as_str())?;
                opts.help = true;
            }
            "--data-root" => {
                opts.data_root = Some(PathBuf::from(take_os_value("--data-root")?));
            }
            "--save-dir" => {
                opts.save_dir = Some(PathBuf::from(take_os_value("--save-dir")?));
            }
            "--config-dir" => {
                opts.config_dir = Some(PathBuf::from(take_os_value("--config-dir")?));
            }
            "--entry" => {
                let raw = take_str_value("--entry")?;
                opts.entry = EntryMode::parse(&raw).ok_or_else(|| {
                    format!("invalid --entry value '{raw}' (expected boot, menu, or menu-primed)")
                })?;
            }
            "--auto-new-game" => {
                reject_inline("--auto-new-game")?;
                opts.auto_new_game = true;
            }
            "--frames" => {
                let raw = take_str_value("--frames")?;
                let parsed = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --frames value '{raw}'"))?;
                opts.frames = Some(parsed);
            }
            "--capture" => {
                opts.capture = Some(PathBuf::from(take_os_value("--capture")?));
            }
            "--bench-json" => {
                opts.bench_json = Some(PathBuf::from(take_os_value("--bench-json")?));
            }
            "--log-perf" => {
                reject_inline("--log-perf")?;
                opts.log_perf = true;
            }
            "--asset-cache-mb" => {
                let raw = take_str_value("--asset-cache-mb")?;
                let parsed = raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --asset-cache-mb value '{raw}'"))?;
                if parsed == 0 {
                    return Err("--asset-cache-mb must be greater than 0".to_owned());
                }
                opts.asset_cache_mb = Some(parsed);
            }
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            "--input-mode" => {
                use crate::input::DesktopInputMode;
                opts.input_mode = match take_str_value("--input-mode")?.as_str() {
                    "mixed" => DesktopInputMode::Mixed,
                    "gamepad" => DesktopInputMode::Gamepad,
                    "keyboard-mouse" => DesktopInputMode::KeyboardMouse,
                    _ => {
                        return Err(
                            "invalid --input-mode (expected mixed, gamepad, or keyboard-mouse)"
                                .to_owned(),
                        )
                    }
                };
            }
            "--touch-mode" => {
                reject_inline("--touch-mode")?;
                opts.touch_mode = true;
            }
            "--scale" => {
                let raw = take_str_value("--scale")?;
                opts.scale = Some(ScalePreset::parse(&raw).ok_or_else(|| {
                    format!(
                        "invalid --scale value '{raw}' (expected integer, fit-nearest, or fit-linear)"
                    )
                })?);
            }
            "--fullscreen" => {
                reject_inline("--fullscreen")?;
                opts.fullscreen = true;
            }
            "--window-size" => {
                let raw = take_str_value("--window-size")?;
                opts.window_size = Some(parse_window_size(&raw)?);
            }
            "--exit-reason-file" => {
                opts.exit_reason_file = Some(PathBuf::from(take_os_value("--exit-reason-file")?));
            }
            "--no-error-dialog" => {
                reject_inline("--no-error-dialog")?;
                opts.no_error_dialog = true;
            }
            "--bench-state-file" => {
                opts.bench_state_file = Some(PathBuf::from(take_os_value("--bench-state-file")?));
            }
            "--idle-throttle" => {
                reject_inline("--idle-throttle")?;
                opts.idle_throttle = Some(true);
            }
            "--no-idle-throttle" => {
                reject_inline("--no-idle-throttle")?;
                opts.idle_throttle = Some(false);
            }
            "--no-audio" => {
                reject_inline("--no-audio")?;
                opts.no_audio = true;
            }
            "--fps-tier" => {
                let raw = take_str_value("--fps-tier")?;
                opts.fps_tier = Some(FpsTier::parse(&raw).ok_or_else(|| {
                    format!("invalid --fps-tier value '{raw}' (expected high, med, or low)")
                })?);
            }
            "--eye-care" => {
                let raw = take_str_value("--eye-care")?;
                opts.eye_care = Some(EyeCarePreset::parse(&raw).ok_or_else(|| {
                    format!("invalid --eye-care value '{raw}' (expected off, warm, or night)")
                })?);
            }
            other => {
                return Err(format!("unknown argument '{other}'"));
            }
        }
    }

    if opts.capture.is_some() && opts.frames == Some(0) {
        return Err("--frames must be at least 1 when --capture is set".to_owned());
    }

    Ok(opts)
}

/// Extracts the last valid non-empty `--exit-reason-file` path from raw OS arguments,
/// tolerating unknown or malformed sibling flags so CLI parse failures can still
/// write an exit-reason record.
#[must_use]
pub fn extract_exit_reason_file_from_raw_args(args: &[OsString]) -> Option<PathBuf> {
    let mut found = None;
    let mut idx = 0;
    while idx < args.len() {
        let arg = &args[idx];
        if let Some((flag, val)) = split_long_flag_os(arg) {
            if flag == "--exit-reason-file" && !val.is_empty() {
                found = Some(PathBuf::from(val));
            }
            idx += 1;
            continue;
        }
        if arg == OsStr::new("--exit-reason-file") {
            idx += 1;
            if let Some(next) = args.get(idx) {
                if !next.is_empty() {
                    found = Some(PathBuf::from(next));
                }
                idx += 1;
            }
            continue;
        }
        idx += 1;
    }
    found
}

fn parse_window_size(raw: &str) -> Result<(u32, u32), String> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split(['x', 'X']);
    let (Some(w_raw), Some(h_raw), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(format!(
            "invalid --window-size value '{raw}' (expected WxH, e.g. 1024x576)"
        ));
    };
    if w_raw.is_empty()
        || h_raw.is_empty()
        || !w_raw.bytes().all(|b| b.is_ascii_digit())
        || !h_raw.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(format!(
            "invalid --window-size value '{raw}' (expected WxH with unsigned integer dimensions)"
        ));
    }
    let width = w_raw
        .parse::<u32>()
        .map_err(|_| format!("invalid --window-size value '{raw}' (width out of range)"))?;
    let height = h_raw
        .parse::<u32>()
        .map_err(|_| format!("invalid --window-size value '{raw}' (height out of range)"))?;
    if !(WINDOW_SIZE_MIN..=WINDOW_SIZE_MAX).contains(&width)
        || !(WINDOW_SIZE_MIN..=WINDOW_SIZE_MAX).contains(&height)
    {
        return Err(format!(
            "invalid --window-size value '{raw}' (width and height must be within {WINDOW_SIZE_MIN}..={WINDOW_SIZE_MAX})"
        ));
    }
    Ok((width, height))
}

/// Splits `--flag=<os_value>` without requiring `<os_value>` to be valid UTF-8.
fn split_long_flag_os(arg: &OsStr) -> Option<(String, OsString)> {
    if let Some(utf8) = arg.to_str() {
        let (k, v) = utf8.split_once('=')?;
        if k.starts_with("--") {
            return Some((k.to_owned(), OsString::from(v)));
        }
        return None;
    }

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let bytes = arg.as_bytes();
        let eq = bytes.iter().position(|&b| b == b'=')?;
        let key = std::str::from_utf8(&bytes[..eq]).ok()?;
        if !key.starts_with("--") {
            return None;
        }
        let val = OsStr::from_bytes(&bytes[eq + 1..]).to_os_string();
        Some((key.to_owned(), val))
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide: Vec<u16> = arg.encode_wide().collect();
        let eq = wide.iter().position(|&u| u == u16::from(b'='))?;
        let key = String::from_utf16(&wide[..eq]).ok()?;
        if !key.starts_with("--") {
            return None;
        }
        let val = OsString::from_wide(&wide[eq + 1..]);
        Some((key, val))
    }

    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// Resolves whether idle throttling is enabled using `v0.1.5` precedence:
///
/// `CLI > WOLF_IDLE_THROTTLE env > frontend.cfg > platform default (desktop: false, mobile: true)`.
#[must_use]
pub fn resolve_idle_throttle(
    cli: Option<bool>,
    env_val: Option<&str>,
    cfg_val: Option<bool>,
    is_mobile: bool,
) -> bool {
    if let Some(v) = cli {
        return v;
    }
    if let Some(raw) = env_val {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => return true,
            "0" | "false" | "no" | "off" => return false,
            _ => {}
        }
    }
    if let Some(v) = cfg_val {
        return v;
    }
    is_mobile
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn defaults_when_no_args_given() {
        let opts = parse_args(Vec::<String>::new()).expect("empty args parse");
        assert_eq!(opts, LaunchOptions::default());
        assert_eq!(opts.entry, EntryMode::Boot);
        assert!(!opts.help);
        assert!(!opts.fullscreen);
        assert_eq!(opts.idle_throttle, None);
    }

    #[test]
    fn parses_all_flags_in_separate_and_equals_forms() {
        let opts = parse_args(s(&[
            "--data-root",
            "work/Data",
            "--save-dir=work/Save",
            "--config-dir",
            "work/Config",
            "--entry=menu-primed",
            "--auto-new-game",
            "--frames",
            "240",
            "--capture=work/out/shot.png",
            "--bench-json",
            "work/out/bench.json",
            "--log-perf",
            "--asset-cache-mb",
            "128",
            "--touch-mode",
            "--scale=fit-linear",
            "--fullscreen",
            "--idle-throttle",
            "--no-audio",
            "--fps-tier",
            "med",
            "--eye-care=night",
        ]))
        .expect("parse full arg set");

        assert_eq!(opts.data_root, Some(PathBuf::from("work/Data")));
        assert_eq!(opts.save_dir, Some(PathBuf::from("work/Save")));
        assert_eq!(opts.config_dir, Some(PathBuf::from("work/Config")));
        assert_eq!(opts.entry, EntryMode::MenuPrimed);
        assert!(opts.auto_new_game);
        assert_eq!(opts.frames, Some(240));
        assert_eq!(opts.capture, Some(PathBuf::from("work/out/shot.png")));
        assert_eq!(opts.bench_json, Some(PathBuf::from("work/out/bench.json")));
        assert!(opts.log_perf);
        assert_eq!(opts.asset_cache_mb, Some(128));
        assert!(opts.touch_mode);
        assert_eq!(opts.scale, Some(ScalePreset::FitLinear));
        assert!(opts.fullscreen);
        assert_eq!(opts.idle_throttle, Some(true));
        assert!(opts.no_audio);
        assert_eq!(opts.fps_tier, Some(FpsTier::Med));
        assert_eq!(opts.eye_care, Some(EyeCarePreset::Night));
    }

    #[test]
    fn last_idle_throttle_flag_wins() {
        let off = parse_args(s(&["--idle-throttle", "--no-idle-throttle"])).unwrap();
        assert_eq!(off.idle_throttle, Some(false));

        let on = parse_args(s(&["--no-idle-throttle", "--idle-throttle"])).unwrap();
        assert_eq!(on.idle_throttle, Some(true));
    }

    #[test]
    fn help_short_and_long_flags() {
        assert!(parse_args(s(&["-h"])).unwrap().help);
        assert!(parse_args(s(&["--help"])).unwrap().help);
        assert!(!usage().is_empty());
    }

    #[test]
    fn rejects_invalid_arguments_and_values() {
        assert!(parse_args(s(&["--unknown-flag"])).is_err());
        assert!(parse_args(s(&["--entry", "invalid"])).is_err());
        assert!(parse_args(s(&["--frames", "abc"])).is_err());
        assert!(parse_args(s(&["--frames"])).is_err());
        assert!(parse_args(s(&["--asset-cache-mb", "0"])).is_err());
        assert!(parse_args(s(&["--scale", "bicubic"])).is_err());
        assert!(parse_args(s(&["--fps-tier", "ultra"])).is_err());
        assert!(parse_args(s(&["--eye-care", "sepia"])).is_err());
        assert!(parse_args(s(&["--fullscreen=true"])).is_err());
        assert!(parse_args(s(&["--data-root="])).is_err());
        assert!(parse_args(s(&["--bench-json"])).is_err());
        assert!(parse_args(s(&["--bench-json="])).is_err());
    }

    #[test]
    fn parses_bench_json_in_separate_and_equals_forms() {
        let separate = parse_args(s(&["--bench-json", "work/out/perf.json"]))
            .expect("parse separate --bench-json");
        assert_eq!(
            separate.bench_json,
            Some(PathBuf::from("work/out/perf.json"))
        );

        let inline = parse_args(s(&["--bench-json=work/out/perf_eq.json"]))
            .expect("parse inline --bench-json=");
        assert_eq!(
            inline.bench_json,
            Some(PathBuf::from("work/out/perf_eq.json"))
        );
        assert!(usage().contains("--bench-json"));
    }

    #[test]
    fn idle_throttle_resolution_follows_exact_priority() {
        // CLI overrides env, cfg, and platform default.
        assert!(!resolve_idle_throttle(
            Some(false),
            Some("1"),
            Some(true),
            true
        ));
        assert!(resolve_idle_throttle(
            Some(true),
            Some("0"),
            Some(false),
            false
        ));

        // Env overrides cfg and platform default for all truthy/falsy tokens.
        for truthy in ["1", "true", "TRUE", " yes ", "On"] {
            assert!(resolve_idle_throttle(
                None,
                Some(truthy),
                Some(false),
                false
            ));
        }
        for falsy in ["0", "false", "FALSE", " no ", "Off"] {
            assert!(!resolve_idle_throttle(None, Some(falsy), Some(true), true));
        }

        // Unrecognized or empty env falls through to cfg.
        assert!(resolve_idle_throttle(None, Some(""), Some(true), false));
        assert!(!resolve_idle_throttle(
            None,
            Some("maybe"),
            Some(false),
            true
        ));

        // Platform default when CLI, env, and cfg are absent.
        assert!(!resolve_idle_throttle(None, None, None, false));
        assert!(resolve_idle_throttle(None, None, None, true));
    }

    #[test]
    fn preset_conversions_and_cycles_are_consistent() {
        assert_eq!(FpsTier::High.next(), FpsTier::Med);
        assert_eq!(FpsTier::Med.next(), FpsTier::Low);
        assert_eq!(FpsTier::Low.next(), FpsTier::High);
        assert_eq!(FpsTier::High.target_fps(), 60);
        assert_eq!(FpsTier::Med.target_fps(), 30);
        assert_eq!(FpsTier::Low.target_fps(), 15);

        assert_eq!(ScalePreset::Integer.to_render_mode(), ScaleMode::Integer);
        assert_eq!(
            ScalePreset::FitNearest.to_render_mode(),
            ScaleMode::FitNearest
        );
        assert_eq!(
            ScalePreset::FitLinear.to_render_mode(),
            ScaleMode::FitLinear
        );
        assert_eq!(ScalePreset::Integer.next(), ScalePreset::FitNearest);
        assert_eq!(ScalePreset::FitNearest.next(), ScalePreset::FitLinear);
        assert_eq!(ScalePreset::FitLinear.next(), ScalePreset::Integer);

        assert_eq!(EyeCarePreset::Off.tint_rgb(), [1.0, 1.0, 1.0]);
        assert_eq!(EyeCarePreset::WarmPaper.tint_rgb(), [0.96, 0.92, 0.84]);
        assert_eq!(EyeCarePreset::Night.tint_rgb(), [0.78, 0.76, 0.72]);
    }

    #[test]
    fn rejects_zero_frames_with_capture() {
        let err = parse_args(s(&["--frames", "0", "--capture", "shot.png"]))
            .expect_err("zero frames with capture must fail");
        assert!(err.contains("--frames"));
    }

    #[test]
    fn parse_args_os_preserves_non_utf8_paths_without_panicking() {
        #[cfg(windows)]
        let raw_path = {
            use std::os::windows::ffi::OsStringExt;
            // Unpaired UTF-16 surrogate (invalid UTF-8, valid Windows WTF-16 path).
            OsString::from_wide(&[b'D' as u16, b':' as u16, b'\\' as u16, 0xD800, b'x' as u16])
        };
        #[cfg(unix)]
        let raw_path = {
            use std::os::unix::ffi::OsStrExt;
            OsStr::from_bytes(b"/tmp/data_\xff_dir").to_os_string()
        };
        #[cfg(not(any(windows, unix)))]
        let raw_path = OsString::from("fallback_path");

        let opts = parse_args_os([OsString::from("--data-root"), raw_path.clone()])
            .expect("separate non-UTF-8 path should parse");
        assert_eq!(opts.data_root, Some(PathBuf::from(&raw_path)));

        let mut inline = OsString::from("--capture=");
        inline.push(&raw_path);
        let opts_inline = parse_args_os([inline]).expect("inline non-UTF-8 path should parse");
        assert_eq!(opts_inline.capture, Some(PathBuf::from(&raw_path)));

        // Non-UTF-8 unknown flag returns an Err rather than panicking.
        assert!(parse_args_os([raw_path]).is_err());
    }

    #[test]
    fn parses_valid_window_size_forms_and_bounds() {
        let sep = parse_args(s(&["--window-size", "1024x576"])).expect("separate WxH");
        assert_eq!(sep.window_size, Some((1024, 576)));

        let inline = parse_args(s(&["--window-size=1024x576"])).expect("inline WxH");
        assert_eq!(inline.window_size, Some((1024, 576)));

        let upper_min = parse_args(s(&["--window-size", "64X64"])).expect("uppercase X min bound");
        assert_eq!(upper_min.window_size, Some((64, 64)));

        let max_bound =
            parse_args(s(&["--window-size=8192x8192"])).expect("inline max bound 8192x8192");
        assert_eq!(max_bound.window_size, Some((8192, 8192)));

        assert!(usage().contains("--window-size"));
    }

    #[test]
    fn rejects_invalid_or_out_of_range_window_size() {
        for bad in [
            "63x576",
            "1024x63",
            "8193x576",
            "1024x8193",
            "0x0",
            "1024",
            "1024x",
            "x576",
            "1024x576x2",
            "abcxdef",
            "",
        ] {
            assert!(
                parse_args(s(&["--window-size", bad])).is_err(),
                "separate --window-size {bad:?} should fail"
            );
            assert!(
                parse_args(s(&[&format!("--window-size={bad}")])).is_err(),
                "inline --window-size={bad:?} should fail"
            );
        }
        assert!(parse_args(s(&["--window-size"])).is_err());
    }

    #[test]
    fn parses_observability_flags_and_preserves_non_utf8_paths() {
        let separate = parse_args(s(&[
            "--exit-reason-file",
            "work/out/exit.json",
            "--no-error-dialog",
            "--bench-state-file",
            "work/out/state.json",
        ]))
        .expect("parse separate observability flags");
        assert_eq!(
            separate.exit_reason_file,
            Some(PathBuf::from("work/out/exit.json"))
        );
        assert!(separate.no_error_dialog);
        assert_eq!(
            separate.bench_state_file,
            Some(PathBuf::from("work/out/state.json"))
        );

        let inline = parse_args(s(&[
            "--exit-reason-file=work/out/exit_eq.json",
            "--bench-state-file=work/out/state_eq.json",
        ]))
        .expect("parse inline observability flags");
        assert_eq!(
            inline.exit_reason_file,
            Some(PathBuf::from("work/out/exit_eq.json"))
        );
        assert_eq!(
            inline.bench_state_file,
            Some(PathBuf::from("work/out/state_eq.json"))
        );

        assert!(parse_args(s(&["--no-error-dialog=true"])).is_err());
        assert!(parse_args(s(&["--exit-reason-file"])).is_err());
        assert!(parse_args(s(&["--exit-reason-file="])).is_err());
        assert!(parse_args(s(&["--bench-state-file"])).is_err());
        assert!(parse_args(s(&["--bench-state-file="])).is_err());

        assert!(usage().contains("--exit-reason-file"));
        assert!(usage().contains("--no-error-dialog"));
        assert!(usage().contains("--bench-state-file"));

        #[cfg(windows)]
        let raw_path = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[b'C' as u16, b':' as u16, b'\\' as u16, 0xD800, b'e' as u16])
        };
        #[cfg(unix)]
        let raw_path = {
            use std::os::unix::ffi::OsStrExt;
            OsStr::from_bytes(b"/tmp/obs_\xff_file.json").to_os_string()
        };
        #[cfg(not(any(windows, unix)))]
        let raw_path = OsString::from("obs_fallback.json");

        let opts_sep = parse_args_os([
            OsString::from("--exit-reason-file"),
            raw_path.clone(),
            OsString::from("--bench-state-file"),
            raw_path.clone(),
        ])
        .expect("separate non-UTF-8 observability paths should parse");
        assert_eq!(opts_sep.exit_reason_file, Some(PathBuf::from(&raw_path)));
        assert_eq!(opts_sep.bench_state_file, Some(PathBuf::from(&raw_path)));

        let mut exit_eq = OsString::from("--exit-reason-file=");
        exit_eq.push(&raw_path);
        let mut state_eq = OsString::from("--bench-state-file=");
        state_eq.push(&raw_path);
        let opts_eq = parse_args_os([exit_eq, state_eq])
            .expect("inline non-UTF-8 observability paths should parse");
        assert_eq!(opts_eq.exit_reason_file, Some(PathBuf::from(&raw_path)));
        assert_eq!(opts_eq.bench_state_file, Some(PathBuf::from(&raw_path)));
    }

    #[test]
    fn extract_exit_reason_file_from_raw_args_tolerates_invalid_siblings() {
        let raw: Vec<OsString> = [
            "--unknown-flag",
            "--window-size=bad",
            "--exit-reason-file",
            "work/out/first.json",
            "--frames",
            "not-a-number",
            "--exit-reason-file=work/out/second.json",
            "--exit-reason-file=",
            "--exit-reason-file",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(
            extract_exit_reason_file_from_raw_args(&raw),
            Some(PathBuf::from("work/out/second.json"))
        );

        let none_args: Vec<OsString> = ["--unknown", "--exit-reason-file=", "--exit-reason-file"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert_eq!(extract_exit_reason_file_from_raw_args(&none_args), None);

        #[cfg(windows)]
        let raw_path = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[b'E' as u16, b':' as u16, b'\\' as u16, 0xD800, b'r' as u16])
        };
        #[cfg(unix)]
        let raw_path = {
            use std::os::unix::ffi::OsStrExt;
            OsStr::from_bytes(b"/tmp/raw_\xff_exit.json").to_os_string()
        };
        #[cfg(not(any(windows, unix)))]
        let raw_path = OsString::from("raw_fallback.json");

        let mut inline_non_utf8 = OsString::from("--exit-reason-file=");
        inline_non_utf8.push(&raw_path);
        assert_eq!(
            extract_exit_reason_file_from_raw_args(&[
                raw_path.clone(),
                OsString::from("--bogus=1"),
                inline_non_utf8,
            ]),
            Some(PathBuf::from(&raw_path))
        );
        assert_eq!(
            extract_exit_reason_file_from_raw_args(&[
                OsString::from("--bogus"),
                OsString::from("--exit-reason-file"),
                raw_path.clone(),
            ]),
            Some(PathBuf::from(&raw_path))
        );
    }
}
