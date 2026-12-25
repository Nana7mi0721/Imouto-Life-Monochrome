//! Standalone pure-Rust host shell for Imouto Life Monochrome.
//!
//! Houses CLI argument parsing, `frontend.cfg` persistence, sanitized crash flight
//! recording, zero-copy memory-mapped font loading, input/touch routing, pure overlay
//! UI state & SDF geometry builders, render/audio bridges, shared `ShellSession`
//! runtime core, and the desktop `winit` application handler.
//!
//! The crate enforces `#![deny(unsafe_code)]` at the root; the sole localized
//! `#[allow(unsafe_code)]` block lives in [`font_loader`] around read-only
//! `memmap2::Mmap::map`.

#![deny(unsafe_code)]

pub mod android_entry;
pub mod android_staging;
pub mod app;
pub mod audio_bridge;
pub mod cli;
pub mod config;
pub mod flight_recorder;
pub mod font_loader;
pub mod gamepad;
pub mod input;
pub mod perf_stats;
pub mod platform_dialog;
pub mod quick_dock;
pub mod render_bridge;
pub mod save_transfer;
pub mod session;
pub mod ui_render;
pub mod ui_state;
pub mod window_polish;
