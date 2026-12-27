//! Renderer error type.
//!
//! `Renderer::new` is a *synchronous* constructor (see docs/ARCHITECTURE.md §3.4): every
//! async wgpu entry point is driven to completion by a bounded executor, so failures
//! surface as values instead of being threaded through an `async` signature. The
//! deadline matters: a wedged driver must not hang a headless capture forever (see
//! [`RenderError::InitTimeout`]). That keeps the caller (the winit `resumed`
//! callback, which is sync) free of executor plumbing.
//!
//! wgpu's own error types are `#[non_exhaustive]` and change shape between minors, so the
//! public API only ever exposes strings and our own variants.

use std::fmt;

/// Everything that can go wrong while bringing the renderer up or feeding it a frame.
#[derive(Debug)]
pub enum RenderError {
    /// No adapter matched the requested options (no GPU, or headless with no backend).
    NoAdapter {
        /// Which backends were asked for, for the log line.
        backends: String,
    },
    /// `WOLF_RENDER_BACKEND` asked for a backend this build did not compile in.
    ///
    /// Without this the override probe would surface the generic [`Self::NoAdapter`],
    /// which reads like "no GPU" even though the real cause is a backend the selected
    /// target feature set never linked (e.g. `vulkan` on a GL-only Windows x64 build).
    BackendNotCompiled {
        /// Backends the caller requested via `WOLF_RENDER_BACKEND`.
        requested: String,
        /// Backends actually compiled into this target build.
        compiled: String,
    },
    /// `Adapter::request_device` failed.
    DeviceRequest(String),
    /// An async wgpu bring-up step did not finish inside its deadline.
    ///
    /// Adapter enumeration and device creation are driver calls that can block
    /// indefinitely on a wedged or memory-starved GPU (this machine has seen a
    /// headless capture hang at exactly that point). The constructor drives them
    /// with a bounded executor instead of `block_on`, so a stuck driver becomes
    /// this error instead of a hung process. `stage` names the step ("adapter",
    /// "device") and `millis` is the deadline that expired.
    InitTimeout {
        /// Which async step timed out.
        stage: &'static str,
        /// The deadline in milliseconds.
        millis: u64,
    },
    /// `Instance::create_surface` failed (usually: the window has no usable handle).
    CreateSurface(String),
    /// The surface reports no compatible default configuration for this adapter.
    UnsupportedSurface,
    /// `set_atlas` got a byte slice that is not `width * height * 4` long.
    AtlasSizeMismatch {
        /// `width * height * 4`.
        expected: usize,
        /// `rgba.len()`.
        actual: usize,
    },
    /// `set_atlas` was handed a texture larger than the device supports.
    AtlasTooLarge {
        /// Requested width in pixels.
        width: u32,
        /// Requested height in pixels.
        height: u32,
        /// `wgpu::Limits::max_texture_dimension_2d` of the device.
        max: u32,
    },
    /// The atlas byte length (or its u32 row pitch) overflowed.
    AtlasSizeOverflow {
        /// Requested width in pixels.
        width: u32,
        /// Requested height in pixels.
        height: u32,
    },
    /// `set_atlas_page` received a page index outside the pool limit.
    AtlasPageOutOfRange {
        /// Requested zero-based page index.
        page: usize,
        /// Exclusive upper bound (`MAX_ATLAS_PAGES`).
        max: usize,
    },
    /// A zero width or height reached the GPU side (surfaces must be `>= 1x1`).
    ZeroSizedSurface,
    /// The underlying GPU device has been lost; caller must recreate the renderer.
    DeviceLost,
    /// Waiting for the GPU device to drain in-flight work failed.
    WaitIdle(String),
    /// Copying the offscreen frame back to CPU memory failed.
    ReadbackFailed(String),
    /// The text pass failed (font loading, glyph layout or the glyph draw).
    ///
    /// Wrapped instead of flattened to a string so a caller can match on
    /// `TextError::NoFont` and keep drawing sprites.
    Text(crate::text::TextError),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter { backends } => {
                write!(f, "no compatible GPU adapter found (backends: {backends})")
            }
            Self::BackendNotCompiled { requested, compiled } => write!(
                f,
                "requested backend(s) {requested} are not compiled into this build \
                 (compiled backends: {compiled}); unset WOLF_RENDER_BACKEND or choose a compiled backend"
            ),
            Self::DeviceRequest(e) => write!(f, "failed to request a wgpu device: {e}"),
            Self::InitTimeout { stage, millis } => write!(
                f,
                "GPU {stage} request did not finish within {millis} ms; the driver may be wedged \
                 (set WOLF_RENDER_TIMEOUT_MS to wait longer)"
            ),
            Self::CreateSurface(e) => write!(f, "failed to create a window surface: {e}"),
            Self::UnsupportedSurface => {
                write!(f, "adapter reports no default surface configuration")
            }
            Self::AtlasSizeMismatch { expected, actual } => write!(
                f,
                "atlas buffer is {actual} bytes but width * height * 4 == {expected}"
            ),
            Self::AtlasTooLarge { width, height, max } => write!(
                f,
                "atlas {width}x{height} exceeds the device's max_texture_dimension_2d ({max})"
            ),
            Self::AtlasSizeOverflow { width, height } => {
                write!(f, "atlas {width}x{height} overflows its byte layout")
            }
            Self::AtlasPageOutOfRange { page, max } => {
                write!(f, "atlas page {page} exceeds pool capacity ({max})")
            }
            Self::ZeroSizedSurface => write!(f, "surface size must be at least 1x1"),
            Self::DeviceLost => write!(f, "GPU device was lost; renderer must be recreated"),
            Self::WaitIdle(e) => write!(f, "failed to wait for GPU device idle: {e}"),
            Self::ReadbackFailed(e) => write!(f, "failed to read the frame back: {e}"),
            Self::Text(e) => write!(f, "text pass: {e}"),
        }
    }
}

impl std::error::Error for RenderError {}
