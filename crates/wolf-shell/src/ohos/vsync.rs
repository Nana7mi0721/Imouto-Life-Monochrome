//! RAII `OH_NativeVSync` wrapper for display-synchronized frame pacing on OHOS.
//!
//! Passes a monotonically increasing generation token (cast without provenance,
//! never dereferenced) as callback `data` so `on_vsync_frame` dispatches straight
//! into the process-wide `OhosHostRuntime` singleton with zero heap allocation
//! and zero use-after-free window even if `OH_NativeVSync_Destroy` races with an
//! in-flight VSync notification.

use core::ffi::{c_char, c_void};
use core::ptr;
use std::panic::{catch_unwind, AssertUnwindSafe};

use super::ffi;
use super::lifecycle::runtime;
use super::log;

const VSYNC_NAME: &[u8] = b"wolf-shell\0";
/// Consecutive 100 ms watchdog timeouts allowed while a callback is still in flight
/// before clearing the stuck generation and issuing a fresh `RequestFrame`.
const MAX_IN_FLIGHT_WATCHDOG_MISSES: u32 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VsyncTracker {
    next_generation: u64,
    active_generation: Option<u64>,
    watchdog_misses: u32,
}

impl VsyncTracker {
    pub(crate) fn begin_request(&mut self) -> Option<u64> {
        if self.active_generation.is_some() {
            return None;
        }
        let next = self.next_generation.wrapping_add(1).max(1);
        self.next_generation = next;
        self.active_generation = Some(next);
        self.watchdog_misses = 0;
        Some(next)
    }

    pub(crate) fn cancel_failed_request(&mut self, generation: u64) {
        if self.active_generation == Some(generation) {
            self.active_generation = None;
            self.watchdog_misses = 0;
        }
    }

    /// Returns `true` iff `generation` matches the currently active in-flight request.
    pub(crate) fn on_callback(&mut self, generation: u64) -> bool {
        if generation != 0 && self.active_generation == Some(generation) {
            self.active_generation = None;
            self.watchdog_misses = 0;
            true
        } else {
            false
        }
    }

    /// Records a watchdog timeout. Returns `true` only when no request is in flight
    /// or the in-flight request has missed [`MAX_IN_FLIGHT_WATCHDOG_MISSES`] consecutive
    /// timeouts so the caller may safely re-arm with a new generation.
    pub(crate) fn on_watchdog_timeout(&mut self) -> bool {
        if self.active_generation.is_some() {
            self.watchdog_misses = self.watchdog_misses.saturating_add(1);
            if self.watchdog_misses < MAX_IN_FLIGHT_WATCHDOG_MISSES {
                return false;
            }
            self.active_generation = None;
            self.watchdog_misses = 0;
        }
        true
    }

    pub(crate) fn disarm(&mut self) {
        self.active_generation = None;
        self.watchdog_misses = 0;
    }

    pub(crate) fn is_armed(&self) -> bool {
        self.active_generation.is_some()
    }
}

#[allow(unsafe_code)]
unsafe extern "C" fn on_vsync_frame(timestamp: i64, data: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let generation = data.addr() as u64;
        runtime().on_vsync(timestamp, generation);
    }));
}

pub struct OhosVsync {
    ptr: *mut ffi::OH_NativeVSync,
    tracker: VsyncTracker,
}

// SAFETY: `OH_NativeVSync` is exclusively driven from the dedicated render thread,
// and `on_vsync_frame` never dereferences `data` (it carries only an integer generation).
#[allow(unsafe_code)]
unsafe impl Send for OhosVsync {}

impl OhosVsync {
    #[allow(unsafe_code)]
    pub fn new() -> Option<Self> {
        let len = (VSYNC_NAME.len() - 1) as core::ffi::c_uint;
        // SAFETY: `VSYNC_NAME` is a valid NUL-terminated ASCII string of length `len`.
        let ptr = unsafe { ffi::OH_NativeVSync_Create(VSYNC_NAME.as_ptr().cast::<c_char>(), len) };
        if ptr.is_null() {
            log::warn("OH_NativeVSync_Create returned null; falling back to timer pacing");
            None
        } else {
            log::info("OH_NativeVSync created");
            Some(Self {
                ptr,
                tracker: VsyncTracker::default(),
            })
        }
    }

    #[allow(unsafe_code)]
    pub fn request_frame(&mut self) -> bool {
        let Some(generation) = self.tracker.begin_request() else {
            return true;
        };
        let token = ptr::without_provenance_mut(generation as usize);
        // SAFETY: `self.ptr` is live until `Drop`, and `token` is a non-dereferenced
        // integer generation counter.
        let rc = unsafe { ffi::OH_NativeVSync_RequestFrame(self.ptr, Some(on_vsync_frame), token) };
        if rc == 0 {
            true
        } else {
            self.tracker.cancel_failed_request(generation);
            log::warn(&format!(
                "OH_NativeVSync_RequestFrame failed ({rc}); falling back to timer pacing"
            ));
            false
        }
    }

    pub fn mark_fired(&mut self, generation: u64) -> bool {
        self.tracker.on_callback(generation)
    }

    pub fn on_watchdog_timeout(&mut self) -> bool {
        self.tracker.on_watchdog_timeout()
    }

    pub fn disarm(&mut self) {
        self.tracker.disarm();
    }

    pub fn is_armed(&self) -> bool {
        self.tracker.is_armed()
    }

    #[allow(unsafe_code)]
    pub fn period_hz(&mut self) -> Option<f32> {
        let mut period_ns: i64 = 0;
        // SAFETY: `self.ptr` is live until `Drop` and `&mut period_ns` is valid.
        let rc = unsafe { ffi::OH_NativeVSync_GetPeriod(self.ptr, &mut period_ns) };
        if rc == 0 {
            fps_from_period_ns(period_ns)
        } else {
            None
        }
    }

    #[allow(unsafe_code)]
    pub fn set_expected_frame_rate(&mut self, target_fps: u32) -> bool {
        let mut range = expected_rate_range_for_fps(target_fps);
        // SAFETY: `self.ptr` is live until `Drop` and `range` lives for the synchronous call.
        let rc = unsafe { ffi::OH_NativeVSync_SetExpectedFrameRateRange(self.ptr, &mut range) };
        if rc == 0 {
            log::info(&format!(
                "OH_NativeVSync_SetExpectedFrameRateRange({}..={}, expected={}) ok",
                range.min, range.max, range.expected
            ));
            true
        } else {
            log::warn(&format!(
                "OH_NativeVSync_SetExpectedFrameRateRange({}) failed: {rc}",
                range.expected
            ));
            false
        }
    }
}

pub(crate) fn expected_rate_range_for_fps(
    target_fps: u32,
) -> ffi::OH_NativeVSync_ExpectedRateRange {
    let fps = target_fps.clamp(15, 120) as i32;
    ffi::OH_NativeVSync_ExpectedRateRange {
        min: fps,
        max: fps,
        expected: fps,
    }
}

pub(crate) fn fps_from_period_ns(period_ns: i64) -> Option<f32> {
    if period_ns <= 0 {
        return None;
    }
    let hz = 1_000_000_000.0_f64 / (period_ns as f64);
    if hz.is_finite() && (20.0..=360.0).contains(&hz) {
        Some(hz as f32)
    } else {
        None
    }
}

impl Drop for OhosVsync {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: Pairs 1:1 with `OH_NativeVSync_Create`; callback never holds `self.ptr`.
            unsafe {
                ffi::OH_NativeVSync_Destroy(self.ptr);
            }
            self.ptr = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_prevents_double_arm_and_ignores_stale_callbacks() {
        let mut tracker = VsyncTracker::default();
        let g1 = tracker.begin_request().expect("arm g1");
        assert!(tracker.is_armed());
        // Already in flight: must not double-arm.
        assert_eq!(tracker.begin_request(), None);
        // Wrong generation ignored.
        assert!(!tracker.on_callback(0));
        assert!(!tracker.on_callback(g1 + 1));
        assert!(tracker.is_armed());
        // Matching generation clears in-flight state.
        assert!(tracker.on_callback(g1));
        assert!(!tracker.is_armed());

        // Single/double watchdog timeout must not clear an in-flight request.
        let g2 = tracker.begin_request().expect("arm g2");
        assert!(!tracker.on_watchdog_timeout());
        assert!(!tracker.on_watchdog_timeout());
        assert!(tracker.is_armed());
        // Third consecutive timeout recovers to avoid permanent stall.
        assert!(tracker.on_watchdog_timeout());
        assert!(!tracker.is_armed());
        // Re-arm produces a new generation; late g2 callback must be ignored.
        let g3 = tracker.begin_request().expect("arm g3");
        assert_ne!(g2, g3);
        assert!(!tracker.on_callback(g2));
        assert!(tracker.is_armed());
        assert!(tracker.on_callback(g3));
        assert!(!tracker.is_armed());
    }

    #[test]
    fn disarm_invalidates_pending_generation() {
        let mut tracker = VsyncTracker::default();
        let g1 = tracker.begin_request().expect("arm g1");
        tracker.disarm();
        assert!(!tracker.is_armed());
        assert!(!tracker.on_callback(g1));
        let g2 = tracker.begin_request().expect("arm g2");
        assert_ne!(g1, g2);
        assert!(!tracker.on_callback(g1));
        assert!(tracker.on_callback(g2));
    }

    #[test]
    fn expected_rate_range_and_period_hz_helpers_clamp_cleanly() {
        assert_eq!(
            expected_rate_range_for_fps(60),
            ffi::OH_NativeVSync_ExpectedRateRange {
                min: 60,
                max: 60,
                expected: 60,
            }
        );
        assert_eq!(
            expected_rate_range_for_fps(90),
            ffi::OH_NativeVSync_ExpectedRateRange {
                min: 90,
                max: 90,
                expected: 90,
            }
        );
        assert_eq!(
            expected_rate_range_for_fps(240),
            ffi::OH_NativeVSync_ExpectedRateRange {
                min: 120,
                max: 120,
                expected: 120,
            }
        );
        assert_eq!(
            expected_rate_range_for_fps(5),
            ffi::OH_NativeVSync_ExpectedRateRange {
                min: 15,
                max: 15,
                expected: 15,
            }
        );
        assert_eq!(fps_from_period_ns(0), None);
        assert_eq!(fps_from_period_ns(-100), None);
        assert_eq!(fps_from_period_ns(1), None);
        assert!((fps_from_period_ns(8_333_333).expect("120Hz") - 120.0).abs() < 0.1);
        assert!((fps_from_period_ns(16_666_667).expect("60Hz") - 60.0).abs() < 0.1);
    }
}
