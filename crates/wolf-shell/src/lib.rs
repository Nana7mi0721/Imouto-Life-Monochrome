//! Standalone pure-Rust host shell for Imouto Life Monochrome.
//!
//! Houses CLI argument parsing, `frontend.cfg` persistence, sanitized crash flight
//! recording, zero-copy memory-mapped font loading, input/touch routing, pure overlay
//! UI state & SDF geometry builders, render/audio bridges, shared `ShellSession`
//! runtime core, and the desktop `winit` application handler.
//!
//! The crate enforces `#![deny(unsafe_code)]` at the root; localized
//! `#[allow(unsafe_code)]` FFI/OS blocks live strictly in:
//! - [`android_entry`] (Android-only `GameActivity` / JNI / `__android_log_write` bridge),
//! - [`font_loader`] (read-only `memmap2::Mmap::map` and iOS CoreText `CTFontCopyAttribute` lookup),
//! - [`frame_pacing`] (Windows-only `winmm` `timeBeginPeriod` / `timeEndPeriod`),
//! - [`ios_display`] (iOS-only `UIScreen` / `CADisplayLink` `objc_msgSend` FFI bridge),
//! - [`ios_entry`] (iOS-only bundle/home path lookup, `wolf_shell_ios_main` and `wolf_ios_*` FFI),
//! - [`localclock`] (Windows `GetLocalTime` / Unix `localtime_r` wall clock),
//! - [`ohos`] (HarmonyOS NEXT NAPI, `OH_NativeXComponent`, `OHNativeWindow`, and `OHAudio` bridge),
//! - [`perf_stats`] (Windows `K32GetProcessMemoryInfo` / macOS/iOS `task_info(TASK_VM_INFO)` queries),
//! - [`platform::windows`] (Windows `GetMonitorInfoW` for the current monitor's work area).

#![deny(unsafe_code)]

pub mod android_entry;
pub mod android_staging;
#[cfg(not(target_env = "ohos"))]
pub mod app;
pub mod audio_bridge;
pub mod cli;
pub mod config;
pub mod flight_recorder;
pub mod font_loader;
pub mod frame_pacing;
#[cfg(not(target_env = "ohos"))]
pub mod gamepad;
pub mod input;
pub mod ios_display;
pub mod ios_entry;
pub(crate) mod json_util;
pub mod lifecycle;
pub mod localclock;
pub mod mobile_host;
pub mod mobile_touch;
#[cfg(all(target_os = "linux", target_env = "ohos"))]
pub mod ohos;
pub mod perf_stats;
pub mod platform;
pub mod platform_dialog;
pub mod quick_dock;
pub mod recovery;
pub mod render_bridge;
pub mod save_transfer;
pub mod session;
pub mod ui_render;
pub mod ui_state;
#[cfg(not(target_env = "ohos"))]
pub mod window_polish;
