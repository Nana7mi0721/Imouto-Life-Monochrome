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
