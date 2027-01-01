//! Windows high-resolution timer guard and wake/spin frame-pacing helpers.
//!
//! Keeps `wolf-render` free of `unsafe` code and adds zero external crates: on
//! Windows, `winmm`'s `timeBeginPeriod(1)` / `timeEndPeriod(1)` tightens OS timer
//! wake granularity to ~1 ms for the lifetime of the desktop event loop.
//!
//! On desktop 60 Hz non-idle-throttled frames, [`plan_frame_wake`] wakes slightly
//! early (`WOLF_PACE_SPIN_US`, default `1800 µs`, clamped to `0..=4000 µs`) so
//! [`spin_until`] can land accurately on the target deadline without OS wakeup
//! quantization jitter.

use std::time::{Duration, Instant};

use crate::cli::FpsTier;

/// Fixed game logic frequency (`60 Hz`).
pub const LOGIC_HZ: u32 = 60;
/// Fixed logic frame duration (`16_667 µs`, unchanged by render rate).
pub const LOGIC_FRAME_DURATION: Duration = Duration::from_micros(16_667);
/// Maximum logic ticks executed in one event-loop wake during catch-up.
pub const MAX_LOGIC_CATCHUP_TICKS: u32 = 4;

const LOGIC_FRAME_NS: u64 = 16_667_000;

/// Platform family used to pick FPS tier policy and VSync behavior.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefreshPlatform {
    /// Windows, macOS, Linux desktop (`wolf-shell` wgpu).
    Desktop,
    /// Android (`wolf-shell` + `platforms/android` host).
    Android,
    /// iOS (`wolf-shell` + `wgpu` Metal).
    Ios,
    /// HarmonyOS NEXT (`wolf-shell` + `OH_NativeXComponent` / `OH_NativeVSync`).
    Harmony,
}

/// Returns the current host's [`RefreshPlatform`].
#[must_use]
pub fn host_refresh_platform() -> RefreshPlatform {
    use crate::platform::{CurrentPlatform, PlatformServices};

    CurrentPlatform::refresh_platform()
}

/// User-selected FPS cap (`target_fps` in `frontend.cfg`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RefreshCap {
    /// Follow platform default (`default_target_fps`).
    #[default]
    Auto,
    /// Lock presentation target at 60 Hz.
    Hz60,
    /// Target 80 Hz (ProMotion integer divisor).
    Hz80,
    /// Target 90 Hz.
    Hz90,
    /// Target 120 Hz.
    Hz120,
}

impl RefreshCap {
    /// Parses `auto` or `60`/`80`/`90`/`120`.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "60" => Some(Self::Hz60),
            "80" => Some(Self::Hz80),
            "90" => Some(Self::Hz90),
            "120" => Some(Self::Hz120),
            _ => None,
        }
    }

    /// Serializes to the canonical `frontend.cfg` value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Hz60 => "60",
            Self::Hz80 => "80",
            Self::Hz90 => "90",
            Self::Hz120 => "120",
        }
    }

    /// Explicit FPS value, or `None` for [`RefreshCap::Auto`].
    #[must_use]
    pub const fn explicit_hz(self) -> Option<u32> {
        match self {
            Self::Auto => None,
            Self::Hz60 => Some(60),
            Self::Hz80 => Some(80),
            Self::Hz90 => Some(90),
            Self::Hz120 => Some(120),
        }
    }

    /// Converts a concrete FPS value into a `RefreshCap`, or `None` if unsupported.
    #[must_use]
    pub const fn from_hz(fps: u32) -> Option<Self> {
        match fps {
            60 => Some(Self::Hz60),
            80 => Some(Self::Hz80),
            90 => Some(Self::Hz90),
            120 => Some(Self::Hz120),
            _ => None,
        }
    }
}

/// Computes the sorted, ascending FPS tiers offered to the user for `platform`.
///
/// * `Desktop`: always `60`; adds `90` when `max_hz >= 88.5`; adds `120` when `max_hz >= 118.5`.
/// * `Android` / `Harmony`: always `60`; adds `90` only when a reported mode lies in
///   `[88.5, 91.5]`; adds `120` only when a reported mode is `>= 118.5` (never offers `90`
///   on 60/120 LTPO panels).
/// * `Ios`: always `60`; on ProMotion (`max_hz >= 118.5`) offers `[60, 80, 120]`; never `90`.
#[must_use]
pub fn available_fps_tiers(platform: RefreshPlatform, reported_modes_hz: &[f32]) -> Vec<u32> {
    let valid: Vec<f32> = reported_modes_hz
        .iter()
        .copied()
        .filter(|hz| hz.is_finite() && *hz > 0.0)
        .collect();
    let max_hz = valid.iter().copied().fold(0.0_f32, f32::max);
    match platform {
        RefreshPlatform::Desktop => {
            let mut tiers = vec![60];
            if max_hz >= 88.5 {
                tiers.push(90);
            }
            if max_hz >= 118.5 {
                tiers.push(120);
            }
            tiers
        }
        RefreshPlatform::Android | RefreshPlatform::Harmony => {
            let mut tiers = vec![60];
            if valid.iter().any(|&hz| (88.5..=91.5).contains(&hz)) {
                tiers.push(90);
            }
            if valid.iter().any(|&hz| hz >= 118.5) {
                tiers.push(120);
            }
            tiers
        }
        RefreshPlatform::Ios => {
            if max_hz >= 118.5 {
                vec![60, 80, 120]
            } else {
                vec![60]
            }
        }
    }
}

/// Platform default presentation FPS when `target_fps` is `auto`.
#[must_use]
pub fn default_target_fps(platform: RefreshPlatform, tiers: &[u32]) -> u32 {
    match platform {
        RefreshPlatform::Desktop => tiers.last().copied().unwrap_or(60),
        RefreshPlatform::Android | RefreshPlatform::Ios | RefreshPlatform::Harmony => 60,
    }
}

/// Clamps `desired` FPS into the available `tiers`: largest tier `<= desired`,
/// or the smallest tier when `desired` lies below all of them (`60` when `tiers` is empty).
#[must_use]
pub fn clamp_to_tiers(desired: u32, tiers: &[u32]) -> u32 {
    let mut below: Option<u32> = None;
    let mut min_tier: Option<u32> = None;
    for &t in tiers {
        if t == 0 {
            continue;
        }
        min_tier = Some(min_tier.map_or(t, |m| m.min(t)));
        if t <= desired {
            below = Some(below.map_or(t, |b| b.max(t)));
        }
    }
    below.or(min_tier).unwrap_or(60)
}

/// Next tier in ascending wrap-around order after `current` (for panel cycling).
#[must_use]
pub fn next_fps_in_tiers(tiers: &[u32], current: u32) -> u32 {
    let mut sorted: Vec<u32> = tiers.iter().copied().filter(|&t| t > 0).collect();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted.is_empty() {
        return 60;
    }
    sorted
        .iter()
        .copied()
        .find(|&t| t > current)
        .unwrap_or(sorted[0])
}

/// Resolved presentation target and power-saving stride for one frame loop state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRateResolution {
    /// Presentation FPS (`60/80/90/120` normally, `30`/`15` for legacy Med/Low).
    pub target_fps: u32,
    /// Fixed logic rate (`LOGIC_HZ`, always 60).
    pub logic_fps: u32,
    /// Render stride in logic ticks (`1` normal/high-refresh, `2` Med, `4` Low).
    pub stride: u32,
}

/// Resolves presentation FPS with strict priority:
/// CLI `--fps-tier` (`60`/`high` lock 60 Hz; `med`/`low` run 30/15 Hz stride) >
/// explicit `target_fps` (`60/80/90/120`, clamped to display tiers) >
/// legacy power-saving `fps_tier` (`med`/`low`) >
/// explicit legacy `fps_tier=high` from an external `--config-dir` (locks 60 Hz) >
/// platform `default_target_fps`.
#[must_use]
pub fn resolve_frame_rate(
    platform: RefreshPlatform,
    tiers: &[u32],
    target_cap: RefreshCap,
    fps_tier: FpsTier,
    cli_fps_tier: Option<FpsTier>,
    fps_tier_explicit_in_file: bool,
    explicit_config_dir: bool,
) -> FrameRateResolution {
    if let Some(cli) = cli_fps_tier {
        return match cli {
            FpsTier::High => FrameRateResolution {
                target_fps: 60,
                logic_fps: LOGIC_HZ,
                stride: 1,
            },
            FpsTier::Med => FrameRateResolution {
                target_fps: 30,
                logic_fps: LOGIC_HZ,
                stride: 2,
            },
            FpsTier::Low => FrameRateResolution {
                target_fps: 15,
                logic_fps: LOGIC_HZ,
                stride: 4,
            },
        };
    }

    if let Some(desired) = target_cap.explicit_hz() {
        return FrameRateResolution {
            target_fps: clamp_to_tiers(desired, tiers),
            logic_fps: LOGIC_HZ,
            stride: 1,
        };
    }

    match fps_tier {
        FpsTier::Med => FrameRateResolution {
            target_fps: 30,
            logic_fps: LOGIC_HZ,
            stride: 2,
        },
        FpsTier::Low => FrameRateResolution {
            target_fps: 15,
            logic_fps: LOGIC_HZ,
            stride: 4,
        },
        FpsTier::High if fps_tier_explicit_in_file && explicit_config_dir => FrameRateResolution {
            target_fps: 60,
            logic_fps: LOGIC_HZ,
            stride: 1,
        },
        FpsTier::High => FrameRateResolution {
            target_fps: clamp_to_tiers(default_target_fps(platform, tiers), tiers),
            logic_fps: LOGIC_HZ,
            stride: 1,
        },
    }
}

/// Render frame interval in nanoseconds for `effective_fps` (minimum `1` FPS guard).
#[must_use]
pub fn render_interval_for_fps(effective_fps: u32) -> Duration {
    Duration::from_nanos(1_000_000_000 / u64::from(effective_fps.max(1)))
}

/// Effective spin lead time: `0` on Android/iOS/Harmony (VSync/Choreographer/CADisplayLink
/// owns pacing, zero busy-wait); on desktop high refresh (`> 60` Hz) clamped to
/// `base_lead.min(render_interval / 4)`; at desktop 60 Hz `base_lead` unchanged.
#[must_use]
pub fn effective_spin_lead(
    platform: RefreshPlatform,
    target_fps: u32,
    render_interval: Duration,
    base_lead: Duration,
) -> Duration {
    match platform {
        RefreshPlatform::Android | RefreshPlatform::Ios | RefreshPlatform::Harmony => {
            Duration::ZERO
        }
        RefreshPlatform::Desktop => {
            if target_fps > 60 {
                base_lead.min(render_interval / 4)
            } else {
                base_lead
            }
        }
    }
}

/// Pure logic-tick catch-up decision in integer nanoseconds using `LOGIC_FRAME_DURATION`
/// (`16_667_000 ns`) and `MAX_LOGIC_CATCHUP_TICKS` (`4`).
///
/// Returns `(ticks_to_run, next_logic_deadline_ns)`. When `now_ns < next_logic_ns`
/// returns `(0, next_logic_ns)` (render-only wake must never step logic early).
#[must_use]
pub fn logic_ticks_due_ns(now_ns: u64, next_logic_ns: u64, idle_catchup_all: bool) -> (u32, u64) {
    if now_ns < next_logic_ns {
        return (0, next_logic_ns);
    }
    let behind = now_ns - next_logic_ns;
    if behind > LOGIC_FRAME_NS * u64::from(MAX_LOGIC_CATCHUP_TICKS) {
        let ticks = if idle_catchup_all {
            MAX_LOGIC_CATCHUP_TICKS
        } else {
            1
        };
        return (ticks, now_ns.saturating_add(LOGIC_FRAME_NS));
    }
    let mut count = 0u32;
    let mut next = next_logic_ns;
    while now_ns >= next && count < MAX_LOGIC_CATCHUP_TICKS {
        next = next.saturating_add(LOGIC_FRAME_NS);
        count += 1;
    }
    (count.max(1), next)
}

/// Advances a periodic deadline by `interval_ns` without building a burst backlog.
#[must_use]
pub fn advance_deadline_no_burst_ns(next_ns: u64, now_ns: u64, interval_ns: u64) -> u64 {
    let interval = interval_ns.max(1);
    let candidate = next_ns.saturating_add(interval);
    if candidate <= now_ns {
        now_ns.saturating_add(interval)
    } else {
        candidate
    }
}

/// Simulates the decoupled event-driven loop (`logic_ticks_due_ns` +
/// `advance_deadline_no_burst_ns`) for `duration`, returning `(logic_ticks, render_frames)`.
#[must_use]
pub fn simulate_decoupled_pacing(target_fps: u32, duration: Duration) -> (u32, u32) {
    let duration_ns = duration.as_nanos().min(u128::from(u64::MAX)) as u64;
    let interval_ns = render_interval_for_fps(target_fps).as_nanos() as u64;
    let mut next_logic = 0u64;
    let mut next_render = interval_ns;
    let mut logic_ticks = 0u32;
    let mut render_frames = 0u32;
    let mut iterations = 0u32;
    loop {
        let now = next_logic.min(next_render);
        if now > duration_ns || iterations >= 10_000_000 {
            break;
        }
        iterations += 1;
        let (ticks, new_next_logic) = logic_ticks_due_ns(now, next_logic, false);
        logic_ticks = logic_ticks.saturating_add(ticks);
        next_logic = new_next_logic;
        if now >= next_render {
            render_frames = render_frames.saturating_add(1);
            next_render = advance_deadline_no_burst_ns(next_render, now, interval_ns);
        }
    }
    (logic_ticks, render_frames)
}

/// Default early-wakeup spin lead time (1.8 ms).
pub const DEFAULT_PACE_SPIN_US: u64 = 1_800;

/// Maximum permitted spin lead time (4.0 ms) to cap busy-wait CPU overhead.
pub const MAX_PACE_SPIN_US: u64 = 4_000;

/// Environment variable overriding [`DEFAULT_PACE_SPIN_US`] (clamped to `0..=4000`).
pub const PACE_SPIN_ENV_VAR: &str = "WOLF_PACE_SPIN_US";

/// Resolves the early-wakeup spin lead time from an optional `WOLF_PACE_SPIN_US`
/// environment string, clamping valid integers to `0..=MAX_PACE_SPIN_US`.
#[must_use]
pub fn resolve_pace_spin_duration(env_value: Option<&str>) -> Duration {
    let us = env_value
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or(DEFAULT_PACE_SPIN_US, |v| v.min(MAX_PACE_SPIN_US));
    Duration::from_micros(us)
}

/// Reads [`PACE_SPIN_ENV_VAR`] from the process environment and resolves the spin lead.
#[must_use]
pub fn pace_spin_duration_from_env() -> Duration {
    let raw = std::env::var(PACE_SPIN_ENV_VAR).ok();
    resolve_pace_spin_duration(raw.as_deref())
}

/// Scheduling decision for waiting until the next frame deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakePlan {
    /// Deadline has already arrived or passed; step immediately.
    RunNow,
    /// Sleep until the given instant via `ControlFlow::WaitUntil`.
    WaitUntil(Instant),
    /// Within the spin lead window; busy-wait briefly to land on `target`.
    SpinThenRun { target: Instant },
}

/// Computes how to wait for `target` from `now`.
///
/// When `high_precision` is `false` (idle-throttled, non-60 Hz tier, or Android)
/// or `spin_lead` is zero, falls back to sleeping directly until `target`.
#[must_use]
pub fn plan_frame_wake(
    now: Instant,
    target: Instant,
    spin_lead: Duration,
    high_precision: bool,
) -> WakePlan {
    if now >= target {
        return WakePlan::RunNow;
    }
    if !high_precision || spin_lead.is_zero() {
        return WakePlan::WaitUntil(target);
    }
    let remaining = target.saturating_duration_since(now);
    if remaining <= spin_lead {
        WakePlan::SpinThenRun { target }
    } else {
        WakePlan::WaitUntil(target - spin_lead)
    }
}

/// Busy-waits with `std::hint::spin_loop()` until `Instant::now() >= target`.
#[inline]
pub fn spin_until(target: Instant) {
    while Instant::now() < target {
        std::hint::spin_loop();
    }
}

/// RAII guard raising the Windows system timer resolution to 1 ms while alive.
///
/// Calls `timeBeginPeriod(1)` on construction and pairs `timeEndPeriod(1)` on drop
/// only when acquisition succeeded. On non-Windows platforms this is a zero-sized no-op.
#[derive(Debug)]
pub struct HighResTimerGuard {
    #[cfg(target_os = "windows")]
    active: bool,
}

#[cfg(target_os = "windows")]
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(u_period: u32) -> u32;
    fn timeEndPeriod(u_period: u32) -> u32;
}

impl HighResTimerGuard {
    /// Attempts to acquire a 1 ms OS timer period on Windows.
    #[must_use]
    pub fn new() -> Self {
        #[cfg(target_os = "windows")]
        {
            // SAFETY: `timeBeginPeriod(1)` is a thread-safe process-wide winmm call
            // paired with `timeEndPeriod(1)` in `Drop` when it returns `TIMERR_NOERROR` (0).
            #[allow(unsafe_code)]
            let active = unsafe { timeBeginPeriod(1) == 0 };
            Self { active }
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self {}
        }
    }

    /// Returns whether a 1 ms OS timer period is currently held by this guard.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            self.active
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }
}

impl Default for HighResTimerGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        if self.active {
            // SAFETY: Matches the successful `timeBeginPeriod(1)` call in `new()`.
            #[allow(unsafe_code)]
            unsafe {
                let _ = timeEndPeriod(1);
            }
            self.active = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_pace_spin_duration_handles_defaults_and_clamping() {
        assert_eq!(
            resolve_pace_spin_duration(None),
            Duration::from_micros(DEFAULT_PACE_SPIN_US)
        );
        assert_eq!(
            resolve_pace_spin_duration(Some("")),
            Duration::from_micros(DEFAULT_PACE_SPIN_US)
        );
        assert_eq!(
            resolve_pace_spin_duration(Some("invalid")),
            Duration::from_micros(DEFAULT_PACE_SPIN_US)
        );
        assert_eq!(resolve_pace_spin_duration(Some("0")), Duration::ZERO);
        assert_eq!(
            resolve_pace_spin_duration(Some(" 2200 ")),
            Duration::from_micros(2_200)
        );
        assert_eq!(
            resolve_pace_spin_duration(Some("99999")),
            Duration::from_micros(MAX_PACE_SPIN_US)
        );
    }

    #[test]
    fn plan_frame_wake_covers_all_boundaries() {
        let now = Instant::now();
        let lead = Duration::from_micros(1_800);

        // Overdue or exact deadline runs immediately.
        assert_eq!(plan_frame_wake(now, now, lead, true), WakePlan::RunNow);
        assert_eq!(
            plan_frame_wake(now, now - Duration::from_micros(50), lead, true),
            WakePlan::RunNow
        );

        // Remaining > lead wakes early by `lead`.
        let far = now + Duration::from_micros(10_000);
        assert_eq!(
            plan_frame_wake(now, far, lead, true),
            WakePlan::WaitUntil(far - lead)
        );

        // Remaining == lead and < lead spin directly to target.
        let exact = now + lead;
        assert_eq!(
            plan_frame_wake(now, exact, lead, true),
            WakePlan::SpinThenRun { target: exact }
        );
        let near = now + Duration::from_micros(500);
        assert_eq!(
            plan_frame_wake(now, near, lead, true),
            WakePlan::SpinThenRun { target: near }
        );

        // Idle-throttled / disabled high precision never spins.
        assert_eq!(
            plan_frame_wake(now, near, lead, false),
            WakePlan::WaitUntil(near)
        );
        assert_eq!(
            plan_frame_wake(now, far, lead, false),
            WakePlan::WaitUntil(far)
        );

        // Zero spin lead disables early wake/spin even in high-precision mode.
        assert_eq!(
            plan_frame_wake(now, near, Duration::ZERO, true),
            WakePlan::WaitUntil(near)
        );
    }

    #[test]
    fn high_res_timer_guard_constructs_and_drops_cleanly() {
        let guard = HighResTimerGuard::new();
        #[cfg(target_os = "windows")]
        assert!(guard.is_active());
        #[cfg(not(target_os = "windows"))]
        assert!(!guard.is_active());
        drop(guard);
    }

    #[test]
    fn spin_until_returns_at_or_after_target() {
        let target = Instant::now() + Duration::from_micros(200);
        spin_until(target);
        assert!(Instant::now() >= target);
    }
}

#[cfg(test)]
mod fps_model_tests {
    use super::*;

    #[test]
    fn available_tiers_and_defaults_match_platform_matrix() {
        let pc144 = available_fps_tiers(RefreshPlatform::Desktop, &[59.95, 60.0, 144.0]);
        assert_eq!(pc144, vec![60, 90, 120]);
        assert_eq!(default_target_fps(RefreshPlatform::Desktop, &pc144), 120);

        let pc144_vsync144 = available_fps_tiers(RefreshPlatform::Desktop, &[144.0]);
        assert_eq!(pc144_vsync144, vec![60, 90, 120]);

        let pc60 = available_fps_tiers(RefreshPlatform::Desktop, &[60.0]);
        assert_eq!(pc60, vec![60]);
        assert_eq!(default_target_fps(RefreshPlatform::Desktop, &pc60), 60);

        // PC 100 Hz has max >= 88.5 so 90 is offered, 120 is not.
        assert_eq!(
            available_fps_tiers(RefreshPlatform::Desktop, &[100.0]),
            vec![60, 90]
        );

        // Android 60/120 LTPO never offers 90 and defaults to 60.
        let ltpo = available_fps_tiers(RefreshPlatform::Android, &[60.0, 120.0]);
        assert_eq!(ltpo, vec![60, 120]);
        assert_eq!(default_target_fps(RefreshPlatform::Android, &ltpo), 60);

        let android_full = available_fps_tiers(RefreshPlatform::Android, &[60.0, 90.0, 120.0]);
        assert_eq!(android_full, vec![60, 90, 120]);
        assert_eq!(
            default_target_fps(RefreshPlatform::Android, &android_full),
            60
        );
        assert!(!available_fps_tiers(RefreshPlatform::Android, &[60.0, 120.0]).contains(&90));
        assert_eq!(
            available_fps_tiers(RefreshPlatform::Android, &[59.94]),
            vec![60]
        );
        assert_eq!(available_fps_tiers(RefreshPlatform::Android, &[]), vec![60]);

        let ios_promotion = available_fps_tiers(RefreshPlatform::Ios, &[120.0]);
        assert_eq!(ios_promotion, vec![60, 80, 120]);
        assert!(!ios_promotion.contains(&90));
        assert_eq!(default_target_fps(RefreshPlatform::Ios, &ios_promotion), 60);

        let ios60 = available_fps_tiers(RefreshPlatform::Ios, &[60.0]);
        assert_eq!(ios60, vec![60]);
        assert_eq!(default_target_fps(RefreshPlatform::Ios, &ios60), 60);

        let harmony_full = available_fps_tiers(RefreshPlatform::Harmony, &[60.0, 90.0, 120.0]);
        assert_eq!(harmony_full, vec![60, 90, 120]);
        assert_eq!(
            default_target_fps(RefreshPlatform::Harmony, &harmony_full),
            60
        );
        let harmony_ltpo = available_fps_tiers(RefreshPlatform::Harmony, &[60.0, 120.0]);
        assert_eq!(harmony_ltpo, vec![60, 120]);
        assert_eq!(available_fps_tiers(RefreshPlatform::Harmony, &[]), vec![60]);

        assert_eq!(RefreshCap::parse("auto"), Some(RefreshCap::Auto));
        assert_eq!(RefreshCap::parse("120"), Some(RefreshCap::Hz120));
        assert_eq!(RefreshCap::parse("75"), None);
        for cap in [
            RefreshCap::Auto,
            RefreshCap::Hz60,
            RefreshCap::Hz80,
            RefreshCap::Hz90,
            RefreshCap::Hz120,
        ] {
            assert_eq!(RefreshCap::parse(cap.as_str()), Some(cap));
        }
    }

    #[test]
    fn resolve_frame_rate_cli_override_and_legacy_compat() {
        let tiers = [60, 90, 120];
        // PC default Auto on 144 Hz monitor: high refresh default (120).
        let auto = resolve_frame_rate(
            RefreshPlatform::Desktop,
            &tiers,
            RefreshCap::Auto,
            FpsTier::High,
            None,
            false,
            false,
        );
        assert_eq!(auto.target_fps, 120);
        assert_eq!(auto.stride, 1);
        assert_eq!(auto.logic_fps, 60);

        // CLI `--fps-tier high` and `--fps-tier 60` both arrive as Some(FpsTier::High): lock 60.
        let cli = Some(FpsTier::High);
        let locked = resolve_frame_rate(
            RefreshPlatform::Desktop,
            &tiers,
            RefreshCap::Auto,
            FpsTier::High,
            cli,
            false,
            false,
        );
        assert_eq!(locked.target_fps, 60);
        assert_eq!(locked.stride, 1);

        // CLI `--fps-tier med` / `low` keep 30/15 power-saving step.
        let med = resolve_frame_rate(
            RefreshPlatform::Desktop,
            &tiers,
            RefreshCap::Hz120,
            FpsTier::Med,
            Some(FpsTier::Med),
            false,
            false,
        );
        assert_eq!((med.target_fps, med.stride), (30, 2));
        let low = resolve_frame_rate(
            RefreshPlatform::Desktop,
            &tiers,
            RefreshCap::Auto,
            FpsTier::Low,
            Some(FpsTier::Low),
            false,
            false,
        );
        assert_eq!((low.target_fps, low.stride), (15, 4));

        // Config `target_fps = 60` locks 60 even with `fps_tier=high`.
        let cap60 = resolve_frame_rate(
            RefreshPlatform::Desktop,
            &tiers,
            RefreshCap::Hz60,
            FpsTier::High,
            None,
            true,
            false,
        );
        assert_eq!(cap60.target_fps, 60);

        // Monitor with only 60 Hz clamps saved 120 preference down to 60.
        let clamped60 = resolve_frame_rate(
            RefreshPlatform::Desktop,
            &[60],
            RefreshCap::Hz120,
            FpsTier::High,
            None,
            false,
            false,
        );
        assert_eq!(clamped60.target_fps, 60);

        // Legacy `fps_tier=med` in config still yields 30 Hz stride 2.
        let cfg_med = resolve_frame_rate(
            RefreshPlatform::Desktop,
            &tiers,
            RefreshCap::Auto,
            FpsTier::Med,
            None,
            true,
            false,
        );
        assert_eq!((cfg_med.target_fps, cfg_med.stride), (30, 2));

        // ImoutoBench `--config-dir` with legacy `fps_tier=high` locks 60 Hz.
        let bench_cfg = resolve_frame_rate(
            RefreshPlatform::Desktop,
            &tiers,
            RefreshCap::Auto,
            FpsTier::High,
            None,
            true,
            true,
        );
        assert_eq!(bench_cfg.target_fps, 60);

        // Mobile default is 60 even on 120 Hz panels.
        let android_auto = resolve_frame_rate(
            RefreshPlatform::Android,
            &[60, 120],
            RefreshCap::Auto,
            FpsTier::High,
            None,
            false,
            false,
        );
        assert_eq!(android_auto.target_fps, 60);
        let harmony_auto = resolve_frame_rate(
            RefreshPlatform::Harmony,
            &[60, 90, 120],
            RefreshCap::Auto,
            FpsTier::High,
            None,
            false,
            false,
        );
        assert_eq!(harmony_auto.target_fps, 60);
    }

    #[test]
    fn spin_lead_clamps_only_desktop_high_refresh() {
        let base = Duration::from_micros(1_800);
        let i120 = render_interval_for_fps(120);
        // Default 1.8 ms fits under 120 Hz quarter interval (~2.08 ms).
        assert_eq!(
            effective_spin_lead(RefreshPlatform::Desktop, 120, i120, base),
            base
        );
        // Larger base spin (4 ms) clamps to render_interval / 4.
        let big_base = Duration::from_micros(4_000);
        assert_eq!(
            effective_spin_lead(RefreshPlatform::Desktop, 120, i120, big_base),
            i120 / 4
        );
        // Desktop 60 Hz keeps base lead unchanged.
        assert_eq!(
            effective_spin_lead(
                RefreshPlatform::Desktop,
                60,
                render_interval_for_fps(60),
                big_base
            ),
            big_base
        );
        // Android, iOS, and Harmony never busy-wait spin.
        assert_eq!(
            effective_spin_lead(RefreshPlatform::Android, 120, i120, base),
            Duration::ZERO
        );
        assert_eq!(
            effective_spin_lead(RefreshPlatform::Ios, 80, i120, base),
            Duration::ZERO
        );
        assert_eq!(
            effective_spin_lead(RefreshPlatform::Harmony, 120, i120, base),
            Duration::ZERO
        );
    }

    #[test]
    fn decoupled_120hz_simulation_keeps_60_logic_ticks_in_one_second() {
        for (fps, expected_renders) in [(60, 60), (90, 90), (120, 120)] {
            let (logic_ticks, renders) = simulate_decoupled_pacing(fps, Duration::from_secs(1));
            assert_eq!(
                logic_ticks, 60,
                "target {fps} Hz must not speed up 60 Hz logic: {logic_ticks} ticks"
            );
            assert!(
                renders.abs_diff(expected_renders) <= 2,
                "target {fps} Hz should render ~{expected_renders} frames, got {renders}"
            );
        }

        // Render-only wake before next logic deadline produces 0 logic ticks.
        assert_eq!(
            logic_ticks_due_ns(5_000_000, 16_667_000, false),
            (0, 16_667_000)
        );
        // Exact logic deadline produces 1 tick and advances next deadline by LOGIC_FRAME_NS.
        assert_eq!(
            logic_ticks_due_ns(16_667_000, 16_667_000, false),
            (1, 33_334_000)
        );
    }
}
