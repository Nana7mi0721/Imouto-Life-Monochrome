//! HarmonyOS NEXT Phase 2 native bridge (`NAPI` + `OH_NativeXComponent` + `GLES` + `OHAudio`).
//!
//! Confines all OHOS-specific `unsafe` FFI code to this module tree while keeping
//! `wolf-shell` at `#![deny(unsafe_code)]` and `wolf-render`/`wolf-audio`/`wolf-save`
//! at `#![forbid(unsafe_code)]`.

mod audio;
mod diag_frame;
mod ffi;
mod lifecycle;
mod log;
mod native_window;

use core::ffi::{c_char, c_void};
use core::ptr;
use std::ffi::CString;
use std::panic::{catch_unwind, AssertUnwindSafe};

use diag_frame::SafeAreaPixels;
use lifecycle::runtime;
use native_window::OhosWindowHandle;

static mut XCOMPONENT_CALLBACK: ffi::OH_NativeXComponent_Callback =
    ffi::OH_NativeXComponent_Callback {
        OnSurfaceCreated: Some(on_surface_created),
        OnSurfaceChanged: Some(on_surface_changed),
        OnSurfaceDestroyed: Some(on_surface_destroyed),
        DispatchTouchEvent: Some(on_dispatch_touch_event),
    };

static mut WOLF_NAPI_MODULE: ffi::napi_module = ffi::napi_module {
    nm_version: ffi::NAPI_MODULE_VERSION,
    nm_flags: 0,
    nm_filename: ptr::null(),
    nm_register_func: Some(init_module),
    nm_modname: c"wolf_shell".as_ptr(),
    nm_priv: ptr::null_mut(),
    reserved: [ptr::null_mut(); 4],
};

#[used]
#[allow(unsafe_code)]
#[link_section = ".init_array"]
static REGISTER_MODULE: extern "C" fn() = register_wolf_shell_module;

#[allow(unsafe_code)]
extern "C" fn register_wolf_shell_module() {
    // SAFETY: Runs once during `dlopen("libwolf_shell.so")` via `.init_array`,
    // matching the C `NAPI_MODULE` constructor contract.
    unsafe {
        ffi::napi_module_register(ptr::addr_of_mut!(WOLF_NAPI_MODULE));
    }
}

#[allow(unsafe_code)]
unsafe extern "C" fn on_surface_created(
    component: *mut ffi::OH_NativeXComponent,
    window: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if component.is_null() || window.is_null() {
            log::warn("OnSurfaceCreated received null component or window");
            return;
        }
        let mut width: u64 = 0;
        let mut height: u64 = 0;
        // SAFETY: `component` and `window` are live for the duration of the callback.
        let rc = unsafe {
            ffi::OH_NativeXComponent_GetXComponentSize(component, window, &mut width, &mut height)
        };
        if rc != ffi::OH_NATIVEXCOMPONENT_RESULT_SUCCESS {
            log::error(&format!("GetXComponentSize failed in SurfaceCreated: {rc}"));
            return;
        }
        let Some(handle) = OhosWindowHandle::retain(window) else {
            log::error("OH_NativeWindow_NativeObjectReference failed");
            return;
        };
        let w = width.min(u32::MAX as u64) as u32;
        let h = height.min(u32::MAX as u64) as u32;
        runtime().on_surface_created(handle, w, h);
    }));
}

#[allow(unsafe_code)]
unsafe extern "C" fn on_surface_changed(
    component: *mut ffi::OH_NativeXComponent,
    window: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if component.is_null() || window.is_null() {
            return;
        }
        let mut width: u64 = 0;
        let mut height: u64 = 0;
        // SAFETY: `component` and `window` are live for the duration of the callback.
        let rc = unsafe {
            ffi::OH_NativeXComponent_GetXComponentSize(component, window, &mut width, &mut height)
        };
        if rc == ffi::OH_NATIVEXCOMPONENT_RESULT_SUCCESS {
            runtime().on_surface_changed(
                width.min(u32::MAX as u64) as u32,
                height.min(u32::MAX as u64) as u32,
            );
        }
    }));
}

#[allow(unsafe_code)]
unsafe extern "C" fn on_surface_destroyed(
    _component: *mut ffi::OH_NativeXComponent,
    _window: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // Must block until the render thread has detached `wgpu::Surface` and dropped
        // its `OhosWindowHandle` reference.
        runtime().on_surface_destroyed_sync();
    }));
}

#[allow(unsafe_code)]
unsafe extern "C" fn on_dispatch_touch_event(
    component: *mut ffi::OH_NativeXComponent,
    window: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if component.is_null() || window.is_null() {
            return;
        }
        // SAFETY: `OH_NativeXComponent_TouchEvent` is a plain `#[repr(C)]` struct of scalars.
        let mut event: ffi::OH_NativeXComponent_TouchEvent = unsafe { core::mem::zeroed() };
        // SAFETY: `component`, `window`, and `&mut event` are valid for the synchronous call.
        let rc = unsafe { ffi::OH_NativeXComponent_GetTouchEvent(component, window, &mut event) };
        if rc != ffi::OH_NATIVEXCOMPONENT_RESULT_SUCCESS {
            return;
        }
        let (down, active) = match event.type_ {
            ffi::OH_NATIVEXCOMPONENT_DOWN | ffi::OH_NATIVEXCOMPONENT_MOVE => (true, true),
            ffi::OH_NATIVEXCOMPONENT_UP | ffi::OH_NATIVEXCOMPONENT_CANCEL => (false, false),
            _ => return,
        };
        runtime().on_touch(down, active, event.id, event.x, event.y);
    }));
}

#[allow(unsafe_code)]
unsafe fn napi_undefined(env: ffi::napi_env) -> ffi::napi_value {
    let mut out: ffi::napi_value = ptr::null_mut();
    // SAFETY: `env` is a valid NAPI environment inside a synchronous ArkTS callback.
    let _ = unsafe { ffi::napi_get_undefined(env, &mut out) };
    out
}

#[allow(unsafe_code)]
unsafe extern "C" fn napi_set_lifecycle_state(
    env: ffi::napi_env,
    info: ffi::napi_callback_info,
) -> ffi::napi_value {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut argc: usize = 1;
        let mut argv: [ffi::napi_value; 1] = [ptr::null_mut()];
        // SAFETY: `env`, `info`, and stack buffers match `napi_get_cb_info` contract.
        if unsafe {
            ffi::napi_get_cb_info(
                env,
                info,
                &mut argc,
                argv.as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } != ffi::NAPI_OK
            || argc < 1
        {
            return;
        }
        let mut active = false;
        // SAFETY: `argv[0]` was populated by `napi_get_cb_info` since `argc >= 1`.
        if unsafe { ffi::napi_get_value_bool(env, argv[0], &mut active) } == ffi::NAPI_OK {
            runtime().set_foreground(active);
        }
    }));
    // SAFETY: Called synchronously on the ArkTS JS thread.
    unsafe { napi_undefined(env) }
}

#[allow(unsafe_code)]
unsafe extern "C" fn napi_set_safe_area_insets(
    env: ffi::napi_env,
    info: ffi::napi_callback_info,
) -> ffi::napi_value {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut argc: usize = 5;
        let mut argv: [ffi::napi_value; 5] = [ptr::null_mut(); 5];
        // SAFETY: `env`, `info`, and stack buffers match `napi_get_cb_info` contract.
        if unsafe {
            ffi::napi_get_cb_info(
                env,
                info,
                &mut argc,
                argv.as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } != ffi::NAPI_OK
            || argc < 5
        {
            return;
        }
        let mut vals = [0.0_f64; 5];
        for i in 0..5 {
            // SAFETY: `argv[i]` is valid since `argc >= 5`.
            if unsafe { ffi::napi_get_value_double(env, argv[i], &mut vals[i]) } != ffi::NAPI_OK {
                return;
            }
        }
        runtime().set_safe_area(SafeAreaPixels {
            left: vals[0].max(0.0) as f32,
            top: vals[1].max(0.0) as f32,
            right: vals[2].max(0.0) as f32,
            bottom: vals[3].max(0.0) as f32,
            dpi: vals[4].max(0.0) as f32,
        });
    }));
    // SAFETY: Called synchronously on the ArkTS JS thread.
    unsafe { napi_undefined(env) }
}

#[allow(unsafe_code)]
unsafe extern "C" fn napi_set_test_tone_enabled(
    env: ffi::napi_env,
    info: ffi::napi_callback_info,
) -> ffi::napi_value {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut argc: usize = 1;
        let mut argv: [ffi::napi_value; 1] = [ptr::null_mut()];
        // SAFETY: `env`, `info`, and stack buffers match `napi_get_cb_info` contract.
        if unsafe {
            ffi::napi_get_cb_info(
                env,
                info,
                &mut argc,
                argv.as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } != ffi::NAPI_OK
            || argc < 1
        {
            return;
        }
        let mut enabled = false;
        // SAFETY: `argv[0]` was populated by `napi_get_cb_info` since `argc >= 1`.
        if unsafe { ffi::napi_get_value_bool(env, argv[0], &mut enabled) } == ffi::NAPI_OK {
            runtime().set_test_tone(enabled);
        }
    }));
    // SAFETY: Called synchronously on the ArkTS JS thread.
    unsafe { napi_undefined(env) }
}

#[allow(unsafe_code)]
unsafe extern "C" fn napi_get_diagnostics_json(
    env: ffi::napi_env,
    _info: ffi::napi_callback_info,
) -> ffi::napi_value {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let json = runtime().diagnostics_json();
        let cstr = CString::new(json).unwrap_or_else(|_| CString::new("{}").unwrap());
        let bytes = cstr.as_bytes();
        let mut out: ffi::napi_value = ptr::null_mut();
        // SAFETY: `env` is valid and `bytes` points to valid UTF-8 for the synchronous call.
        let status = unsafe {
            ffi::napi_create_string_utf8(
                env,
                bytes.as_ptr().cast::<c_char>(),
                bytes.len(),
                &mut out,
            )
        };
        if status == ffi::NAPI_OK {
            out
        } else {
            unsafe { napi_undefined(env) }
        }
    }));
    match result {
        Ok(v) => v,
        // SAFETY: Fallback executed synchronously on the ArkTS JS thread.
        Err(_) => unsafe { napi_undefined(env) },
    }
}

#[allow(unsafe_code)]
unsafe extern "C" fn init_module(env: ffi::napi_env, exports: ffi::napi_value) -> ffi::napi_value {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if env.is_null() || exports.is_null() {
            return;
        }
        log::info("wolf_shell NAPI init_module");

        let props = [
            ffi::napi_property_descriptor {
                utf8name: c"setLifecycleState".as_ptr(),
                name: ptr::null_mut(),
                method: Some(napi_set_lifecycle_state),
                getter: None,
                setter: None,
                value: ptr::null_mut(),
                attributes: ffi::NAPI_DEFAULT,
                data: ptr::null_mut(),
            },
            ffi::napi_property_descriptor {
                utf8name: c"setSafeAreaInsets".as_ptr(),
                name: ptr::null_mut(),
                method: Some(napi_set_safe_area_insets),
                getter: None,
                setter: None,
                value: ptr::null_mut(),
                attributes: ffi::NAPI_DEFAULT,
                data: ptr::null_mut(),
            },
            ffi::napi_property_descriptor {
                utf8name: c"setTestToneEnabled".as_ptr(),
                name: ptr::null_mut(),
                method: Some(napi_set_test_tone_enabled),
                getter: None,
                setter: None,
                value: ptr::null_mut(),
                attributes: ffi::NAPI_DEFAULT,
                data: ptr::null_mut(),
            },
            ffi::napi_property_descriptor {
                utf8name: c"getDiagnosticsJson".as_ptr(),
                name: ptr::null_mut(),
                method: Some(napi_get_diagnostics_json),
                getter: None,
                setter: None,
                value: ptr::null_mut(),
                attributes: ffi::NAPI_DEFAULT,
                data: ptr::null_mut(),
            },
        ];
        // SAFETY: `env`, `exports`, and `props` are valid for the duration of module init.
        let status =
            unsafe { ffi::napi_define_properties(env, exports, props.len(), props.as_ptr()) };
        if status != ffi::NAPI_OK {
            log::warn(&format!("napi_define_properties failed: {status}"));
        }

        // Register XComponent callbacks when loaded via `XComponent({ libraryname: 'wolf_shell' })`.
        let mut export_instance: ffi::napi_value = ptr::null_mut();
        // SAFETY: `OH_NATIVE_XCOMPONENT_OBJ` is NUL-terminated; `exports` is a valid JS object.
        if unsafe {
            ffi::napi_get_named_property(
                env,
                exports,
                ffi::OH_NATIVE_XCOMPONENT_OBJ.as_ptr().cast(),
                &mut export_instance,
            )
        } == ffi::NAPI_OK
            && !export_instance.is_null()
        {
            let mut native_xc: *mut c_void = ptr::null_mut();
            // SAFETY: Unwraps the ArkUI-owned `OH_NativeXComponent*` handle attached to `exports`.
            if unsafe { ffi::napi_unwrap(env, export_instance, &mut native_xc) } == ffi::NAPI_OK
                && !native_xc.is_null()
            {
                // SAFETY: `native_xc` is an `OH_NativeXComponent*` and `XCOMPONENT_CALLBACK`
                // has `'static` lifetime.
                let rc = unsafe {
                    ffi::OH_NativeXComponent_RegisterCallback(
                        native_xc.cast(),
                        ptr::addr_of_mut!(XCOMPONENT_CALLBACK),
                    )
                };
                if rc == ffi::OH_NATIVEXCOMPONENT_RESULT_SUCCESS {
                    log::info("OH_NativeXComponent_RegisterCallback succeeded");
                } else {
                    log::error(&format!(
                        "OH_NativeXComponent_RegisterCallback failed: {rc}"
                    ));
                }
            }
        }
    }));
    exports
}
