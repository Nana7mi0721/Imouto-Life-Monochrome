//! RAII `OH_NativeVSync` wrapper for display-synchronized frame pacing on OHOS.
//!
//! Passes `ptr::null_mut()` as callback `data` so `on_vsync_frame` dispatches
//! straight into the process-wide `OhosHostRuntime` singleton with zero heap
//! allocation and zero use-after-free window even if `OH_NativeVSync_Destroy`
//! races with an in-flight VSync notification.

use core::ffi::{c_char, c_void};
use core::ptr;
use std::panic::{catch_unwind, AssertUnwindSafe};

use super::ffi;
use super::lifecycle::runtime;
use super::log;

const VSYNC_NAME: &[u8] = b"wolf-shell\0";

#[allow(unsafe_code)]
unsafe extern "C" fn on_vsync_frame(timestamp: i64, _data: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        runtime().on_vsync(timestamp);
    }));
}

pub struct OhosVsync {
    ptr: *mut ffi::OH_NativeVSync,
    armed: bool,
}

// SAFETY: `OH_NativeVSync` is exclusively driven from the dedicated render thread,
// and `on_vsync_frame` never dereferences the instance pointer (`data` is always null).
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
            Some(Self { ptr, armed: false })
        }
    }

    #[allow(unsafe_code)]
    pub fn request_frame(&mut self) -> bool {
        if self.armed {
            return true;
        }
        // SAFETY: `self.ptr` is live until `Drop`, and `data` is intentionally null
        // so the callback never dereferences per-instance memory.
        let rc = unsafe {
            ffi::OH_NativeVSync_RequestFrame(self.ptr, Some(on_vsync_frame), ptr::null_mut())
        };
        if rc == 0 {
            self.armed = true;
            true
        } else {
            log::warn(&format!(
                "OH_NativeVSync_RequestFrame failed ({rc}); falling back to timer pacing"
            ));
            false
        }
    }

    pub fn mark_fired(&mut self) {
        self.armed = false;
    }

    pub fn disarm(&mut self) {
        self.armed = false;
    }

    pub fn is_armed(&self) -> bool {
        self.armed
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
