//! HarmonyOS NEXT native bridge (`NAPI` + `OH_NativeXComponent` + `OH_NativeVSync`
//! + `librawfile.z.so` + `GLES` + `OHAudio`).
//!
//! Confines all OHOS-specific `unsafe` FFI code to this module tree while keeping
//! `wolf-shell` at `#![deny(unsafe_code)]` and `wolf-render`/`wolf-audio`/`wolf-save`
//! at `#![forbid(unsafe_code)]`.

mod audio;
mod ffi;
mod lifecycle;
mod log;
mod native_window;
mod staging;
mod vsync;

use core::ffi::{c_char, c_void};
use core::ptr;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

use crate::mobile_touch::MobileTouchPhase;

use lifecycle::{runtime, SafeAreaPixels};
use native_window::OhosWindowHandle;
use staging::NativeResMgr;

const MAX_NAPI_STRING_BYTES: usize = 64 * 1024;

pub(crate) fn on_target_fps_changed(fps: u32) {
    runtime().set_target_fps(fps);
}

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

fn touch_phase_from_ndk(raw: i32) -> Option<MobileTouchPhase> {
    match raw {
        ffi::OH_NATIVEXCOMPONENT_DOWN => Some(MobileTouchPhase::Started),
        ffi::OH_NATIVEXCOMPONENT_MOVE => Some(MobileTouchPhase::Moved),
        ffi::OH_NATIVEXCOMPONENT_UP => Some(MobileTouchPhase::Ended),
        ffi::OH_NATIVEXCOMPONENT_CANCEL => Some(MobileTouchPhase::Cancelled),
        _ => None,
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
        if event.numPoints > 0 {
            let count =
                (event.numPoints as usize).min(ffi::OH_NATIVE_XCOMPONENT_MAX_TOUCH_POINTS_NUMBER);
            let mut matched_primary = false;
            for tp in &event.touchPoints[..count] {
                if tp.id == event.id {
                    matched_primary = true;
                    if let Some(phase) = touch_phase_from_ndk(event.type_) {
                        runtime().on_touch_event(phase, u64::from(tp.id as u32), tp.x, tp.y);
                    }
                } else if tp.type_ == ffi::OH_NATIVEXCOMPONENT_MOVE {
                    // Only emit continuous motion for secondary contacts; never re-emit Started/Ended.
                    runtime().on_touch_event(
                        MobileTouchPhase::Moved,
                        u64::from(tp.id as u32),
                        tp.x,
                        tp.y,
                    );
                }
            }
            if !matched_primary {
                if let Some(phase) = touch_phase_from_ndk(event.type_) {
                    runtime().on_touch_event(phase, u64::from(event.id as u32), event.x, event.y);
                }
            }
        } else if let Some(phase) = touch_phase_from_ndk(event.type_) {
            runtime().on_touch_event(phase, u64::from(event.id as u32), event.x, event.y);
        }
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
unsafe fn create_napi_string(env: ffi::napi_env, value: &str) -> ffi::napi_value {
    let mut out: ffi::napi_value = ptr::null_mut();
    // SAFETY: `env` is valid and `value` points to valid UTF-8 for the synchronous call.
    let status = unsafe {
        ffi::napi_create_string_utf8(env, value.as_ptr().cast::<c_char>(), value.len(), &mut out)
    };
    if status == ffi::NAPI_OK {
        out
    } else {
        // SAFETY: Fallback executed synchronously on the ArkTS JS thread.
        unsafe { napi_undefined(env) }
    }
}

#[allow(unsafe_code)]
unsafe fn read_napi_string(env: ffi::napi_env, value: ffi::napi_value) -> Option<String> {
    let mut len: usize = 0;
    // SAFETY: Passing null/0 queries the required UTF-8 byte length per Node-API spec.
    if unsafe { ffi::napi_get_value_string_utf8(env, value, ptr::null_mut(), 0, &mut len) }
        != ffi::NAPI_OK
        || len > MAX_NAPI_STRING_BYTES
    {
        return None;
    }
    let mut buf = vec![0u8; len + 1];
    let mut written: usize = 0;
    // SAFETY: `buf` is writable for `buf.len()` bytes (including the NUL terminator).
    if unsafe {
        ffi::napi_get_value_string_utf8(
            env,
            value,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
            &mut written,
        )
    } != ffi::NAPI_OK
    {
        return None;
    }
    buf.truncate(written.min(len));
    String::from_utf8(buf).ok()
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
        if !vals.iter().all(|v| v.is_finite()) {
            log::warn("setSafeAreaInsets rejected non-finite value");
            return;
        }
        runtime().set_safe_area(
            SafeAreaPixels {
                left: vals[0] as f32,
                top: vals[1] as f32,
                right: vals[2] as f32,
                bottom: vals[3] as f32,
                dpi: vals[4] as f32,
            }
            .sanitized(),
        );
    }));
    // SAFETY: Called synchronously on the ArkTS JS thread.
    unsafe { napi_undefined(env) }
}

#[allow(unsafe_code)]
unsafe extern "C" fn napi_start_staging_and_game(
    env: ffi::napi_env,
    info: ffi::napi_callback_info,
) -> ffi::napi_value {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut argc: usize = 3;
        let mut argv: [ffi::napi_value; 3] = [ptr::null_mut(); 3];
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
            || argc < 3
        {
            log::error("startStagingAndGame requires (resMgr, filesDir, cacheDir)");
            return;
        }
        // SAFETY: `argv[0..3]` are live for the duration of this synchronous NAPI call.
        let Some(res_mgr) = (unsafe { NativeResMgr::from_napi(env, argv[0]) }) else {
            log::error("OH_ResourceManager_InitNativeResourceManager failed");
            return;
        };
        let Some(files_dir) = (unsafe { read_napi_string(env, argv[1]) }) else {
            log::error("startStagingAndGame: invalid filesDir string");
            return;
        };
        let Some(cache_dir) = (unsafe { read_napi_string(env, argv[2]) }) else {
            log::error("startStagingAndGame: invalid cacheDir string");
            return;
        };
        runtime().start_staging_and_game(
            res_mgr,
            PathBuf::from(files_dir),
            PathBuf::from(cache_dir),
        );
    }));
    // SAFETY: Called synchronously on the ArkTS JS thread.
    unsafe { napi_undefined(env) }
}

#[allow(unsafe_code)]
unsafe extern "C" fn napi_poll_picker_request(
    env: ffi::napi_env,
    _info: ffi::napi_callback_info,
) -> ffi::napi_value {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let req = runtime().poll_picker_request();
        // SAFETY: Executed synchronously on the ArkTS JS thread.
        unsafe { create_napi_string(env, &req) }
    }));
    match result {
        Ok(v) => v,
        // SAFETY: Fallback executed synchronously on the ArkTS JS thread.
        Err(_) => unsafe { napi_undefined(env) },
    }
}

#[allow(unsafe_code)]
unsafe extern "C" fn napi_deliver_picker_result(
    env: ffi::napi_env,
    info: ffi::napi_callback_info,
) -> ffi::napi_value {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut argc: usize = 3;
        let mut argv: [ffi::napi_value; 3] = [ptr::null_mut(); 3];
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
            || argc < 3
        {
            return;
        }
        let mut req_id_f64: f64 = 0.0;
        // SAFETY: `argv[0]` is valid since `argc >= 3`.
        if unsafe { ffi::napi_get_value_double(env, argv[0], &mut req_id_f64) } != ffi::NAPI_OK {
            return;
        }
        // SAFETY: `argv[1]` is valid since `argc >= 3`.
        let Some(path) = (unsafe { read_napi_string(env, argv[1]) }) else {
            return;
        };
        let mut status: i32 = 0;
        // SAFETY: `argv[2]` is valid since `argc >= 3`.
        if unsafe { ffi::napi_get_value_int32(env, argv[2], &mut status) } != ffi::NAPI_OK {
            return;
        }
        if req_id_f64.is_finite() && req_id_f64 >= 0.0 {
            runtime().deliver_picker_result(req_id_f64 as u64, path, status);
        }
    }));
    // SAFETY: Called synchronously on the ArkTS JS thread.
    unsafe { napi_undefined(env) }
}

#[allow(unsafe_code)]
unsafe extern "C" fn napi_notify_memory_level(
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
        let mut level: i32 = 0;
        // SAFETY: `argv[0]` was populated by `napi_get_cb_info` since `argc >= 1`.
        if unsafe { ffi::napi_get_value_int32(env, argv[0], &mut level) } == ffi::NAPI_OK {
            runtime().on_memory_level(level);
        }
    }));
    // SAFETY: Called synchronously on the ArkTS JS thread.
    unsafe { napi_undefined(env) }
}

#[allow(unsafe_code)]
unsafe extern "C" fn napi_notify_back_pressed(
    env: ffi::napi_env,
    _info: ffi::napi_callback_info,
) -> ffi::napi_value {
    let consumed = catch_unwind(AssertUnwindSafe(|| runtime().on_back_pressed())).unwrap_or(false);
    let mut out: ffi::napi_value = ptr::null_mut();
    // SAFETY: `env` is a valid NAPI environment inside a synchronous ArkTS callback.
    if unsafe { ffi::napi_get_boolean(env, consumed, &mut out) } == ffi::NAPI_OK {
        out
    } else {
        // SAFETY: Fallback executed synchronously on the ArkTS JS thread.
        unsafe { napi_undefined(env) }
    }
}

#[allow(unsafe_code)]
unsafe extern "C" fn napi_get_status_json(
    env: ffi::napi_env,
    _info: ffi::napi_callback_info,
) -> ffi::napi_value {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let json = runtime().status_json();
        // SAFETY: Executed synchronously on the ArkTS JS thread.
        unsafe { create_napi_string(env, &json) }
    }));
    match result {
        Ok(v) => v,
        // SAFETY: Fallback executed synchronously on the ArkTS JS thread.
        Err(_) => unsafe { napi_undefined(env) },
    }
}

fn prop_desc(
    name: &'static core::ffi::CStr,
    method: ffi::napi_callback,
) -> ffi::napi_property_descriptor {
    ffi::napi_property_descriptor {
        utf8name: name.as_ptr(),
        name: ptr::null_mut(),
        method,
        getter: None,
        setter: None,
        value: ptr::null_mut(),
        attributes: ffi::NAPI_DEFAULT,
        data: ptr::null_mut(),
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
            prop_desc(c"setLifecycleState", Some(napi_set_lifecycle_state)),
            prop_desc(c"setSafeAreaInsets", Some(napi_set_safe_area_insets)),
            prop_desc(c"startStagingAndGame", Some(napi_start_staging_and_game)),
            prop_desc(c"pollPickerRequest", Some(napi_poll_picker_request)),
            prop_desc(c"deliverPickerResult", Some(napi_deliver_picker_result)),
            prop_desc(c"notifyMemoryLevel", Some(napi_notify_memory_level)),
            prop_desc(c"notifyBackPressed", Some(napi_notify_back_pressed)),
            prop_desc(c"getStatusJson", Some(napi_get_status_json)),
            prop_desc(c"getDiagnosticsJson", Some(napi_get_status_json)),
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
