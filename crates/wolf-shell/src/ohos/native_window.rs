//! RAII wrapper around `OHNativeWindow*` implementing `raw-window-handle` 0.6.

use core::ffi::c_void;
use core::ptr::NonNull;
use std::sync::Arc;

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, OhosDisplayHandle,
    OhosNdkWindowHandle, RawDisplayHandle, RawWindowHandle, WindowHandle,
};

use super::ffi;

/// Reference-counted handle to an `OHNativeWindow*`.
///
/// Calls `OH_NativeWindow_NativeObjectReference` on construction and
/// `OH_NativeWindow_NativeObjectUnreference` on `Drop`, keeping the native
/// window object alive across the render thread until `wgpu::Surface` is dropped.
pub struct OhosWindowHandle {
    ptr: NonNull<c_void>,
}

// SAFETY: `OHNativeWindow` is a kernel/IPC-backed ref-counted graphics surface handle
// whose reference count is explicitly retained via `NativeObjectReference`/`Unreference`.
// Actual EGL/GLES surface operations happen strictly on the dedicated render thread.
#[allow(unsafe_code)]
unsafe impl Send for OhosWindowHandle {}
#[allow(unsafe_code)]
unsafe impl Sync for OhosWindowHandle {}

impl OhosWindowHandle {
    /// Retains `raw_window` and wraps it in an `Arc<OhosWindowHandle>`.
    ///
    /// Returns `None` if `raw_window` is null.
    #[allow(unsafe_code)]
    pub fn retain(raw_window: *mut c_void) -> Option<Arc<Self>> {
        let ptr = NonNull::new(raw_window)?;
        // SAFETY: `raw_window` is non-null and supplied by `OH_NativeXComponent`'s
        // `OnSurfaceCreated` callback; incrementing its refcount pairs 1:1 with `Drop`.
        let rc = unsafe { ffi::OH_NativeWindow_NativeObjectReference(ptr.as_ptr()) };
        if rc != 0 {
            return None;
        }
        Some(Arc::new(Self { ptr }))
    }
}

impl Drop for OhosWindowHandle {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: Pairs 1:1 with the successful `OH_NativeWindow_NativeObjectReference`
        // in `OhosWindowHandle::retain`.
        unsafe {
            let _ = ffi::OH_NativeWindow_NativeObjectUnreference(self.ptr.as_ptr());
        }
    }
}

impl HasWindowHandle for OhosWindowHandle {
    #[allow(unsafe_code)]
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let handle = OhosNdkWindowHandle::new(self.ptr);
        // SAFETY: `self.ptr` remains valid and ref-counted for at least the lifetime of `&self`.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::OhosNdk(handle)) })
    }
}

impl HasDisplayHandle for OhosWindowHandle {
    #[allow(unsafe_code)]
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let handle = OhosDisplayHandle::new();
        // SAFETY: `OhosDisplayHandle` is an empty marker handle with no borrowed pointer.
        Ok(unsafe { DisplayHandle::borrow_raw(RawDisplayHandle::Ohos(handle)) })
    }
}
