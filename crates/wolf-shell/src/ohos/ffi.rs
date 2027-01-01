//! Minimal raw `extern "C"` FFI bindings for HarmonyOS NEXT (API 26) system libraries:
//! `libace_napi.z.so`, `libace_ndk.z.so`, `libnative_window.so`, `libnative_vsync.so`,
//! `librawfile.z.so`, `libohaudio.so`, and `libhilog_ndk.z.so`.
//!
//! All struct layouts, enum discriminants, and function signatures match the headers
//! under `<sdk>/native/sysroot/usr/include/`.

#![allow(non_camel_case_types, non_snake_case, dead_code)]

use core::ffi::{c_char, c_double, c_int, c_uint, c_void};

// ---------------------------------------------------------------------------
// HiLog (`libhilog_ndk.z.so`)
// ---------------------------------------------------------------------------

pub const LOG_APP: c_int = 0;
pub const LOG_INFO: c_int = 4;
pub const LOG_WARN: c_int = 5;
pub const LOG_ERROR: c_int = 6;

#[link(name = "hilog_ndk.z")]
extern "C" {
    pub fn OH_LOG_PrintMsg(
        log_type: c_int,
        level: c_int,
        domain: c_uint,
        tag: *const c_char,
        message: *const c_char,
    ) -> c_int;
}

// ---------------------------------------------------------------------------
// Node-API (`libace_napi.z.so`)
// ---------------------------------------------------------------------------

pub type napi_env = *mut c_void;
pub type napi_value = *mut c_void;
pub type napi_callback_info = *mut c_void;
pub type napi_status = c_int;
pub type napi_property_attributes = c_int;

pub const NAPI_OK: napi_status = 0;
pub const NAPI_DEFAULT: napi_property_attributes = 0;
pub const NAPI_MODULE_VERSION: c_int = 1;

pub type napi_callback =
    Option<unsafe extern "C" fn(env: napi_env, info: napi_callback_info) -> napi_value>;
pub type napi_addon_register_func =
    Option<unsafe extern "C" fn(env: napi_env, exports: napi_value) -> napi_value>;

#[repr(C)]
pub struct napi_module {
    pub nm_version: c_int,
    pub nm_flags: c_uint,
    pub nm_filename: *const c_char,
    pub nm_register_func: napi_addon_register_func,
    pub nm_modname: *const c_char,
    pub nm_priv: *mut c_void,
    pub reserved: [*mut c_void; 4],
}

// SAFETY: `napi_module` is only stored in a `static mut` registered once from
// `.init_array` during `dlopen`, matching the C `NAPI_MODULE` macro contract.
#[allow(unsafe_code)]
unsafe impl Sync for napi_module {}

#[repr(C)]
pub struct napi_property_descriptor {
    pub utf8name: *const c_char,
    pub name: napi_value,
    pub method: napi_callback,
    pub getter: napi_callback,
    pub setter: napi_callback,
    pub value: napi_value,
    pub attributes: napi_property_attributes,
    pub data: *mut c_void,
}

#[link(name = "ace_napi.z")]
extern "C" {
    pub fn napi_module_register(mod_ptr: *mut napi_module);
    pub fn napi_get_named_property(
        env: napi_env,
        object: napi_value,
        utf8name: *const c_char,
        result: *mut napi_value,
    ) -> napi_status;
    pub fn napi_unwrap(
        env: napi_env,
        js_object: napi_value,
        result: *mut *mut c_void,
    ) -> napi_status;
    pub fn napi_define_properties(
        env: napi_env,
        object: napi_value,
        property_count: usize,
        properties: *const napi_property_descriptor,
    ) -> napi_status;
    pub fn napi_get_cb_info(
        env: napi_env,
        cbinfo: napi_callback_info,
        argc: *mut usize,
        argv: *mut napi_value,
        this_arg: *mut napi_value,
        data: *mut *mut c_void,
    ) -> napi_status;
    pub fn napi_get_value_bool(env: napi_env, value: napi_value, result: *mut bool) -> napi_status;
    pub fn napi_get_boolean(env: napi_env, value: bool, result: *mut napi_value) -> napi_status;
    pub fn napi_get_value_int32(env: napi_env, value: napi_value, result: *mut i32) -> napi_status;
    pub fn napi_get_value_uint32(env: napi_env, value: napi_value, result: *mut u32)
        -> napi_status;
    pub fn napi_get_value_double(
        env: napi_env,
        value: napi_value,
        result: *mut c_double,
    ) -> napi_status;
    pub fn napi_get_value_string_utf8(
        env: napi_env,
        value: napi_value,
        buf: *mut c_char,
        bufsize: usize,
        result: *mut usize,
    ) -> napi_status;
    pub fn napi_create_string_utf8(
        env: napi_env,
        str_ptr: *const c_char,
        length: usize,
        result: *mut napi_value,
    ) -> napi_status;
    pub fn napi_get_undefined(env: napi_env, result: *mut napi_value) -> napi_status;
}

// ---------------------------------------------------------------------------
// NativeXComponent (`libace_ndk.z.so`)
// ---------------------------------------------------------------------------

pub const OH_NATIVE_XCOMPONENT_OBJ: &[u8] = b"__NATIVE_XCOMPONENT_OBJ__\0";
pub const OH_NATIVE_XCOMPONENT_MAX_TOUCH_POINTS_NUMBER: usize = 10;
pub const OH_NATIVEXCOMPONENT_RESULT_SUCCESS: i32 = 0;

pub const OH_NATIVEXCOMPONENT_DOWN: i32 = 0;
pub const OH_NATIVEXCOMPONENT_UP: i32 = 1;
pub const OH_NATIVEXCOMPONENT_MOVE: i32 = 2;
pub const OH_NATIVEXCOMPONENT_CANCEL: i32 = 3;

#[repr(C)]
pub struct OH_NativeXComponent {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OH_NativeXComponent_TouchPoint {
    pub id: i32,
    pub screenX: f32,
    pub screenY: f32,
    pub x: f32,
    pub y: f32,
    pub type_: i32,
    pub size: c_double,
    pub force: f32,
    pub timeStamp: i64,
    pub isPressed: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OH_NativeXComponent_TouchEvent {
    pub id: i32,
    pub screenX: f32,
    pub screenY: f32,
    pub x: f32,
    pub y: f32,
    pub type_: i32,
    pub size: c_double,
    pub force: f32,
    pub deviceId: i64,
    pub timeStamp: i64,
    pub touchPoints: [OH_NativeXComponent_TouchPoint; OH_NATIVE_XCOMPONENT_MAX_TOUCH_POINTS_NUMBER],
    pub numPoints: u32,
}

#[repr(C)]
pub struct OH_NativeXComponent_Callback {
    pub OnSurfaceCreated:
        Option<unsafe extern "C" fn(component: *mut OH_NativeXComponent, window: *mut c_void)>,
    pub OnSurfaceChanged:
        Option<unsafe extern "C" fn(component: *mut OH_NativeXComponent, window: *mut c_void)>,
    pub OnSurfaceDestroyed:
        Option<unsafe extern "C" fn(component: *mut OH_NativeXComponent, window: *mut c_void)>,
    pub DispatchTouchEvent:
        Option<unsafe extern "C" fn(component: *mut OH_NativeXComponent, window: *mut c_void)>,
}

// SAFETY: Registered once into `OH_NativeXComponent_RegisterCallback` with a static callback table.
#[allow(unsafe_code)]
unsafe impl Sync for OH_NativeXComponent_Callback {}

#[link(name = "ace_ndk.z")]
extern "C" {
    pub fn OH_NativeXComponent_RegisterCallback(
        component: *mut OH_NativeXComponent,
        callback: *mut OH_NativeXComponent_Callback,
    ) -> i32;
    pub fn OH_NativeXComponent_GetXComponentSize(
        component: *mut OH_NativeXComponent,
        window: *const c_void,
        width: *mut u64,
        height: *mut u64,
    ) -> i32;
    pub fn OH_NativeXComponent_GetTouchEvent(
        component: *mut OH_NativeXComponent,
        window: *const c_void,
        touch_event: *mut OH_NativeXComponent_TouchEvent,
    ) -> i32;
}

// ---------------------------------------------------------------------------
// NativeWindow (`libnative_window.so`)
// ---------------------------------------------------------------------------

#[link(name = "native_window")]
extern "C" {
    pub fn OH_NativeWindow_NativeObjectReference(obj: *mut c_void) -> i32;
    pub fn OH_NativeWindow_NativeObjectUnreference(obj: *mut c_void) -> i32;
}

// ---------------------------------------------------------------------------
// NativeVSync (`libnative_vsync.so`)
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct OH_NativeVSync {
    _private: [u8; 0],
}

pub type OH_NativeVSync_FrameCallback =
    Option<unsafe extern "C" fn(timestamp: i64, data: *mut c_void)>;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OH_NativeVSync_ExpectedRateRange {
    pub min: i32,
    pub max: i32,
    pub expected: i32,
}

#[link(name = "native_vsync")]
extern "C" {
    pub fn OH_NativeVSync_Create(name: *const c_char, length: c_uint) -> *mut OH_NativeVSync;
    pub fn OH_NativeVSync_Destroy(native_vsync: *mut OH_NativeVSync);
    pub fn OH_NativeVSync_RequestFrame(
        native_vsync: *mut OH_NativeVSync,
        callback: OH_NativeVSync_FrameCallback,
        data: *mut c_void,
    ) -> c_int;
    /// `@since 10` (compatible with API 20 baseline).
    pub fn OH_NativeVSync_GetPeriod(native_vsync: *mut OH_NativeVSync, period: *mut i64) -> c_int;
    /// `@since 20` (matches `compatibleSdkVersion: 6.0.0(20)`).
    pub fn OH_NativeVSync_SetExpectedFrameRateRange(
        native_vsync: *mut OH_NativeVSync,
        range: *mut OH_NativeVSync_ExpectedRateRange,
    ) -> c_int;
}

// ---------------------------------------------------------------------------
// RawFile (`librawfile.z.so`)
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct NativeResourceManager {
    _private: [u8; 0],
}

#[repr(C)]
pub struct RawFile64 {
    _private: [u8; 0],
}

#[link(name = "rawfile.z")]
extern "C" {
    pub fn OH_ResourceManager_InitNativeResourceManager(
        env: napi_env,
        js_res_mgr: napi_value,
    ) -> *mut NativeResourceManager;
    pub fn OH_ResourceManager_ReleaseNativeResourceManager(res_mgr: *mut NativeResourceManager);
    pub fn OH_ResourceManager_OpenRawFile64(
        mgr: *const NativeResourceManager,
        file_name: *const c_char,
    ) -> *mut RawFile64;
    pub fn OH_ResourceManager_ReadRawFile64(
        raw_file: *const RawFile64,
        buf: *mut c_void,
        length: i64,
    ) -> i64;
    pub fn OH_ResourceManager_GetRawFileSize64(raw_file: *mut RawFile64) -> i64;
    pub fn OH_ResourceManager_CloseRawFile64(raw_file: *mut RawFile64);
}

// ---------------------------------------------------------------------------
// OHAudio (`libohaudio.so`)
// ---------------------------------------------------------------------------

pub type OH_AudioStream_Result = i32;
pub type OH_AudioStream_Type = i32;
pub type OH_AudioStream_SampleFormat = i32;
pub type OH_AudioStream_EncodingType = i32;
pub type OH_AudioStream_LatencyMode = i32;
pub type OH_AudioStream_Usage = i32;
pub type OH_AudioData_Callback_Result = i32;
pub type OH_AudioInterrupt_ForceType = i32;
pub type OH_AudioInterrupt_Hint = i32;

pub const AUDIOSTREAM_SUCCESS: OH_AudioStream_Result = 0;
pub const AUDIOSTREAM_TYPE_RENDERER: OH_AudioStream_Type = 1;
pub const AUDIOSTREAM_SAMPLE_S16LE: OH_AudioStream_SampleFormat = 1;
pub const AUDIOSTREAM_SAMPLE_F32LE: OH_AudioStream_SampleFormat = 4;
pub const AUDIOSTREAM_ENCODING_TYPE_RAW: OH_AudioStream_EncodingType = 0;
pub const AUDIOSTREAM_LATENCY_MODE_NORMAL: OH_AudioStream_LatencyMode = 0;
pub const AUDIOSTREAM_USAGE_GAME: OH_AudioStream_Usage = 11;

pub const AUDIO_DATA_CALLBACK_RESULT_INVALID: OH_AudioData_Callback_Result = -1;
pub const AUDIO_DATA_CALLBACK_RESULT_VALID: OH_AudioData_Callback_Result = 0;

pub const AUDIOSTREAM_INTERRUPT_FORCE: OH_AudioInterrupt_ForceType = 0;
pub const AUDIOSTREAM_INTERRUPT_SHARE: OH_AudioInterrupt_ForceType = 1;

pub const AUDIOSTREAM_INTERRUPT_HINT_NONE: OH_AudioInterrupt_Hint = 0;
pub const AUDIOSTREAM_INTERRUPT_HINT_RESUME: OH_AudioInterrupt_Hint = 1;
pub const AUDIOSTREAM_INTERRUPT_HINT_PAUSE: OH_AudioInterrupt_Hint = 2;
pub const AUDIOSTREAM_INTERRUPT_HINT_STOP: OH_AudioInterrupt_Hint = 3;
pub const AUDIOSTREAM_INTERRUPT_HINT_DUCK: OH_AudioInterrupt_Hint = 4;
pub const AUDIOSTREAM_INTERRUPT_HINT_UNDUCK: OH_AudioInterrupt_Hint = 5;
pub const AUDIOSTREAM_INTERRUPT_HINT_MUTE: OH_AudioInterrupt_Hint = 6;
pub const AUDIOSTREAM_INTERRUPT_HINT_UNMUTE: OH_AudioInterrupt_Hint = 7;

#[repr(C)]
pub struct OH_AudioStreamBuilder {
    _private: [u8; 0],
}

#[repr(C)]
pub struct OH_AudioRenderer {
    _private: [u8; 0],
}

pub type OH_AudioRenderer_OnWriteDataCallback = Option<
    unsafe extern "C" fn(
        renderer: *mut OH_AudioRenderer,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        audio_data_size: i32,
    ) -> OH_AudioData_Callback_Result,
>;

pub type OH_AudioRenderer_OnInterruptCallback = Option<
    unsafe extern "C" fn(
        renderer: *mut OH_AudioRenderer,
        user_data: *mut c_void,
        force_type: OH_AudioInterrupt_ForceType,
        hint: OH_AudioInterrupt_Hint,
    ),
>;

pub type OH_AudioRenderer_OnErrorCallback = Option<
    unsafe extern "C" fn(
        renderer: *mut OH_AudioRenderer,
        user_data: *mut c_void,
        error: OH_AudioStream_Result,
    ),
>;

#[link(name = "ohaudio")]
extern "C" {
    pub fn OH_AudioStreamBuilder_Create(
        builder: *mut *mut OH_AudioStreamBuilder,
        stream_type: OH_AudioStream_Type,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioStreamBuilder_Destroy(
        builder: *mut OH_AudioStreamBuilder,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioStreamBuilder_SetSamplingRate(
        builder: *mut OH_AudioStreamBuilder,
        rate: i32,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioStreamBuilder_SetChannelCount(
        builder: *mut OH_AudioStreamBuilder,
        channel_count: i32,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioStreamBuilder_SetSampleFormat(
        builder: *mut OH_AudioStreamBuilder,
        format: OH_AudioStream_SampleFormat,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioStreamBuilder_SetEncodingType(
        builder: *mut OH_AudioStreamBuilder,
        encoding_type: OH_AudioStream_EncodingType,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioStreamBuilder_SetLatencyMode(
        builder: *mut OH_AudioStreamBuilder,
        latency_mode: OH_AudioStream_LatencyMode,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioStreamBuilder_SetRendererInfo(
        builder: *mut OH_AudioStreamBuilder,
        usage: OH_AudioStream_Usage,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioStreamBuilder_SetRendererWriteDataCallback(
        builder: *mut OH_AudioStreamBuilder,
        callback: OH_AudioRenderer_OnWriteDataCallback,
        user_data: *mut c_void,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioStreamBuilder_SetRendererInterruptCallback(
        builder: *mut OH_AudioStreamBuilder,
        callback: OH_AudioRenderer_OnInterruptCallback,
        user_data: *mut c_void,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioStreamBuilder_SetRendererErrorCallback(
        builder: *mut OH_AudioStreamBuilder,
        callback: OH_AudioRenderer_OnErrorCallback,
        user_data: *mut c_void,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioStreamBuilder_GenerateRenderer(
        builder: *mut OH_AudioStreamBuilder,
        audio_renderer: *mut *mut OH_AudioRenderer,
    ) -> OH_AudioStream_Result;

    pub fn OH_AudioRenderer_Start(renderer: *mut OH_AudioRenderer) -> OH_AudioStream_Result;
    pub fn OH_AudioRenderer_Pause(renderer: *mut OH_AudioRenderer) -> OH_AudioStream_Result;
    pub fn OH_AudioRenderer_Stop(renderer: *mut OH_AudioRenderer) -> OH_AudioStream_Result;
    pub fn OH_AudioRenderer_Release(renderer: *mut OH_AudioRenderer) -> OH_AudioStream_Result;
    pub fn OH_AudioRenderer_GetSamplingRate(
        renderer: *mut OH_AudioRenderer,
        rate: *mut i32,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioRenderer_GetChannelCount(
        renderer: *mut OH_AudioRenderer,
        channel_count: *mut i32,
    ) -> OH_AudioStream_Result;
    pub fn OH_AudioRenderer_GetSampleFormat(
        renderer: *mut OH_AudioRenderer,
        format: *mut OH_AudioStream_SampleFormat,
    ) -> OH_AudioStream_Result;
}
