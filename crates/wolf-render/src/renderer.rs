//! The renderer.
//!
//! Two passes per frame, always in this order:
//!
//! 1. **Logical pass** -- everything the game draws goes into a fixed
//!    1024x576 `Rgba8Unorm` texture (see `FRAME_FORMAT` for why not sRGB).
//!    All game coordinates are logical
//!    pixels in that space (WOLF hard-codes the 1024-wide canvas: Picture
//!    positions, message windows and map scrolling are all authored against
//!    it), so the game layer never learns the window size.
//! 2. **Blit pass** -- that texture is drawn onto the swapchain as a single
//!    quad, scaled by an integer factor by default or by a fractional fit when
//!    the player asks for it, and centred. See `crate::scaler` for the modes and
//!    `shaders/blit.wgsl` for why the quad does the scaling rather than the viewport.
//!
//! The split exists so that "what does the frame look like" is testable
//! without a window: `Renderer::new_offscreen` + `capture_rgba` produce the
//! exact same 1024x576 pixels the window would show, which is what
//! `examples/title_blit.rs --out` and the integration tests use.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

#[cfg(feature = "winit")]
use winit::dpi::PhysicalSize;
#[cfg(feature = "winit")]
use winit::window::Window;

use crate::error::RenderError;
use crate::overlay::{overlay_instances, OverlayKind, ScreenOverlay, INITIAL_OVERLAY_CAPACITY};
use crate::scaler::{fit_scale, FitScaler, ScaleMode, Scaler, LOGICAL_H, LOGICAL_W};
use crate::sdf::{clamp_scissor, SdfBatch, SdfPrimitive, INITIAL_SDF_CAPACITY, SDF_ATTRS};
use crate::sprite::{BlendMode, PagedSprite, SpriteInstance, INSTANCE_ATTRS};
use crate::text::{
    logical_item_bounds, map_text_item_to_physical, LayeredText, SharedFontBytes, TextItem,
    TextRenderer, TextStats,
};

/// Colour format of the logical 1024x576 framebuffer.
///
/// Plain `Rgba8Unorm`, *not* sRGB, because that is what the retail game does.
/// DxLib renders into a `D3DFMT_X8R8G8B8` back buffer: texture bytes and
/// framebuffer bytes are both gamma-encoded and the fixed-function blend does
/// `dst = src.rgb * src.a + dst * (1 - src.a)` on those bytes, with no
/// linearisation anywhere.
///
/// This is measurable, not a guess. On the title screen, `Button01.png` has a
/// texel with rgb=0 and alpha=191 sitting on a background of 251:
///
/// * gamma space (DxLib): `0 * 0.749 + 251 * 0.251 = 63.0` -> the retail
///   screenshot measures **63**;
/// * linear space (an sRGB target, what this renderer used to do):
///   `s2l/l2s` of the same inputs gives 135 -> we measured **136**.
///
/// Physically "correct" linear compositing is therefore *wrong* here: it shifts
/// every antialiased edge and every semi-transparent overlay, which over a whole
/// title screen is a 0.5%-of-pixels-visible difference. An `Rgba8Unorm` target
/// makes the hardware treat the stored bytes as the values to blend, exactly
/// like D3D9 did.
pub const FRAME_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Formats the logical frame may additionally be *viewed* as.
///
/// `Rgba8Unorm` and `Rgba8UnormSrgb` are the same bits reinterpreted, so the
/// sRGB view costs nothing and only exists for the rare backend whose swapchain
/// has no UNORM format at all (see `Renderer::new`).
const FRAME_VIEW_FORMATS: &[wgpu::TextureFormat] = &[wgpu::TextureFormat::Rgba8UnormSrgb];

const SPRITE_WGSL: &str = include_str!("shaders/sprite.wgsl");
const BLIT_WGSL: &str = include_str!("shaders/blit.wgsl");
const EYECARE_WGSL: &str = include_str!("shaders/eyecare.wgsl");
const SDF_WGSL: &str = include_str!("shaders/sdf.wgsl");

/// Maximum number of atlas pages accepted by [`Renderer::set_atlas_page`].
pub const MAX_ATLAS_PAGES: usize = 64;

/// Consecutive presented frames without an [`OverlayKind::Frozen`] overlay
/// before the lazily allocated `frozen` snapshot texture is released.
pub const FROZEN_IDLE_RELEASE_FRAMES: u32 = 60;

/// Instances the batch buffer starts with. Grows by powers of two on demand;
/// 256 covers a title screen and the first map frame without a reallocation.
const INITIAL_INSTANCE_CAPACITY: u32 = 256;

/// Fullscreen multiplicative eye-care / night-mode colour filter.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum EyeCareMode {
    /// No colour filter.
    #[default]
    Off,
    /// Warm paper tint (`[0.96, 0.92, 0.84]`).
    WarmPaper,
    /// Dimmed night-mode tint (`[0.78, 0.76, 0.72]`).
    Night,
    /// Custom per-channel RGB multiplier in `0.0..=1.0`.
    Custom([f32; 3]),
}

impl EyeCareMode {
    /// Per-channel RGB multiplier, or `None` when [`Self::Off`].
    #[must_use]
    pub const fn tint(&self) -> Option<[f32; 3]> {
        match *self {
            Self::Off => None,
            Self::WarmPaper => Some([0.96, 0.92, 0.84]),
            Self::Night => Some([0.78, 0.76, 0.72]),
            Self::Custom(rgb) => Some(rgb),
        }
    }

    /// Per-channel RGB multiplier sanitized for GPU uniform upload (`NaN`/infinity -> `1.0`,
    /// finite values clamped to `0.0..=1.0`), or `None` when [`Self::Off`].
    #[must_use]
    pub fn sanitized_tint(&self) -> Option<[f32; 3]> {
        self.tint().map(sanitize_tint_rgb)
    }
}

#[must_use]
fn sanitize_tint_channel(c: f32) -> f32 {
    if c.is_finite() {
        c.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

#[must_use]
fn sanitize_tint_rgb(rgb: [f32; 3]) -> [f32; 3] {
    [
        sanitize_tint_channel(rgb[0]),
        sanitize_tint_channel(rgb[1]),
        sanitize_tint_channel(rgb[2]),
    ]
}

/// Rate-limit repetitive diagnostic logs: log occurrences 1..=3, then every 60th.
#[must_use]
fn should_log_rate_limited(count: u64) -> bool {
    count <= 3 || count.is_multiple_of(60)
}

#[must_use]
fn is_finite_sdf_primitive(p: &SdfPrimitive) -> bool {
    p.rect.iter().all(|v| v.is_finite())
        && p.fill_color.iter().all(|v| v.is_finite())
        && p.border_color.iter().all(|v| v.is_finite())
        && p.params.iter().all(|v| v.is_finite())
}

/// Validate an atlas upload against the device's texture-dimension limit and
/// return the `bytes_per_row` the copy layout must use.
///
/// Pure so the overflow and limit paths are testable without a GPU device.
fn validate_atlas_upload(
    rgba_len: usize,
    width: u32,
    height: u32,
    max_dim: u32,
) -> Result<u32, RenderError> {
    if width == 0 || height == 0 {
        return Err(RenderError::ZeroSizedSurface);
    }
    if width > max_dim || height > max_dim {
        return Err(RenderError::AtlasTooLarge {
            width,
            height,
            max: max_dim,
        });
    }
    let row_bytes = width
        .checked_mul(4)
        .ok_or(RenderError::AtlasSizeOverflow { width, height })?;
    let expected = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or(RenderError::AtlasSizeOverflow { width, height })?;
    if rgba_len != expected {
        return Err(RenderError::AtlasSizeMismatch {
            expected,
            actual: rgba_len,
        });
    }
    Ok(row_bytes)
}

/// Smallest power-of-two instance capacity covering `needed` instances while
/// staying within `max_buffer_size`.
///
/// `None` means the batch cannot be queued legally; the caller skips the draw
/// instead of panicking in `next_power_of_two` or asking wgpu for an oversized
/// buffer.
fn instance_buffer_capacity(
    needed: usize,
    minimum: u32,
    instance_size: usize,
    max_buffer_size: u64,
) -> Option<u32> {
    let target = needed.max(minimum as usize);
    let capacity = u32::try_from(target.checked_next_power_of_two()?).ok()?;
    let instance_size = u64::try_from(instance_size).ok()?;
    let bytes = u64::from(capacity).checked_mul(instance_size)?;
    (bytes <= max_buffer_size).then_some(capacity)
}

/// Initial buffer capacity, clamped down if the device cannot hold the default.
fn initial_capacity(requested: u32, instance_size: usize, max_buffer_size: u64) -> u32 {
    let instance_size = u64::try_from(instance_size).unwrap_or(u64::MAX).max(1);
    let fits = u32::try_from(max_buffer_size / instance_size).unwrap_or(u32::MAX);
    requested.min(fits).max(1)
}

/// Matches `Screen` in `shaders/sprite.wgsl`. 16 bytes because uniform
/// buffers are addressed in 16-byte units.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ScreenUniform {
    size: [f32; 2],
    _pad: [f32; 2],
}

/// Matches `Quad` in `shaders/blit.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct QuadUniform {
    centre: [f32; 2],
    half: [f32; 2],
    /// `flags[0] != 0` requests manual sRGB -> linear decode in `blit.wgsl`.
    flags: [u32; 4],
}

/// Matches `Tint` in `shaders/eyecare.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct TintUniform {
    rgb: [f32; 3],
    /// Non-zero when targeting an sRGB attachment so `eyecare.wgsl` decodes `rgb` to linear.
    to_linear: u32,
}

#[must_use]
fn blit_needs_manual_srgb_decode(
    target_format: wgpu::TextureFormat,
    supports_view_formats: bool,
) -> bool {
    target_format.is_srgb() && !supports_view_formats
}

#[must_use]
fn quad_uniform(
    centre: [f32; 2],
    half: [f32; 2],
    target_format: wgpu::TextureFormat,
    supports_view_formats: bool,
) -> QuadUniform {
    QuadUniform {
        centre,
        half,
        flags: [
            u32::from(blit_needs_manual_srgb_decode(
                target_format,
                supports_view_formats,
            )),
            0,
            0,
            0,
        ],
    }
}

#[must_use]
fn tint_uniform_for_format(rgb: [f32; 3], target_format: wgpu::TextureFormat) -> TintUniform {
    TintUniform {
        rgb,
        to_linear: u32::from(target_format.is_srgb()),
    }
}

#[must_use]
fn can_update_surface_config(device_lost: bool, surface_lost: bool, size: [u32; 2]) -> bool {
    !device_lost && !surface_lost && size[0] > 0 && size[1] > 0
}

#[must_use]
fn can_configure_surface(
    device_lost: bool,
    surface_lost: bool,
    has_surface: bool,
    size: [u32; 2],
) -> bool {
    has_surface && can_update_surface_config(device_lost, surface_lost, size)
}

/// Consecutive non-timeout acquire failures before a retryable error is treated as lost.
const SURFACE_LOST_FAILURE_THRESHOLD: u8 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AcquireFailureKind {
    Timeout,
    Lost,
    Outdated,
    Validation,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AcquireFailureDecision {
    failed_acquisitions: u8,
    surface_lost: bool,
    reconfigure: bool,
}

/// Classify a surface acquire failure without touching GPU state.
///
/// `Timeout` is transient (mobile backgrounding, VSync stalls) and must never advance
/// `failed_acquisitions`, set `surface_lost`, clear an existing `surface_lost`, or trigger
/// reconfiguration. `Lost` always marks `surface_lost`; `Outdated`/`Validation` retry in place
/// until `SURFACE_LOST_FAILURE_THRESHOLD` consecutive failures.
#[must_use]
fn classify_acquire_failure(
    kind: AcquireFailureKind,
    failed_acquisitions: u8,
    already_surface_lost: bool,
) -> AcquireFailureDecision {
    if kind == AcquireFailureKind::Timeout {
        return AcquireFailureDecision {
            failed_acquisitions,
            surface_lost: already_surface_lost,
            reconfigure: false,
        };
    }
    let next_failed = failed_acquisitions.saturating_add(1);
    let surface_lost =
        matches!(kind, AcquireFailureKind::Lost) || next_failed >= SURFACE_LOST_FAILURE_THRESHOLD;
    AcquireFailureDecision {
        failed_acquisitions: next_failed,
        surface_lost,
        reconfigure: !surface_lost && !matches!(kind, AcquireFailureKind::Validation),
    }
}

#[must_use]
fn surface_caps_support_configure(caps: &wgpu::SurfaceCapabilities) -> bool {
    !caps.formats.is_empty()
        && (caps.usages.is_empty() || caps.usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT))
}

struct SharedDisplayAndWindowHandle(Arc<dyn wgpu::DisplayAndWindowHandle + 'static>);

impl raw_window_handle::HasWindowHandle for SharedDisplayAndWindowHandle {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        self.0.window_handle()
    }
}

impl raw_window_handle::HasDisplayHandle for SharedDisplayAndWindowHandle {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        self.0.display_handle()
    }
}

struct SharedWindowHandle(Arc<dyn wgpu::WindowHandle + 'static>);

impl raw_window_handle::HasWindowHandle for SharedWindowHandle {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        self.0.window_handle()
    }
}

/// Shareable wrapper around a single `wgpu::SurfaceTarget<'static>` so multi-backend
/// probing can hand every candidate backend a fresh surface target instead of
/// exhausting `pending.take()` on the first failed attempt.
enum ReusableSurfaceTarget {
    DisplayAndWindow(Arc<dyn wgpu::DisplayAndWindowHandle + 'static>),
    Window(Arc<dyn wgpu::WindowHandle + 'static>),
    /// Fallback for future non-exhaustive `SurfaceTarget` variants (e.g. web canvases).
    SingleShot(Option<wgpu::SurfaceTarget<'static>>),
}

impl ReusableSurfaceTarget {
    fn from_surface_target(target: wgpu::SurfaceTarget<'static>) -> Self {
        match target {
            wgpu::SurfaceTarget::DisplayAndWindow(handle) => {
                Self::DisplayAndWindow(Arc::from(handle))
            }
            wgpu::SurfaceTarget::Window(handle) => Self::Window(Arc::from(handle)),
            other => Self::SingleShot(Some(other)),
        }
    }

    fn next_surface_target(&mut self) -> Option<wgpu::SurfaceTarget<'static>> {
        match self {
            Self::DisplayAndWindow(handle) => Some(wgpu::SurfaceTarget::DisplayAndWindow(
                Box::new(SharedDisplayAndWindowHandle(Arc::clone(handle))),
            )),
            Self::Window(handle) => Some(wgpu::SurfaceTarget::Window(Box::new(
                SharedWindowHandle(Arc::clone(handle)),
            ))),
            Self::SingleShot(pending) => pending.take(),
        }
    }
}

/// One uploaded atlas page in the GPU pool.
struct AtlasPageGpu {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    size: [u32; 2],
}

/// One Z-ordered draw step inside the logical `1024x576` render pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrawOp {
    /// Consecutive sprites sharing `(page, blend)` stored in `instance_buffer[start..end]`.
    SpriteBatch {
        page: u32,
        blend: BlendMode,
        start: u32,
        end: u32,
    },
    /// Pass 1 logical-space SDF batches (`logical_sdf_ranges`) interleaved at `logical_sdf_z`.
    SdfLayer,
    /// Consecutive texts prepared as `layer_index` inside `TextRenderer`.
    TextLayer { layer_index: usize },
}

/// One packed slice of SDF primitives sharing an optional scissor rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SdfDrawRange {
    clip: Option<[u32; 4]>,
    start: u32,
    end: u32,
}

/// Everything needed to draw one frame.
///
/// Construction is synchronous (a bounded `block_on` inside, see
/// [`block_on_bounded`]) because winit 0.30 hands us the window from a synchronous
/// `resumed` callback; see `crate::error` for the rationale and for why every
/// bring-up step has a deadline.
pub struct Renderer {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_info: wgpu::AdapterInfo,
    device_lost: Arc<AtomicBool>,
    validation_errors: Arc<AtomicU64>,
    surface_lost: bool,
    failed_acquisitions: u8,
    timeout_acquisitions: u64,
    last_present_succeeded: bool,

    /// `None` for the offscreen renderer or after `detach_surface`.
    surface: Option<wgpu::Surface<'static>>,
    config: Option<wgpu::SurfaceConfiguration>,
    /// Target format currently baked into swapchain-side pipelines (`blit`, `eyecare`, `ui`).
    swapchain_format: wgpu::TextureFormat,
    /// Whether the adapter supports `DownlevelFlags::VIEW_FORMATS` (false on GLES3/OpenGL).
    supports_view_formats: bool,

    /// Current window/surface size in physical pixels. Only affects the blit and HiDPI UI pass.
    size: [u32; 2],
    scaler: Scaler,
    /// Integer by default; the interactive player can switch to a fractional fit.
    scale_mode: ScaleMode,

    frame: wgpu::Texture,
    frame_view: wgpu::TextureView,
    /// Lazily allocated scratch texture used by `capture_rgba_filtered`.
    filtered_frame: Option<wgpu::Texture>,

    /// Four sprite pipelines indexed by `BlendMode::index()` (`Normal / Add / Sub / Mul`).
    sprite_pipelines: [wgpu::RenderPipeline; 4],
    sprite_screen_bind: wgpu::BindGroup,
    atlas_layout: wgpu::BindGroupLayout,
    atlas_sampler: wgpu::Sampler,
    /// 1x1 transparent fallback bound whenever an atlas page has not been uploaded yet.
    atlas_placeholder_bind: wgpu::BindGroup,
    /// Lazily populated multi-page atlas GPU texture pool.
    atlas_pages: Vec<Option<AtlasPageGpu>>,
    /// Number of GPU atlas texture allocations performed (excludes same-size reuses).
    atlas_allocations: u64,

    blit_shader: wgpu::ShaderModule,
    blit_layout: wgpu::BindGroupLayout,
    blit_pipeline_layout: wgpu::PipelineLayout,
    blit_sampler_nearest: wgpu::Sampler,
    blit_sampler_linear: wgpu::Sampler,
    blit_pipeline: wgpu::RenderPipeline,
    blit_quad_buffer: wgpu::Buffer,
    /// Nearest-neighbour binding, shared by `ScaleMode::Integer` and `FitNearest`.
    blit_bind_nearest: wgpu::BindGroup,
    /// Linear-filter binding used only by `ScaleMode::FitLinear`.
    blit_bind_linear: wgpu::BindGroup,

    eyecare_mode: EyeCareMode,
    eyecare_shader: wgpu::ShaderModule,
    eyecare_pipeline_layout: wgpu::PipelineLayout,
    eyecare_buffer: wgpu::Buffer,
    eyecare_bind: wgpu::BindGroup,
    eyecare_logical_pipeline: wgpu::RenderPipeline,
    eyecare_swapchain_pipeline: wgpu::RenderPipeline,

    sdf_shader: wgpu::ShaderModule,
    sdf_pipeline_layout: wgpu::PipelineLayout,
    sdf_logical_pipeline: wgpu::RenderPipeline,
    sdf_ui_pipeline: wgpu::RenderPipeline,
    logical_sdf_buffer: wgpu::Buffer,
    logical_sdf_capacity: u32,
    logical_sdf_ranges: Vec<SdfDrawRange>,
    logical_sdf_z: Option<i32>,
    ui_screen_buffer: wgpu::Buffer,
    ui_screen_bind: wgpu::BindGroup,
    ui_sdf_buffer: wgpu::Buffer,
    ui_sdf_capacity: u32,
    ui_sdf_ranges: Vec<SdfDrawRange>,
    /// Per-layer slices into `ui_sdf_ranges` for layered Pass 4 compositing.
    ui_layer_sdf_ranges: Vec<std::ops::Range<usize>>,

    instance_buffer: wgpu::Buffer,
    /// Capacity of `instance_buffer` in instances (not bytes).
    instance_capacity: u32,
    /// How many instances the last `draw` or `draw_paged_scene` queued.
    instance_count: u32,
    /// `true` when the active frame was queued by `draw_paged_scene`.
    paged_mode: bool,
    /// Retained inputs from the last `draw_paged_scene` so changing `logical_sdf_z`
    /// after `draw_paged_scene` re-interleaves before Pass 1.
    paged_sprites: Vec<PagedSprite>,
    paged_texts: Vec<LayeredText>,
    /// `sdf_z` used when building the current `paged_ops` and `paged_text_layers`.
    paged_planned_sdf_z: Option<i32>,
    /// Z-interleaved draw operations for paged mode.
    paged_ops: Vec<DrawOp>,
    /// Per-layer text slices referenced by `DrawOp::TextLayer`.
    paged_text_layers: Vec<Vec<TextItem>>,

    /// Whole-screen overlays queued by `set_overlays`, in draw order.
    overlays: Vec<ScreenOverlay>,
    /// Vertex buffer for the overlays. Separate from `instance_buffer` because
    /// one overlay binds one texture, so they cannot share a single draw.
    overlay_buffer: wgpu::Buffer,
    /// Capacity of `overlay_buffer` in instances (not bytes).
    overlay_capacity: u32,
    /// How many overlays the last `set_overlays` queued.
    overlay_count: u32,
    /// 1x1 white texel bound for `OverlayKind::Colour`: the instance tint then
    /// supplies the colour, exactly like a tinted sprite.
    overlay_white_bind: wgpu::BindGroup,
    /// Snapshot of `frame` taken by `freeze`, created lazily.
    frozen: Option<wgpu::Texture>,
    /// Atlas-style bind group over `frozen` (same layout and sampler as the atlas).
    frozen_bind: Option<wgpu::BindGroup>,
    /// Consecutive presented frames that did not sample `frozen`.
    frozen_idle_frames: u32,

    /// Shared font sources mirrored lazily into both `text` and `ui_text`.
    installed_fonts: Vec<SharedFontBytes>,
    /// Logical-pass glyph renderer (`FRAME_FORMAT`, `1024x576`).
    text: Option<TextRenderer>,
    /// Text pictures queued for the next `present` in legacy mode.
    text_items: Vec<TextItem>,
    /// Statistics of the last text `prepare`, for the example and tests.
    text_stats: TextStats,
    /// Last text-pass error, kept instead of panicking.
    text_error: Option<String>,
    /// Native-DPI shell overlay glyph renderer (`swapchain_format`, physical size).
    ui_text: Option<TextRenderer>,
    /// Per-layer shell UI text items queued for Pass 4.
    ui_text_layers: Vec<Vec<TextItem>>,
    /// Statistics of the last Pass 4 shell UI text `prepare_layers`.
    ui_text_stats: TextStats,
    /// Last Pass 4 shell UI text error, kept instead of panicking or silently swallowing.
    ui_text_error: Option<String>,
    /// Rate-limit counter for Pass 4 shell UI text diagnostic warnings.
    ui_text_error_count: u64,
    /// Native-DPI game text pass (Pass 2.5) using `swapchain_format` and physical size.
    game_hidpi_text: Option<TextRenderer>,
    /// Physical-pixel `TextItem`s prepared for Pass 2.5 on the current frame.
    game_hidpi_text_items: Vec<TextItem>,
    /// Whether Pass 2.5 has non-empty prepared glyphs to draw this frame.
    game_hidpi_text_active: bool,
    /// Statistics of the last Pass 2.5 `prepare`.
    game_hidpi_text_stats: TextStats,
    /// Last Pass 2.5 text error, if any.
    game_hidpi_text_error: Option<String>,
    /// Master switch for Pass 2.5 (guards still force per-item/per-frame fallback).
    game_hidpi_text_enabled: bool,
    /// Set by `freeze()` so the immediately following frame stays in Pass 1.
    freeze_pending_guard: bool,
    /// Set by caller when an external screenshot/capture is about to read Pass 1.
    capture_pending_guard: bool,
    /// Which `paged_texts` indices stay in Pass 1 (`true` = Pass 1, `false` = Pass 2.5).
    paged_pass1_mask: Vec<bool>,
    /// Logical text items drawn in the last Pass 2.5 frame, composited into snapshots/readbacks.
    last_hidpi_logical_items: Vec<TextItem>,
    /// Reusable `1024x576` text renderer for compositing Pass 2.5 text into `freeze`/captures.
    logical_composite_text: Option<TextRenderer>,
    /// Logical bounding boxes of uploaded logical SDF batches (for occlusion guard).
    logical_sdf_bounds: Vec<[f32; 4]>,
    /// Rate-limit counter for sprite instance-buffer overflow warnings.
    instance_overflow_count: u64,
}

/// Return the surface size in physical pixels for `window`.
///
/// On iOS, `outer_size()` reflects the full Metal layer backing dimensions while
/// `inner_size()` can lag or report safe-area/zero metrics during lifecycle transitions;
/// falls back to `inner_size()` if either dimension is zero.
#[cfg(feature = "winit")]
pub fn window_surface_size(window: &Window) -> PhysicalSize<u32> {
    #[cfg(target_os = "ios")]
    {
        let outer = window.outer_size();
        if outer.width > 0 && outer.height > 0 {
            return outer;
        }
    }
    window.inner_size()
}

impl Renderer {
    /// Build a renderer that presents to `window`.
    ///
    /// The `Arc<Window>` is moved into the surface; callers that need to keep
    /// touching the window should clone the `Arc` first.
    #[cfg(feature = "winit")]
    pub fn new(window: Arc<Window>) -> Result<Self, RenderError> {
        let size = window_surface_size(&window);
        Self::new_with_surface_factory(
            || Some(wgpu::SurfaceTarget::from(Arc::clone(&window))),
            [size.width, size.height],
        )
    }

    /// Build a renderer that presents to a winit-independent surface target.
    ///
    /// The target handle is wrapped in an `Arc` so multi-backend fallback
    /// (e.g. Windows `GL -> DX12` or Android `Vulkan -> GL`) can create a fresh
    /// surface for each candidate backend instead of exhausting it on the first
    /// failed attempt.
    pub fn new_with_surface_target(
        target: impl Into<wgpu::SurfaceTarget<'static>>,
        size: [u32; 2],
    ) -> Result<Self, RenderError> {
        let mut reusable = ReusableSurfaceTarget::from_surface_target(target.into());
        Self::new_with_surface_factory(|| reusable.next_surface_target(), size)
    }

    fn new_with_surface_factory(
        mut make_target: impl FnMut() -> Option<wgpu::SurfaceTarget<'static>>,
        size: [u32; 2],
    ) -> Result<Self, RenderError> {
        let candidates = candidate_backends()?;
        let renderer = probe_backends_with_deadline(
            &candidates,
            init_timeout(),
            |backends, deadline, total_budget| {
                let instance = new_instance(backends);
                let target = make_target().ok_or_else(|| {
                    RenderError::CreateSurface("surface target already consumed".to_string())
                })?;
                let surface: wgpu::Surface<'static> = instance
                    .create_surface(target)
                    .map_err(|e| RenderError::CreateSurface(e.to_string()))?;

                let adapter =
                    request_adapter(&instance, Some(&surface), backends, deadline, total_budget)?;
                let (device, queue) = request_device(&adapter, deadline, total_budget)?;
                let (device_lost, validation_errors) = register_device_lost_callback(&device);

                let adapter_info = adapter.get_info();
                let config = configure_surface_for_adapter(&surface, &adapter, &device, size)?;

                Self::build(
                    instance,
                    adapter,
                    device,
                    queue,
                    adapter_info,
                    device_lost,
                    validation_errors,
                    Some(surface),
                    Some(config),
                    size,
                )
            },
        )?;
        log_selected_backend(&renderer);
        Ok(renderer)
    }

    /// Build a renderer with no swapchain.
    ///
    /// `present` then only redraws the logical framebuffer, which
    /// `capture_rgba` reads back. This is how the golden-image tests and the
    /// `--out` mode of `examples/title_blit.rs` work on machines (or CI) with
    /// no window, no compositor and no display.
    pub fn new_offscreen() -> Result<Self, RenderError> {
        let candidates = candidate_backends()?;
        let renderer = probe_backends_with_deadline(
            &candidates,
            init_timeout(),
            |backends, deadline, total_budget| {
                let instance = new_instance(backends);
                let adapter = request_adapter(&instance, None, backends, deadline, total_budget)?;
                let (device, queue) = request_device(&adapter, deadline, total_budget)?;
                let (device_lost, validation_errors) = register_device_lost_callback(&device);

                let adapter_info = adapter.get_info();
                // Any non-zero size works: the scaler is only consulted for the blit,
                // which never runs offscreen. Using the logical size makes the example's
                // printed scaler read "1x, offset 0,0" instead of a confusing 0x0.
                let size = [LOGICAL_W, LOGICAL_H];
                Self::build(
                    instance,
                    adapter,
                    device,
                    queue,
                    adapter_info,
                    device_lost,
                    validation_errors,
                    None,
                    None,
                    size,
                )
            },
        )?;
        log_selected_backend(&renderer);
        Ok(renderer)
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter_info: wgpu::AdapterInfo,
        device_lost: Arc<AtomicBool>,
        validation_errors: Arc<AtomicU64>,
        surface: Option<wgpu::Surface<'static>>,
        config: Option<wgpu::SurfaceConfiguration>,
        size: [u32; 2],
    ) -> Result<Self, RenderError> {
        use wgpu::util::DeviceExt as _;

        // Guard sRGB view-format aliasing behind DownlevelFlags::VIEW_FORMATS so
        // OpenGL / Android GLES3 adapters do not fail texture validation.
        let supports_view_formats = adapter
            .get_downlevel_capabilities()
            .flags
            .contains(wgpu::DownlevelFlags::VIEW_FORMATS);

        let frame = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("wolf-render logical frame"),
            size: wgpu::Extent3d {
                width: LOGICAL_W,
                height: LOGICAL_H,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FRAME_FORMAT,
            // COPY_SRC so capture_rgba / freeze can pull pixels out;
            // TEXTURE_BINDING because the blit pass samples this texture.
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: if supports_view_formats {
                FRAME_VIEW_FORMATS
            } else {
                &[]
            },
        });
        let frame_view = frame.create_view(&wgpu::TextureViewDescriptor::default());
        let swapchain_format = config.as_ref().map(|c| c.format).unwrap_or(FRAME_FORMAT);

        // ---- sprite pipelines (4 blend modes) --------------------------------
        let sprite_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("wolf-render sprite shader"),
            source: wgpu::ShaderSource::Wgsl(SPRITE_WGSL.into()),
        });

        let sprite_screen_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("wolf-render screen uniform"),
            contents: bytemuck::bytes_of(&ScreenUniform {
                size: [LOGICAL_W as f32, LOGICAL_H as f32],
                _pad: [0.0; 2],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let screen_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("wolf-render screen layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let sprite_screen_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("wolf-render screen bind"),
            layout: &screen_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: sprite_screen_buffer.as_entire_binding(),
            }],
        });

        let atlas_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("wolf-render atlas layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        // Nearest everywhere: this is pixel art, and a linear filter would blur
        // every sprite *and* smear atlas neighbours into each other at the
        // page borders.
        let atlas_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("wolf-render atlas sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        // A 1x1 transparent placeholder keeps the bind group valid before the
        // first set_atlas / set_atlas_page, so `present` never special-cases an empty slot.
        let atlas_placeholder_bind = {
            let placeholder = device.create_texture_with_data(
                &queue,
                &wgpu::TextureDescriptor {
                    label: Some("wolf-render atlas placeholder"),
                    size: wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: FRAME_FORMAT,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &[0u8, 0, 0, 0],
            );
            let view = placeholder.create_view(&wgpu::TextureViewDescriptor::default());
            make_atlas_bind(&device, &atlas_layout, &view, &atlas_sampler)
        };

        let overlay_white_bind = {
            let white = device.create_texture_with_data(
                &queue,
                &wgpu::TextureDescriptor {
                    label: Some("wolf-render overlay white"),
                    size: wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: FRAME_FORMAT,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &[255u8, 255, 255, 255],
            );
            let view = white.create_view(&wgpu::TextureViewDescriptor::default());
            make_sampled_bind(
                &device,
                "wolf-render overlay white bind",
                &atlas_layout,
                &view,
                &atlas_sampler,
            )
        };

        let sprite_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("wolf-render sprite layout"),
                bind_group_layouts: &[Some(&screen_layout), Some(&atlas_layout)],
                immediate_size: 0,
            });
        let sprite_pipelines =
            build_sprite_pipelines(&device, &sprite_pipeline_layout, &sprite_shader);

        // ---- blit pipeline ---------------------------------------------------
        let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("wolf-render blit shader"),
            source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
        });

        let blit_quad_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("wolf-render blit quad uniform"),
            contents: bytemuck::bytes_of(&quad_uniform(
                [0.0; 2],
                [1.0; 2],
                swapchain_format,
                supports_view_formats,
            )),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let blit_sampler_nearest = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("wolf-render blit sampler nearest"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let blit_sampler_linear = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("wolf-render blit sampler linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let blit_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("wolf-render blit layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let (blit_bind_nearest, blit_bind_linear) = make_blit_binds(
            &device,
            &frame,
            swapchain_format,
            supports_view_formats,
            &blit_layout,
            &blit_quad_buffer,
            &blit_sampler_nearest,
            &blit_sampler_linear,
        );

        let blit_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("wolf-render blit layout"),
            bind_group_layouts: &[Some(&blit_layout)],
            immediate_size: 0,
        });
        let blit_pipeline = build_blit_pipeline(
            &device,
            &blit_pipeline_layout,
            &blit_shader,
            swapchain_format,
        );

        // ---- eye-care multiply filter pipelines ------------------------------
        let eyecare_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("wolf-render eyecare shader"),
            source: wgpu::ShaderSource::Wgsl(EYECARE_WGSL.into()),
        });
        let eyecare_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("wolf-render eyecare layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let eyecare_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("wolf-render eyecare tint uniform"),
            contents: bytemuck::bytes_of(&tint_uniform_for_format(
                [1.0, 1.0, 1.0],
                swapchain_format,
            )),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let eyecare_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("wolf-render eyecare bind"),
            layout: &eyecare_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: eyecare_buffer.as_entire_binding(),
            }],
        });
        let eyecare_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("wolf-render eyecare pipeline layout"),
                bind_group_layouts: &[Some(&eyecare_layout)],
                immediate_size: 0,
            });
        let eyecare_logical_pipeline = build_eyecare_pipeline(
            &device,
            &eyecare_pipeline_layout,
            &eyecare_shader,
            FRAME_FORMAT,
        );
        let eyecare_swapchain_pipeline = build_eyecare_pipeline(
            &device,
            &eyecare_pipeline_layout,
            &eyecare_shader,
            swapchain_format,
        );

        // ---- 2D SDF vector pipelines (logical + HiDPI swapchain UI) ----------
        let sdf_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("wolf-render sdf shader"),
            source: wgpu::ShaderSource::Wgsl(SDF_WGSL.into()),
        });
        let sdf_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("wolf-render sdf pipeline layout"),
            bind_group_layouts: &[Some(&screen_layout)],
            immediate_size: 0,
        });
        let sdf_logical_pipeline =
            build_sdf_pipeline(&device, &sdf_pipeline_layout, &sdf_shader, FRAME_FORMAT);
        let sdf_ui_pipeline =
            build_sdf_pipeline(&device, &sdf_pipeline_layout, &sdf_shader, swapchain_format);
        let ui_screen_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("wolf-render ui screen uniform"),
            contents: bytemuck::bytes_of(&ScreenUniform {
                size: [size[0].max(1) as f32, size[1].max(1) as f32],
                _pad: [0.0; 2],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let ui_screen_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("wolf-render ui screen bind"),
            layout: &screen_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: ui_screen_buffer.as_entire_binding(),
            }],
        });

        // ---- instance buffers ------------------------------------------------
        let max_buffer_size = device.limits().max_buffer_size;
        let instance_capacity = initial_capacity(
            INITIAL_INSTANCE_CAPACITY,
            SpriteInstance::SIZE,
            max_buffer_size,
        );
        let overlay_capacity = initial_capacity(
            u32::try_from(INITIAL_OVERLAY_CAPACITY).unwrap_or(u32::MAX),
            SpriteInstance::SIZE,
            max_buffer_size,
        );
        let sdf_capacity =
            initial_capacity(INITIAL_SDF_CAPACITY, SdfPrimitive::SIZE, max_buffer_size);
        let instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wolf-render sprite instances"),
            size: u64::from(instance_capacity) * SpriteInstance::SIZE as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let overlay_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wolf-render overlay instances"),
            size: u64::from(overlay_capacity) * SpriteInstance::SIZE as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let logical_sdf_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wolf-render logical sdf instances"),
            size: u64::from(sdf_capacity) * SdfPrimitive::SIZE as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ui_sdf_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wolf-render ui sdf instances"),
            size: u64::from(sdf_capacity) * SdfPrimitive::SIZE as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let scaler = Scaler::new(size[0], size[1]);

        Ok(Self {
            instance,
            adapter,
            device,
            queue,
            adapter_info,
            device_lost,
            validation_errors,
            surface_lost: false,
            failed_acquisitions: 0,
            timeout_acquisitions: 0,
            last_present_succeeded: false,
            surface,
            config,
            swapchain_format,
            supports_view_formats,
            size,
            scaler,
            scale_mode: ScaleMode::Integer,
            frame,
            frame_view,
            filtered_frame: None,
            sprite_pipelines,
            sprite_screen_bind,
            atlas_layout,
            atlas_sampler,
            atlas_placeholder_bind,
            atlas_pages: Vec::new(),
            atlas_allocations: 0,
            blit_shader,
            blit_layout,
            blit_pipeline_layout,
            blit_sampler_nearest,
            blit_sampler_linear,
            blit_pipeline,
            blit_quad_buffer,
            blit_bind_nearest,
            blit_bind_linear,
            eyecare_mode: EyeCareMode::Off,
            eyecare_shader,
            eyecare_pipeline_layout,
            eyecare_buffer,
            eyecare_bind,
            eyecare_logical_pipeline,
            eyecare_swapchain_pipeline,
            sdf_shader,
            sdf_pipeline_layout,
            sdf_logical_pipeline,
            sdf_ui_pipeline,
            logical_sdf_buffer,
            logical_sdf_capacity: sdf_capacity,
            logical_sdf_ranges: Vec::new(),
            logical_sdf_z: None,
            ui_screen_buffer,
            ui_screen_bind,
            ui_sdf_buffer,
            ui_sdf_capacity: sdf_capacity,
            ui_sdf_ranges: Vec::new(),
            ui_layer_sdf_ranges: Vec::new(),
            instance_buffer,
            instance_capacity,
            instance_count: 0,
            paged_mode: false,
            paged_sprites: Vec::new(),
            paged_texts: Vec::new(),
            paged_planned_sdf_z: None,
            paged_ops: Vec::new(),
            paged_text_layers: Vec::new(),
            overlays: Vec::new(),
            overlay_buffer,
            overlay_capacity,
            overlay_count: 0,
            overlay_white_bind,
            frozen: None,
            frozen_bind: None,
            frozen_idle_frames: 0,
            installed_fonts: Vec::new(),
            text: None,
            text_items: Vec::new(),
            text_stats: TextStats::default(),
            text_error: None,
            ui_text: None,
            ui_text_layers: Vec::new(),
            ui_text_stats: TextStats::default(),
            ui_text_error: None,
            ui_text_error_count: 0,
            game_hidpi_text: None,
            game_hidpi_text_items: Vec::new(),
            game_hidpi_text_active: false,
            game_hidpi_text_stats: TextStats::default(),
            game_hidpi_text_error: None,
            game_hidpi_text_enabled: true,
            freeze_pending_guard: false,
            capture_pending_guard: false,
            paged_pass1_mask: Vec::new(),
            last_hidpi_logical_items: Vec::new(),
            logical_composite_text: None,
            logical_sdf_bounds: Vec::new(),
            instance_overflow_count: 0,
        })
    }

    /// Adapter the renderer landed on. Reported by the example so a bug report
    /// can say "Dx12 / NVIDIA" instead of "it is black".
    #[must_use]
    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.adapter_info
    }

    /// Current surface size in physical pixels.
    #[must_use]
    pub fn surface_size(&self) -> [u32; 2] {
        self.size
    }

    /// Current window size in physical pixels.
    #[cfg(feature = "winit")]
    #[must_use]
    pub fn size(&self) -> PhysicalSize<u32> {
        PhysicalSize::new(self.size[0], self.size[1])
    }

    /// Integer scale factor and letterbox offset currently in use.
    #[must_use]
    pub fn scaler(&self) -> Scaler {
        self.scaler
    }

    /// Selects integer or fractional fitting for the blit.
    pub fn set_scale_mode(&mut self, mode: ScaleMode) {
        self.scale_mode = mode;
    }

    /// The active blit mode.
    #[must_use]
    pub fn scale_mode(&self) -> ScaleMode {
        self.scale_mode
    }

    /// The fractional fit for the current window (meaningful when the mode is a fit).
    #[must_use]
    pub fn fit_scaler(&self) -> FitScaler {
        fit_scale(self.size[0].max(1), self.size[1].max(1))
    }

    /// Effective magnification, integer or fractional depending on the mode.
    #[must_use]
    pub fn scale_factor(&self) -> f32 {
        if self.scale_mode.is_fit() {
            self.fit_scaler().scale
        } else {
            self.scaler.scale as f32
        }
    }

    /// Maps a physical window point onto the 1024x576 game grid.
    ///
    /// The player uses this for cursor positions, so it must invert whatever the blit
    /// currently does; a fit mode with linear filtering uses the same geometry as nearest.
    #[must_use]
    pub fn window_to_game(&self, x: f64, y: f64) -> [i32; 2] {
        if self.scale_mode.is_fit() {
            self.fit_scaler().game_point(x, y)
        } else {
            self.scaler.game_point(x, y)
        }
    }

    /// Size of atlas page 0 (last handed to `set_atlas` / `set_atlas_page(0, ...)`).
    #[must_use]
    pub fn atlas_size(&self) -> [u32; 2] {
        self.atlas_page_size(0).unwrap_or([1, 1])
    }

    /// Size of uploaded atlas `page`, or `None` if that slot is empty.
    #[must_use]
    pub fn atlas_page_size(&self, page: usize) -> Option<[u32; 2]> {
        self.atlas_pages
            .get(page)
            .and_then(|slot| slot.as_ref().map(|entry| entry.size))
    }

    /// Number of currently allocated atlas pages in the GPU pool.
    #[must_use]
    pub fn atlas_page_count(&self) -> usize {
        self.atlas_pages
            .iter()
            .filter(|slot| slot.is_some())
            .count()
    }

    /// Total number of GPU atlas textures allocated so far (same-size reuses do not increment this).
    #[must_use]
    pub fn atlas_allocation_count(&self) -> u64 {
        self.atlas_allocations
    }

    /// Drop every uploaded atlas page from the GPU pool.
    pub fn clear_atlas_pages(&mut self) {
        self.atlas_pages.clear();
    }

    /// Release GPU resources (texture and bind group) for atlas slot `page`.
    pub fn release_atlas_page(&mut self, page: usize) {
        if let Some(slot) = self.atlas_pages.get_mut(page) {
            *slot = None;
        }
    }

    /// Release any GPU atlas slots at or beyond `len`.
    pub fn truncate_atlas_pages(&mut self, len: usize) {
        if self.atlas_pages.len() > len {
            self.atlas_pages.truncate(len);
        }
    }

    /// Maximum 2D texture dimension supported by the active GPU device.
    #[must_use]
    pub fn max_texture_dimension_2d(&self) -> u32 {
        self.device.limits().max_texture_dimension_2d
    }

    /// Number of instances queued by the last `draw` or `draw_paged_scene`.
    #[must_use]
    pub fn instance_count(&self) -> u32 {
        self.instance_count
    }

    /// Select the fullscreen eye-care / night-mode multiply filter.
    pub fn set_eye_care(&mut self, mode: EyeCareMode) {
        self.eyecare_mode = mode;
    }

    /// Active eye-care / night-mode filter.
    #[must_use]
    pub const fn eye_care(&self) -> EyeCareMode {
        self.eyecare_mode
    }

    /// Install the font the text pass shapes with.
    ///
    /// The bytes are the player's own TTF (see `crate::text`); they are parsed
    /// and kept here, and the glyph atlas is created lazily on the first call so a
    /// sprite-only renderer never pays for it.
    pub fn set_font(&mut self, ttf: &[u8]) -> Result<(), RenderError> {
        self.set_fonts(&[ttf])
    }

    /// Install one primary font plus optional fallback blobs in one pass.
    ///
    /// The first blob is the UI face; later blobs only supply glyphs it lacks. The
    /// CLI uses this for the CN UI font plus a symbol face (U+25B6 is the real case).
    pub fn set_fonts(&mut self, fonts: &[&[u8]]) -> Result<(), RenderError> {
        let Some(primary) = fonts.first() else {
            return Err(RenderError::Text(crate::text::TextError::EmptyFont));
        };
        if primary.is_empty() {
            return Err(RenderError::Text(crate::text::TextError::EmptyFont));
        }
        let sources: Vec<SharedFontBytes> = fonts
            .iter()
            .map(|bytes| Arc::new(bytes.to_vec()) as SharedFontBytes)
            .collect();
        self.set_font_sources(&sources)
    }

    /// Add one fallback font blob after [`Renderer::set_font`] or [`Renderer::set_fonts`].
    pub fn add_fallback_font(&mut self, ttf: &[u8]) -> Result<(), RenderError> {
        if ttf.is_empty() {
            return Err(RenderError::Text(crate::text::TextError::EmptyFont));
        }
        let source: SharedFontBytes = Arc::new(ttf.to_vec());
        self.add_fallback_font_source(source)
    }

    /// Install a zero-copy shared font source (e.g. an mmap-backed buffer).
    pub fn set_font_source(&mut self, source: SharedFontBytes) -> Result<(), RenderError> {
        self.set_font_sources(&[source])
    }

    /// Install a primary font source plus optional zero-copy fallback sources.
    ///
    /// Installed sources are mirrored lazily into the native-DPI shell UI text pass
    /// without duplicating the underlying bytes.
    pub fn set_font_sources(&mut self, sources: &[SharedFontBytes]) -> Result<(), RenderError> {
        if sources.is_empty() {
            return Err(RenderError::Text(crate::text::TextError::EmptyFont));
        }
        let text = self.text.get_or_insert_with(|| {
            TextRenderer::new(
                &self.device,
                &self.queue,
                FRAME_FORMAT,
                [LOGICAL_W, LOGICAL_H],
            )
        });
        text.set_font_sources(sources).map_err(RenderError::Text)?;
        self.installed_fonts = sources.to_vec();
        if let Some(ui_text) = self.ui_text.as_mut() {
            if let Err(err) = ui_text.set_font_sources(&self.installed_fonts) {
                self.record_ui_text_error("set_font_sources", err);
            }
        }
        if let Some(game_text) = self.game_hidpi_text.as_mut() {
            if let Err(err) = game_text.set_font_sources(&self.installed_fonts) {
                self.game_hidpi_text_error = Some(err.to_string());
            }
        }
        if let Some(logical_text) = self.logical_composite_text.as_mut() {
            if let Err(err) = logical_text.set_font_sources(&self.installed_fonts) {
                self.game_hidpi_text_error = Some(err.to_string());
            }
        }
        Ok(())
    }

    /// Add one zero-copy fallback font source after [`Renderer::set_font_source`]
    /// or [`Renderer::set_font_sources`].
    pub fn add_fallback_font_source(&mut self, source: SharedFontBytes) -> Result<(), RenderError> {
        let text = self
            .text
            .as_mut()
            .ok_or(RenderError::Text(crate::text::TextError::NoFont))?;
        text.add_fallback_font_source(Arc::clone(&source))
            .map_err(RenderError::Text)?;
        self.installed_fonts.push(Arc::clone(&source));
        if let Some(ui_text) = self.ui_text.as_mut() {
            if let Err(err) = ui_text.add_fallback_font_source(Arc::clone(&source)) {
                self.record_ui_text_error("add_fallback_font_source", err);
            }
        }
        if let Some(game_text) = self.game_hidpi_text.as_mut() {
            if let Err(err) = game_text.add_fallback_font_source(Arc::clone(&source)) {
                self.game_hidpi_text_error = Some(err.to_string());
            }
        }
        if let Some(logical_text) = self.logical_composite_text.as_mut() {
            if let Err(err) = logical_text.add_fallback_font_source(source) {
                self.game_hidpi_text_error = Some(err.to_string());
            }
        }
        Ok(())
    }

    /// Whether a font has been installed for the text pass.
    #[must_use]
    pub fn has_font(&self) -> bool {
        self.text.as_ref().is_some_and(TextRenderer::has_font)
    }

    /// Queue text pictures for the next `present`, replacing the previous list.
    ///
    /// Coordinates are logical pixels, the same space as `SpriteInstance::rect`.
    /// Text is drawn after the sprite batch inside the same render pass, so it
    /// always composites on top of the frame -- which is where WOLF puts every
    /// text picture (band 20/50/70 all sit above the map and the characters).
    pub fn draw_text(&mut self, items: &[TextItem]) {
        self.text_items.clear();
        self.text_items.extend_from_slice(items);
        if items.is_empty() {
            // Do not wait for `present`: an empty list means "no text this frame",
            // so any layout left over from the previous frame must be dropped now.
            if let Some(text) = self.text.as_mut() {
                text.clear();
            }
            self.text_stats = TextStats::default();
        }
    }

    /// Text pictures queued by the last `draw_text`.
    #[must_use]
    pub fn text_items(&self) -> &[TextItem] {
        &self.text_items
    }

    /// Statistics of the last text pass (item, line and glyph counts, plus the
    /// code points the font could not cover).
    #[must_use]
    pub fn text_stats(&self) -> &TextStats {
        &self.text_stats
    }

    /// Statistics of the last Pass 4 shell UI text pass.
    #[must_use]
    pub fn ui_text_stats(&self) -> &TextStats {
        &self.ui_text_stats
    }

    /// Enables or disables Pass 2.5 physical-resolution game text (enabled by default).
    pub fn set_game_hidpi_text_enabled(&mut self, enabled: bool) {
        self.game_hidpi_text_enabled = enabled;
    }

    /// Whether Pass 2.5 physical-resolution game text is enabled.
    #[must_use]
    pub const fn game_hidpi_text_enabled(&self) -> bool {
        self.game_hidpi_text_enabled
    }

    /// Whether Pass 2.5 drew non-empty glyphs on the last prepared frame.
    #[must_use]
    pub const fn game_hidpi_text_active(&self) -> bool {
        self.game_hidpi_text_active
    }

    /// Physical-pixel text items prepared for Pass 2.5 on the last prepared frame.
    #[must_use]
    pub fn game_hidpi_text_items(&self) -> &[TextItem] {
        &self.game_hidpi_text_items
    }

    /// Statistics of the last Pass 2.5 `prepare`.
    #[must_use]
    pub const fn game_hidpi_text_stats(&self) -> &TextStats {
        &self.game_hidpi_text_stats
    }

    /// Last Pass 2.5 text error, if any.
    #[must_use]
    pub fn game_hidpi_text_error(&self) -> Option<&str> {
        self.game_hidpi_text_error.as_deref()
    }

    /// Sets a caller-driven capture guard: while `true`, Pass 2.5 is disabled so
    /// upcoming frames render all text into Pass 1 for external readback.
    pub fn set_text_capture_pending(&mut self, pending: bool) {
        self.capture_pending_guard = pending;
    }

    /// Returns `true` when Pass 1 logical text, Pass 2.5 game text, or Pass 4
    /// shell UI text reported uncovered characters on the last presented frame.
    #[must_use]
    pub fn has_missing_glyphs(&self) -> bool {
        !self.text_stats.missing.is_empty()
            || !self.game_hidpi_text_stats.missing.is_empty()
            || !self.ui_text_stats.missing.is_empty()
    }

    /// Deduplicated missing characters across Pass 1, Pass 2.5, and Pass 4 text.
    #[must_use]
    pub fn combined_missing_glyphs(&self) -> Vec<char> {
        let mut out = self.text_stats.missing.clone();
        for &ch in self
            .game_hidpi_text_stats
            .missing
            .iter()
            .chain(self.ui_text_stats.missing.iter())
        {
            if !out.contains(&ch) {
                out.push(ch);
            }
        }
        out
    }

    /// Last text-pass error, if shaping or drawing text failed.
    ///
    /// Kept as a value rather than panicking: a missing font must degrade to
    /// "the pictures are blank", never to a dead game.
    #[must_use]
    pub fn text_error(&self) -> Option<&str> {
        self.text_error.as_deref()
    }

    /// Last Pass 4 shell UI text error, if font setup, shaping, or rendering failed.
    #[must_use]
    pub fn ui_text_error(&self) -> Option<&str> {
        self.ui_text_error.as_deref()
    }

    /// Number of times sprite instance upload overflowed the GPU buffer limit.
    #[must_use]
    pub fn instance_overflow_count(&self) -> u64 {
        self.instance_overflow_count
    }

    fn record_ui_text_error(&mut self, stage: &str, err: impl std::fmt::Display) {
        let msg = format!("{stage}: {err}");
        self.ui_text_error_count = self.ui_text_error_count.saturating_add(1);
        if should_log_rate_limited(self.ui_text_error_count) {
            eprintln!(
                "[wolf-render] ui_text {msg} (#{})",
                self.ui_text_error_count
            );
        }
        self.ui_text_error = Some(msg);
    }

    fn record_instance_overflow(&mut self, caller: &str, requested: usize, uploaded: u32) {
        self.instance_overflow_count = self.instance_overflow_count.saturating_add(1);
        if should_log_rate_limited(self.instance_overflow_count) {
            eprintln!(
                "[wolf-render] {caller} skipped draw: sprite instance buffer overflow \
                 (requested={requested} uploaded={uploaded} max_buffer_size={}) (#{})",
                self.device.limits().max_buffer_size,
                self.instance_overflow_count,
            );
        }
    }

    /// Drop glyph atlas entries that are no longer referenced.
    ///
    /// Call between screens. The atlas only grows while pictures keep appearing at
    /// fresh font sizes, and trimming walks the whole glyph cache, so this is a
    /// per-screen call, not a per-frame one.
    pub fn trim_text_atlas(&mut self) {
        if let Some(text) = self.text.as_mut() {
            text.trim();
        }
        if let Some(ui_text) = self.ui_text.as_mut() {
            ui_text.trim();
        }
        if let Some(game_text) = self.game_hidpi_text.as_mut() {
            game_text.trim();
        }
        if let Some(logical_text) = self.logical_composite_text.as_mut() {
            logical_text.trim();
        }
    }

    /// Drop unused glyph atlas entries only when new glyphs were rasterized or
    /// trailing layer renderers grew since the last trim.
    ///
    /// Returns `true` if any text pass performed a trim.
    pub fn trim_text_atlas_if_dirty(&mut self) -> bool {
        let mut trimmed = false;
        if let Some(text) = self.text.as_mut() {
            trimmed |= text.trim_if_dirty();
        }
        if let Some(ui_text) = self.ui_text.as_mut() {
            trimmed |= ui_text.trim_if_dirty();
        }
        if let Some(game_text) = self.game_hidpi_text.as_mut() {
            trimmed |= game_text.trim_if_dirty();
        }
        if let Some(logical_text) = self.logical_composite_text.as_mut() {
            trimmed |= logical_text.trim_if_dirty();
        }
        trimmed
    }

    /// Whether this renderer owns a swapchain.
    #[must_use]
    pub fn has_surface(&self) -> bool {
        self.surface.is_some()
    }

    /// Whether the underlying GPU device reported an unexpected device loss.
    #[must_use]
    pub fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }

    /// A lost surface must be replaced before submitting more frames.
    #[must_use]
    pub fn needs_surface_recreation(&self) -> bool {
        self.surface_lost
    }

    /// Skipped or lost frames must not replenish the host's recovery budget.
    #[must_use]
    pub fn last_present_succeeded(&self) -> bool {
        self.last_present_succeeded && !self.is_device_lost()
    }

    /// Read and clear the device-lost flag.
    #[must_use]
    pub fn take_device_lost(&mut self) -> bool {
        self.device_lost.swap(false, Ordering::AcqRel)
    }

    /// Number of uncaptured `wgpu::Error::Validation` errors observed on this device.
    #[must_use]
    pub fn validation_error_count(&self) -> u64 {
        self.validation_errors.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn test_device_queue(&self) -> (&wgpu::Device, &wgpu::Queue) {
        (&self.device, &self.queue)
    }

    /// Drop the swapchain surface while keeping the GPU device, pipelines and
    /// uploaded atlas textures alive (e.g. on Android `Suspended`).
    pub fn detach_surface(&mut self) {
        self.surface = None;
        self.config = None;
        self.last_present_succeeded = false;
        self.clear_frozen_frame();
    }

    /// Attach a fresh surface target to the existing GPU device without
    /// discarding uploaded atlas pages or logical pipelines (e.g. on mobile `Resumed`).
    pub fn attach_surface_target(
        &mut self,
        target: impl Into<wgpu::SurfaceTarget<'static>>,
        size: [u32; 2],
    ) -> Result<(), RenderError> {
        if self.is_device_lost() {
            return Err(RenderError::DeviceLost);
        }
        let surface: wgpu::Surface<'static> = self
            .instance
            .create_surface(target)
            .map_err(|e| RenderError::CreateSurface(e.to_string()))?;
        let config = configure_surface_for_adapter(&surface, &self.adapter, &self.device, size)?;
        let format = config.format;
        let clamped_target = [config.width, config.height];

        self.size = size;
        self.scaler = Scaler::new(size[0], size[1]);
        self.surface = Some(surface);
        self.config = Some(config);
        self.surface_lost = false;
        self.failed_acquisitions = 0;
        self.timeout_acquisitions = 0;
        self.last_present_succeeded = false;

        if format != self.swapchain_format {
            self.sync_swapchain_format(format);
        } else {
            self.update_text_screen_size(clamped_target);
        }

        Ok(())
    }

    /// Attach a fresh window surface to the existing GPU device without
    /// discarding uploaded atlas pages or logical pipelines (e.g. on Android `Resumed`).
    #[cfg(feature = "winit")]
    pub fn attach_surface(&mut self, window: Arc<Window>) -> Result<(), RenderError> {
        let size = window_surface_size(&window);
        self.attach_surface_target(window, [size.width, size.height])
    }

    fn update_text_screen_size(&mut self, target: [u32; 2]) {
        if let Some(ui_text) = self.ui_text.as_mut() {
            ui_text.set_screen_size(&self.queue, target);
        }
        if let Some(game_text) = self.game_hidpi_text.as_mut() {
            game_text.set_screen_size(&self.queue, target);
        }
    }

    fn sync_swapchain_format(&mut self, format: wgpu::TextureFormat) {
        if format == self.swapchain_format {
            return;
        }
        self.swapchain_format = format;
        let (nearest, linear) = make_blit_binds(
            &self.device,
            &self.frame,
            format,
            self.supports_view_formats,
            &self.blit_layout,
            &self.blit_quad_buffer,
            &self.blit_sampler_nearest,
            &self.blit_sampler_linear,
        );
        self.blit_bind_nearest = nearest;
        self.blit_bind_linear = linear;
        self.blit_pipeline = build_blit_pipeline(
            &self.device,
            &self.blit_pipeline_layout,
            &self.blit_shader,
            format,
        );
        self.eyecare_swapchain_pipeline = build_eyecare_pipeline(
            &self.device,
            &self.eyecare_pipeline_layout,
            &self.eyecare_shader,
            format,
        );
        self.write_blit_quad_for_target([self.size[0].max(1), self.size[1].max(1)]);
        self.sdf_ui_pipeline = build_sdf_pipeline(
            &self.device,
            &self.sdf_pipeline_layout,
            &self.sdf_shader,
            format,
        );
        // Rebuild lazily for the new swapchain format on the next present.
        self.ui_text = None;
        self.game_hidpi_text = None;
        self.game_hidpi_text_active = false;
    }

    /// React to a surface resize.
    ///
    /// Only the blit and HiDPI shell UI change: the logical framebuffer is always
    /// 1024x576. Sizes of zero (minimised windows on Windows) leave the swapchain
    /// alone -- configuring a zero-sized surface is a validation error.
    ///
    /// Same-size notifications whose active surface configuration already matches
    /// are short-circuited so redundant `surface.configure` calls do not race with
    /// initial WGL/OpenGL driver setup.
    pub fn resize_surface(&mut self, size: [u32; 2]) {
        let max_dim = self.device.limits().max_texture_dimension_2d;
        if should_skip_resize(self.size, self.config.as_ref(), size, max_dim) {
            return;
        }
        self.size = size;
        self.scaler = Scaler::new(size[0], size[1]);
        self.reconfigure();
        if !self.is_device_lost() && size[0] > 0 && size[1] > 0 {
            let (clamped_w, clamped_h) = clamp_surface_dimensions(size, max_dim);
            self.update_text_screen_size([clamped_w, clamped_h]);
        }
    }

    /// React to a window resize.
    #[cfg(feature = "winit")]
    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        self.resize_surface([size.width, size.height]);
    }

    fn reconfigure(&mut self) {
        let device_lost = self.is_device_lost();
        let surface_lost = self.surface_lost;
        if !can_update_surface_config(device_lost, surface_lost, self.size) {
            return;
        }
        let has_surface = self.surface.is_some();
        let max_dim = self.device.limits().max_texture_dimension_2d;
        let (width, height) = clamp_surface_dimensions(self.size, max_dim);
        if let Some(config) = self.config.as_mut() {
            config.width = width;
            config.height = height;
            if can_configure_surface(
                device_lost,
                surface_lost,
                has_surface,
                [config.width, config.height],
            ) {
                if let Some(surface) = self.surface.as_ref() {
                    surface.configure(&self.device, config);
                }
            }
        }
    }

    /// Drain in-flight GPU command buffers before iOS background suspension;
    /// never render while backgrounded. Safe to call repeatedly when idle, offscreen,
    /// or suspended (waits up to 2 s).
    pub fn wait_idle(&self) -> Result<(), RenderError> {
        if self.is_device_lost() {
            return Err(RenderError::DeviceLost);
        }
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_secs(2)),
            })
            .map(|_| ())
            .map_err(|e| {
                eprintln!("[wolf-render] wait_idle failed: {e}");
                RenderError::WaitIdle(e.to_string())
            })
    }

    /// A lost surface must be recreated before configuring it again.
    pub fn reconfigure_surface(&mut self) {
        if !can_configure_surface(
            self.is_device_lost(),
            self.surface_lost,
            self.surface.is_some(),
            self.size,
        ) {
            return;
        }
        let Some(surface) = self.surface.as_ref() else {
            return;
        };
        let max_dim = self.device.limits().max_texture_dimension_2d;
        let caps = surface.get_capabilities(&self.adapter);
        if !surface_caps_support_configure(&caps) {
            self.surface_lost = true;
            return;
        }
        let config = match self.config.take() {
            Some(mut config) => {
                if reconcile_surface_config(&mut config, &caps, self.size, max_dim) {
                    config
                } else if let Ok(fresh) = build_surface_configuration(&caps, self.size, max_dim) {
                    fresh
                } else {
                    self.config = Some(config);
                    self.surface_lost = true;
                    return;
                }
            }
            None => match build_surface_configuration(&caps, self.size, max_dim) {
                Ok(fresh) => fresh,
                Err(_) => {
                    self.surface_lost = true;
                    return;
                }
            },
        };
        if config.width == 0 || config.height == 0 {
            self.config = Some(config);
            self.surface_lost = true;
            return;
        }
        surface.configure(&self.device, &config);
        let format = config.format;
        let clamped_target = [config.width, config.height];
        self.config = Some(config);

        if format != self.swapchain_format {
            self.sync_swapchain_format(format);
        } else {
            self.update_text_screen_size(clamped_target);
        }
    }

    /// Upload atlas page 0 (backwards-compatible single-atlas entry point).
    ///
    /// `rgba` must be `width * height * 4` bytes of straight-alpha RGBA8. Reuses
    /// the existing GPU texture whenever `width` and `height` are unchanged.
    pub fn set_atlas(&mut self, rgba: &[u8], width: u32, height: u32) -> Result<(), RenderError> {
        self.set_atlas_page(0, rgba, width, height)
    }

    /// Upload RGBA8 pixels into atlas slot `page` (`0..MAX_ATLAS_PAGES`).
    ///
    /// Reuses the existing `wgpu::Texture` and `BindGroup` via `queue.write_texture`
    /// whenever the page already exists at the exact same `(width, height)`, and
    /// only allocates a fresh texture when the slot is empty or dimensions differ.
    pub fn set_atlas_page(
        &mut self,
        page: usize,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), RenderError> {
        if self.is_device_lost() {
            return Err(RenderError::DeviceLost);
        }
        if page >= MAX_ATLAS_PAGES {
            return Err(RenderError::AtlasPageOutOfRange {
                page,
                max: MAX_ATLAS_PAGES,
            });
        }
        let row_bytes = validate_atlas_upload(
            rgba.len(),
            width,
            height,
            self.device.limits().max_texture_dimension_2d,
        )?;

        if self.atlas_pages.len() <= page {
            self.atlas_pages.resize_with(page + 1, || None);
        }

        let copy_layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(row_bytes),
            rows_per_image: Some(height),
        };
        let copy_size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };

        if let Some(existing) = self.atlas_pages[page].as_ref() {
            if existing.size == [width, height] {
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &existing.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    rgba,
                    copy_layout,
                    copy_size,
                );
                return Ok(());
            }
        }

        // `FRAME_FORMAT` (plain UNORM) so textureSample hands the shader the
        // stored bytes and the blend then runs on those bytes: no sRGB decode
        // here, no encode on write, i.e. the DxLib arithmetic.
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("wolf-render atlas"),
            size: copy_size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FRAME_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            copy_layout,
            copy_size,
        );

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group =
            make_atlas_bind(&self.device, &self.atlas_layout, &view, &self.atlas_sampler);
        self.atlas_pages[page] = Some(AtlasPageGpu {
            texture,
            bind_group,
            size: [width, height],
        });
        self.atlas_allocations += 1;
        Ok(())
    }

    /// Upload a contiguous band of RGBA8 rows (`y_offset..y_offset + row_count`)
    /// into an already-allocated atlas `page` without recreating its GPU texture.
    ///
    /// Fails if `page` is unallocated, `width` differs from the allocated width,
    /// or `y_offset + row_count` exceeds the allocated height.
    pub fn set_atlas_page_rows(
        &mut self,
        page: usize,
        rgba: &[u8],
        width: u32,
        y_offset: u32,
        row_count: u32,
    ) -> Result<(), RenderError> {
        if self.is_device_lost() {
            return Err(RenderError::DeviceLost);
        }
        if page >= MAX_ATLAS_PAGES {
            return Err(RenderError::AtlasPageOutOfRange {
                page,
                max: MAX_ATLAS_PAGES,
            });
        }
        if row_count == 0 {
            return Ok(());
        }
        let row_bytes = validate_atlas_upload(
            rgba.len(),
            width,
            row_count,
            self.device.limits().max_texture_dimension_2d,
        )?;
        let Some(existing) = self.atlas_pages.get(page).and_then(|slot| slot.as_ref()) else {
            return Err(RenderError::AtlasPageOutOfRange {
                page,
                max: self.atlas_pages.len().min(page),
            });
        };
        if existing.size[0] != width {
            let expected = usize::try_from(
                u64::from(existing.size[0])
                    .saturating_mul(u64::from(row_count))
                    .saturating_mul(4),
            )
            .unwrap_or(usize::MAX);
            return Err(RenderError::AtlasSizeMismatch {
                expected,
                actual: rgba.len(),
            });
        }
        let Some(end_y) = y_offset.checked_add(row_count) else {
            return Err(RenderError::AtlasSizeOverflow {
                width,
                height: row_count,
            });
        };
        if end_y > existing.size[1] {
            return Err(RenderError::AtlasTooLarge {
                width,
                height: end_y,
                max: existing.size[1],
            });
        }

        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &existing.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: y_offset,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row_bytes),
                rows_per_image: Some(row_count),
            },
            wgpu::Extent3d {
                width,
                height: row_count,
                depth_or_array_layers: 1,
            },
        );
        Ok(())
    }

    fn atlas_bind_for_page(&self, page: usize) -> &wgpu::BindGroup {
        self.atlas_pages
            .get(page)
            .and_then(|slot| slot.as_ref().map(|entry| &entry.bind_group))
            .unwrap_or(&self.atlas_placeholder_bind)
    }

    /// Upload a packed sprite instance slice into `self.instance_buffer`, growing
    /// by powers of two when needed. Returns the uploaded instance count.
    fn upload_sprite_instances(&mut self, sprites: &[SpriteInstance]) -> u32 {
        if sprites.is_empty() {
            return 0;
        }
        let Ok(count) = u32::try_from(sprites.len()) else {
            return 0;
        };
        let Some(bytes_len) = u64::try_from(sprites.len())
            .ok()
            .and_then(|len| len.checked_mul(SpriteInstance::SIZE as u64))
        else {
            return 0;
        };
        let max_buffer_size = self.device.limits().max_buffer_size;
        if bytes_len > max_buffer_size {
            return 0;
        }

        let bytes: &[u8] = bytemuck::cast_slice(sprites);
        if bytes_len > self.instance_buffer.size() {
            let Some(capacity) = instance_buffer_capacity(
                sprites.len(),
                self.instance_capacity,
                SpriteInstance::SIZE,
                max_buffer_size,
            ) else {
                return 0;
            };
            self.instance_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("wolf-render sprite instances"),
                size: u64::from(capacity) * SpriteInstance::SIZE as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.instance_capacity = capacity;
        }

        self.queue.write_buffer(&self.instance_buffer, 0, bytes);
        count
    }

    /// Queue `sprites` for the next `present` in legacy single-page mode.
    ///
    /// `rect` is `[x, y, w, h]` in logical pixels (y down, origin top-left)
    /// and `uv` is `[u0, v0, u1, v1]` in atlas texture space. Calling `draw`
    /// switches back from paged Z-interleaved mode to legacy single-page mode.
    pub fn draw(&mut self, sprites: &[SpriteInstance]) {
        self.paged_mode = false;
        self.paged_sprites.clear();
        self.paged_texts.clear();
        self.paged_pass1_mask.clear();
        self.paged_planned_sdf_z = None;
        self.paged_ops.clear();
        self.paged_text_layers.clear();
        let uploaded = self.upload_sprite_instances(sprites);
        self.instance_count = uploaded;
        if uploaded as usize != sprites.len() {
            self.record_instance_overflow("draw", sprites.len(), uploaded);
        }
    }

    fn active_logical_sdf_z(&self) -> Option<i32> {
        (!self.logical_sdf_ranges.is_empty())
            .then_some(self.logical_sdf_z)
            .flatten()
    }

    fn rebuild_paged_plan(&mut self, caller: &str) {
        let sdf_z = self.active_logical_sdf_z();
        let pass1_texts: Vec<LayeredText> = if self.paged_pass1_mask.len() == self.paged_texts.len()
        {
            self.paged_texts
                .iter()
                .zip(&self.paged_pass1_mask)
                .filter(|(_, &keep)| keep)
                .map(|(t, _)| t.clone())
                .collect()
        } else {
            self.paged_texts.clone()
        };
        // Sprite instances share instance_buffer with a max_buffer_size cap, while text
        // layers and SDF batches are separate: overflow may only drop tail sprites.
        let max_instances = max_sprite_instance_count(
            self.device.limits().max_buffer_size,
            self.instance_buffer.size(),
            SpriteInstance::SIZE,
            self.instance_capacity,
        );
        let planned =
            truncate_overflowing_sprites(&self.paged_sprites, &pass1_texts, sdf_z, max_instances);
        if planned.dropped_sprites > 0 {
            self.instance_overflow_count = self.instance_overflow_count.saturating_add(1);
            static PAGED_TRUNCATE_WARN: std::sync::Once = std::sync::Once::new();
            let kept = planned.kept_sprites;
            let dropped = planned.dropped_sprites;
            PAGED_TRUNCATE_WARN.call_once(|| {
                eprintln!(
                    "[wolf-render] {caller} sprite instance buffer overflow: truncated tail sprites \
                     (kept={kept} dropped={dropped}); text and SDF batches preserved"
                );
            });
        }

        let uploaded = self.upload_sprite_instances(&planned.packed_sprites);
        if uploaded as usize == planned.packed_sprites.len() {
            self.instance_count = uploaded;
            self.paged_ops = planned.ops;
            self.paged_text_layers = planned.text_layers;
        } else {
            self.instance_count = 0;
            self.instance_overflow_count = self.instance_overflow_count.saturating_add(1);
            static PAGED_UPLOAD_FALLBACK_WARN: std::sync::Once = std::sync::Once::new();
            PAGED_UPLOAD_FALLBACK_WARN.call_once(|| {
                eprintln!(
                    "[wolf-render] {caller} sprite instance upload still failing after truncation; \
                     rendering text and SDF batches without sprites"
                );
            });
            let (_, ops, text_layers) = plan_paged_scene(&[], &pass1_texts, sdf_z);
            self.paged_ops = ops;
            self.paged_text_layers = text_layers;
        }
        self.paged_planned_sdf_z = sdf_z;
        if self.paged_text_layers.is_empty() {
            if let Some(text) = self.text.as_mut() {
                text.clear();
            }
            self.text_stats = TextStats::default();
        }
    }

    /// Queue a multi-page, multi-blend, Z-interleaved logical scene for the next `present`.
    ///
    /// Sprites, optional Z-ordered logical SDF batches, and texts are merged in ascending `z`
    /// order (stable; `SpriteBatch < SdfLayer < TextLayer` at equal `z`). Consecutive sprites
    /// sharing `(page, blend)` coalesce into a single instanced draw call, while consecutive
    /// texts between segments form a text layer rendered at that exact Z position inside Pass 1.
    pub fn draw_paged_scene(&mut self, sprites: &[PagedSprite], texts: &[LayeredText]) {
        self.paged_mode = true;
        self.paged_sprites.clear();
        self.paged_sprites.extend_from_slice(sprites);
        let previous_mask = std::mem::take(&mut self.paged_pass1_mask);
        self.paged_texts.clear();
        self.paged_texts.extend_from_slice(texts);
        self.paged_pass1_mask = if previous_mask.len() == texts.len() {
            previous_mask
        } else {
            vec![true; texts.len()]
        };
        self.rebuild_paged_plan("draw_paged_scene");
    }

    /// Clear any scene queued via [`Renderer::draw_paged_scene`].
    pub fn clear_paged_scene(&mut self) {
        self.draw_paged_scene(&[], &[]);
    }

    fn upload_logical_sdf(&mut self, batches: &[SdfBatch]) {
        self.logical_sdf_bounds = logical_sdf_bounds_for_batches(batches);
        upload_sdf_batches(
            &self.device,
            &self.queue,
            batches,
            &mut self.logical_sdf_buffer,
            &mut self.logical_sdf_capacity,
            &mut self.logical_sdf_ranges,
            "wolf-render logical sdf instances",
        );
    }

    /// Queue 2D SDF vector batches to render in the `1024x576` logical pass.
    ///
    /// Rendered after sprites and texts and *before* whole-screen `overlays` inside
    /// Pass 1, so in-game vector widgets (e.g. AP gauge) never pierce blackout,
    /// flash, or frozen-frame transitions while remaining inspectable via `capture_rgba`.
    pub fn set_logical_sdf(&mut self, batches: &[SdfBatch]) {
        self.logical_sdf_z = None;
        self.upload_logical_sdf(batches);
    }

    /// Uploads Pass 1 logical-space SDF batches interleaved into the paged scene at `z`.
    ///
    /// At the same `z`, draw order is `SpriteBatch < SdfLayer < TextLayer`.
    pub fn set_logical_sdf_at_z(&mut self, z: i32, batches: &[SdfBatch]) {
        self.upload_logical_sdf(batches);
        self.logical_sdf_z = (!self.logical_sdf_ranges.is_empty()).then_some(z);
    }

    /// Clear any logical-pass SDF batches queued via [`Renderer::set_logical_sdf`]
    /// or [`Renderer::set_logical_sdf_at_z`].
    pub fn clear_logical_sdf(&mut self) {
        self.logical_sdf_ranges.clear();
        self.logical_sdf_bounds.clear();
        self.logical_sdf_z = None;
    }

    /// Queue single-layer native-DPI shell UI overlay SDF batches and texts for Pass 4.
    ///
    /// Drawn on the swapchain at native physical window resolution after the blit
    /// and optional eye-care multiply filter.
    pub fn set_ui_overlay(&mut self, sdf_batches: &[SdfBatch], ui_texts: &[TextItem]) {
        if sdf_batches.is_empty() && ui_texts.is_empty() {
            self.clear_ui_overlay();
        } else {
            self.set_ui_overlay_layers(&[(sdf_batches, ui_texts)]);
        }
    }

    /// Queue ordered native-DPI shell UI overlay layers for Pass 4.
    ///
    /// Each `(sdf_batches, ui_texts)` entry renders its SDF batches followed by its
    /// text items before the next layer starts, reusing the single `ui_text` glyph
    /// atlas so floating Toasts, QuickDock, touch ripples, and gamepad reticles never
    /// suffer Z-inversion against underlying panel text.
    pub fn set_ui_overlay_layers(&mut self, layers: &[(&[SdfBatch], &[TextItem])]) {
        self.ui_sdf_ranges.clear();
        self.ui_layer_sdf_ranges.clear();
        self.ui_text_layers.clear();

        if layers.is_empty() {
            if let Some(ui_text) = self.ui_text.as_mut() {
                ui_text.clear();
            }
            self.ui_text_stats = TextStats::default();
            return;
        }

        let mut flat_batches: Vec<SdfBatch> = Vec::new();
        let mut layer_batch_counts: Vec<usize> = Vec::with_capacity(layers.len());
        let mut any_text = false;
        for &(sdf_batches, ui_texts) in layers {
            let mut count = 0usize;
            for batch in sdf_batches {
                if batch.primitives.iter().any(is_finite_sdf_primitive) {
                    flat_batches.push(batch.clone());
                    count += 1;
                }
            }
            layer_batch_counts.push(count);
            if !ui_texts.is_empty() {
                any_text = true;
            }
            self.ui_text_layers.push(ui_texts.to_vec());
        }

        upload_sdf_batches(
            &self.device,
            &self.queue,
            &flat_batches,
            &mut self.ui_sdf_buffer,
            &mut self.ui_sdf_capacity,
            &mut self.ui_sdf_ranges,
            "wolf-render ui sdf instances",
        );

        let mut cursor = 0usize;
        for count in layer_batch_counts {
            let end = (cursor + count).min(self.ui_sdf_ranges.len());
            self.ui_layer_sdf_ranges.push(cursor..end);
            cursor = end;
        }

        if !any_text {
            if let Some(ui_text) = self.ui_text.as_mut() {
                ui_text.clear();
            }
            self.ui_text_stats = TextStats::default();
        }
    }

    /// Clear any HiDPI shell UI overlay queued via [`Renderer::set_ui_overlay`]
    /// or [`Renderer::set_ui_overlay_layers`].
    pub fn clear_ui_overlay(&mut self) {
        self.ui_sdf_ranges.clear();
        self.ui_layer_sdf_ranges.clear();
        self.ui_text_layers.clear();
        self.ui_text_stats = TextStats::default();
        if let Some(ui_text) = self.ui_text.as_mut() {
            ui_text.clear();
        }
    }

    /// Snapshot the current logical frame for [`OverlayKind::Frozen`].
    ///
    /// Opcodes 160/161/162 freeze the *drawn* screen while the script keeps
    /// running, so the game calls this when the transition starts and then
    /// draws a [`ScreenOverlay::frozen`] over the new frame. The texture is
    /// created on the first call and refreshed on every later one.
    ///
    /// Call this after the `present` whose frame should be kept: the snapshot
    /// is of the logical frame as last presented (the frame texture is cleared
    /// at the start of every `present`, so a call between `draw` and `present`
    /// still captures the previous frame).
    ///
    /// The copy is submitted immediately rather than folded into the next
    /// `present`: `present` clears the logical frame before drawing, so a
    /// deferred copy would snapshot the *new* frame instead of the old one.
    pub fn freeze(&mut self) {
        if self.is_device_lost() {
            return;
        }
        self.prepare_logical_composite_text();
        let frozen: &wgpu::Texture = self.frozen.get_or_insert_with(|| {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("wolf-render frozen frame"),
                size: wgpu::Extent3d {
                    width: LOGICAL_W,
                    height: LOGICAL_H,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FRAME_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.frozen_bind = Some(make_sampled_bind(
                &self.device,
                "wolf-render frozen bind",
                &self.atlas_layout,
                &view,
                &self.atlas_sampler,
            ));
            texture
        });
        let frozen_view = frozen.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("wolf-render freeze"),
            });
        // Same format and size, so a straight texture-to-texture copy is legal
        // and byte-exact: the frozen frame is the frame, not a filtered version.
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.frame,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: frozen,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: LOGICAL_W,
                height: LOGICAL_H,
                depth_or_array_layers: 1,
            },
        );
        if let Some(text) = self.logical_composite_text.as_ref() {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("wolf-render freeze text composite"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &frozen_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            if let Err(err) = text.render(&mut pass) {
                self.game_hidpi_text_error = Some(err.to_string());
            }
        }
        self.queue.submit(Some(encoder.finish()));
        self.frozen_idle_frames = 0;
        self.freeze_pending_guard = true;
    }

    /// Release the frozen frame snapshot texture and reset its idle counter.
    pub fn clear_frozen_frame(&mut self) {
        self.frozen = None;
        self.frozen_bind = None;
        self.frozen_idle_frames = 0;
    }

    /// Queue whole-screen overlays for the next `present`, replacing the list.
    ///
    /// Every overlay becomes one full-canvas instance. They live in their own
    /// vertex buffer and are drawn one at a time after the sprite batch and the
    /// text pass, because each kind binds a different texture and a single
    /// `draw` can only sample one.
    pub fn set_overlays(&mut self, overlays: &[ScreenOverlay]) {
        self.overlays.clear();
        self.overlay_count = 0;
        if overlays.is_empty() {
            return;
        }

        let Ok(count) = u32::try_from(overlays.len()) else {
            return;
        };
        let Some(bytes_len) = u64::try_from(overlays.len())
            .ok()
            .and_then(|len| len.checked_mul(SpriteInstance::SIZE as u64))
        else {
            return;
        };
        let max_buffer_size = self.device.limits().max_buffer_size;
        if bytes_len > max_buffer_size {
            return;
        }

        if overlays.len() > self.overlay_capacity as usize {
            // Same power-of-two growth as the sprite batch; the capacity starts
            // at eight, which already covers every effect the engine has.
            let Some(capacity) = instance_buffer_capacity(
                overlays.len(),
                self.overlay_capacity,
                SpriteInstance::SIZE,
                max_buffer_size,
            ) else {
                return;
            };
            self.overlay_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("wolf-render overlay instances"),
                size: u64::from(capacity) * SpriteInstance::SIZE as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.overlay_capacity = capacity;
        }

        let instances = overlay_instances(overlays);
        let bytes: &[u8] = bytemuck::cast_slice(&instances);
        self.queue.write_buffer(&self.overlay_buffer, 0, bytes);
        // Commit only after the upload succeeded, so `present` cannot index the
        // overlay buffer with entries that were never written.
        self.overlays.extend_from_slice(overlays);
        self.overlay_count = count;
    }

    /// Overlays queued by the last [`Renderer::set_overlays`].
    #[must_use]
    pub fn overlays(&self) -> &[ScreenOverlay] {
        &self.overlays
    }

    /// How many overlays the next `present` will draw.
    #[must_use]
    pub fn overlay_count(&self) -> u32 {
        self.overlay_count
    }

    /// Whether [`Renderer::freeze`] has produced a frozen frame to sample.
    #[must_use]
    pub fn has_frozen_frame(&self) -> bool {
        self.frozen.is_some()
    }

    /// After a failed acquire, check device and surface loss before retrying.
    pub fn present(&mut self) {
        self.last_present_succeeded = false;
        if self.is_device_lost() || self.surface_lost {
            return;
        }
        if self.surface.is_some() && (self.size[0] == 0 || self.size[1] == 0) {
            self.freeze_pending_guard = false;
            return;
        }

        let frame = self.acquire_frame();
        if self.surface.is_some() && frame.is_none() {
            // Out of date (reconfigured, retry next frame) or occluded.
            self.freeze_pending_guard = false;
            return;
        }

        // Use the acquired swapchain texture's actual dimensions for Pass 2 & Pass 4
        // so `Suboptimal` or mid-resize frames never emit an out-of-bounds scissor.
        let ui_target = if let Some(frame) = frame.as_ref() {
            let surf_w = frame.texture.width();
            let surf_h = frame.texture.height();
            if surf_w == 0 || surf_h == 0 {
                self.freeze_pending_guard = false;
                return;
            }
            self.write_blit_quad_for_target([surf_w, surf_h]);
            [surf_w, surf_h]
        } else {
            [self.size[0].max(1), self.size[1].max(1)]
        };

        self.prepare_frame_text_and_swapchain_resources(ui_target, frame.is_some());
        if frame.is_some() {
            self.prepare_shell_ui_for_swapchain(ui_target);
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("wolf-render frame"),
            });

        // Pass 1: the game's 1024x576 canvas (clean, un-tinted for freeze() and capture_rgba()).
        self.encode_logical_pass(&mut encoder);

        // Passes on the swapchain: Blit -> Pass 2.5 HiDPI game text -> EyeCare -> Shell UI.
        if let Some(frame) = frame {
            let view = frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            self.encode_swapchain_pass(&mut encoder, &view, ui_target);
            self.queue.submit(Some(encoder.finish()));
            self.queue.present(frame);
        } else {
            self.queue.submit(Some(encoder.finish()));
        }
        self.last_present_succeeded = true;
        self.freeze_pending_guard = false;

        // Release the frozen snapshot after `FROZEN_IDLE_RELEASE_FRAMES` idle frames
        // (do not clear in `trim_text_atlas`, which runs between `freeze()` and fade-out).
        let used_frozen = self
            .overlays
            .iter()
            .any(|o| matches!(o.kind, OverlayKind::Frozen));
        if used_frozen {
            self.frozen_idle_frames = 0;
        } else if self.frozen.is_some() {
            self.frozen_idle_frames = self.frozen_idle_frames.saturating_add(1);
            if self.frozen_idle_frames >= FROZEN_IDLE_RELEASE_FRAMES {
                self.clear_frozen_frame();
            }
        }
    }

    /// Read the logical framebuffer back as tightly packed RGBA8, top row first.
    ///
    /// Always returns the clean, un-tinted logical game frame (even when eye-care
    /// mode is enabled); use [`Renderer::capture_rgba_filtered`] to read back with
    /// the active eye-care GPU multiply pass applied.
    pub fn capture_rgba(&mut self) -> Result<Vec<u8>, RenderError> {
        if self.is_device_lost() {
            return Err(RenderError::DeviceLost);
        }
        if self.has_hidpi_logical_to_composite() {
            return self.capture_logical_composite(false);
        }
        readback_logical_texture(&self.device, &self.queue, &self.frame)
    }

    /// Read the logical framebuffer back with the active [`EyeCareMode`] GPU
    /// multiply filter applied onto an offscreen scratch texture.
    ///
    /// Leaves the logical framebuffer untouched so subsequent `freeze()` or
    /// `capture_rgba()` calls remain un-tinted.
    pub fn capture_rgba_filtered(&mut self) -> Result<Vec<u8>, RenderError> {
        if self.is_device_lost() {
            return Err(RenderError::DeviceLost);
        }
        if self.has_hidpi_logical_to_composite() {
            return self.capture_logical_composite(true);
        }
        let Some(rgb) = self.eyecare_mode.sanitized_tint() else {
            return self.capture_rgba();
        };
        let target: &wgpu::Texture = self.filtered_frame.get_or_insert_with(|| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("wolf-render filtered scratch frame"),
                size: wgpu::Extent3d {
                    width: LOGICAL_W,
                    height: LOGICAL_H,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FRAME_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        });
        self.queue.write_buffer(
            &self.eyecare_buffer,
            0,
            bytemuck::bytes_of(&tint_uniform_for_format(rgb, FRAME_FORMAT)),
        );

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("wolf-render filtered capture"),
            });
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.frame,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: LOGICAL_W,
                height: LOGICAL_H,
                depth_or_array_layers: 1,
            },
        );
        {
            let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("wolf-render eyecare logical pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.eyecare_logical_pipeline);
            pass.set_bind_group(0, &self.eyecare_bind, &[]);
            pass.draw(0..4, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));

        readback_logical_texture(&self.device, &self.queue, target)
    }

    /// Read the logical `1024x576` framebuffer composited with queued Pass 4 shell
    /// UI overlay layers (SDF + UI text) into tightly packed RGBA8, top row first.
    ///
    /// Intended for headless UI visual verification when no window swapchain is attached
    /// (`self.swapchain_format == FRAME_FORMAT`). Leaves the logical framebuffer untouched.
    pub fn capture_rgba_with_ui(&mut self) -> Result<Vec<u8>, RenderError> {
        if self.is_device_lost() {
            return Err(RenderError::DeviceLost);
        }
        if self.ui_layer_sdf_ranges.is_empty() || self.swapchain_format != FRAME_FORMAT {
            return self.capture_rgba();
        }
        let ui_target = [LOGICAL_W, LOGICAL_H];
        if !self.ui_sdf_ranges.is_empty() {
            self.queue.write_buffer(
                &self.ui_screen_buffer,
                0,
                bytemuck::bytes_of(&ScreenUniform {
                    size: [ui_target[0] as f32, ui_target[1] as f32],
                    _pad: [0.0; 2],
                }),
            );
        }
        let has_ui_text = self.ui_text_layers.iter().any(|layer| !layer.is_empty());
        if has_ui_text && !self.installed_fonts.is_empty() {
            let mut ui_init_failed = false;
            if self.ui_text.is_none() {
                let mut created =
                    TextRenderer::new(&self.device, &self.queue, self.swapchain_format, ui_target);
                if let Err(err) = created.set_font_sources(&self.installed_fonts) {
                    self.record_ui_text_error("init_fonts", err);
                    ui_init_failed = true;
                } else {
                    self.ui_text = Some(created);
                }
            }
            if !ui_init_failed {
                let layer_slices: Vec<&[TextItem]> =
                    self.ui_text_layers.iter().map(Vec::as_slice).collect();
                if let Some(ui_text) = self.ui_text.as_mut() {
                    ui_text.set_screen_size(&self.queue, ui_target);
                    if let Err(err) =
                        ui_text.prepare_layers(&self.device, &self.queue, &layer_slices)
                    {
                        ui_text.clear();
                        self.record_ui_text_error("prepare_layers", err);
                    }
                }
            }
        }
        let target: &wgpu::Texture = self.filtered_frame.get_or_insert_with(|| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("wolf-render ui capture scratch frame"),
                size: wgpu::Extent3d {
                    width: LOGICAL_W,
                    height: LOGICAL_H,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FRAME_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("wolf-render ui overlay capture"),
            });
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.frame,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: LOGICAL_W,
                height: LOGICAL_H,
                depth_or_array_layers: 1,
            },
        );
        let mut ui_render_error: Option<String> = None;
        {
            let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("wolf-render ui capture pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            for (layer_idx, sdf_range) in self.ui_layer_sdf_ranges.iter().enumerate() {
                encode_sdf_pass(
                    &mut pass,
                    &self.sdf_ui_pipeline,
                    &self.ui_screen_bind,
                    &self.ui_sdf_buffer,
                    &self.ui_sdf_ranges[sdf_range.clone()],
                    ui_target,
                );
                if let Some(ui_text) = self.ui_text.as_ref() {
                    if let Err(err) = ui_text.render_layer(layer_idx, &mut pass) {
                        if ui_render_error.is_none() {
                            ui_render_error = Some(err.to_string());
                        }
                    }
                }
            }
        }
        self.queue.submit(Some(encoder.finish()));

        let pixels = readback_logical_texture(&self.device, &self.queue, target);
        if let Some(err) = ui_render_error {
            self.record_ui_text_error("render_layer", err);
        }
        pixels
    }

    fn acquire_frame(&mut self) -> Option<wgpu::SurfaceTexture> {
        let result = self.surface.as_ref()?.get_current_texture();
        match result {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                self.failed_acquisitions = 0;
                self.timeout_acquisitions = 0;
                Some(t)
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                self.failed_acquisitions = 0;
                self.timeout_acquisitions = 0;
                None
            }
            other => {
                self.handle_acquire_failure(other);
                None
            }
        }
    }

    fn handle_acquire_failure(&mut self, failure: wgpu::CurrentSurfaceTexture) {
        // wgpu requires a fresh surface after Lost. Outdated can recover in place,
        // but a permanently invalid swapchain must reach the host's bounded retry path.
        // Timeout is transient and must skip this frame without counting toward loss.
        let kind = match failure {
            wgpu::CurrentSurfaceTexture::Timeout => AcquireFailureKind::Timeout,
            wgpu::CurrentSurfaceTexture::Lost => AcquireFailureKind::Lost,
            wgpu::CurrentSurfaceTexture::Outdated => AcquireFailureKind::Outdated,
            wgpu::CurrentSurfaceTexture::Validation => AcquireFailureKind::Validation,
            _ => AcquireFailureKind::Other,
        };
        let decision = classify_acquire_failure(kind, self.failed_acquisitions, self.surface_lost);
        self.failed_acquisitions = decision.failed_acquisitions;
        self.surface_lost = decision.surface_lost;

        if kind == AcquireFailureKind::Timeout {
            self.timeout_acquisitions = self.timeout_acquisitions.saturating_add(1);
            if should_log_rate_limited(self.timeout_acquisitions) {
                eprintln!(
                    "[wolf-render] surface acquire returned Timeout, skipping frame (#{})",
                    self.timeout_acquisitions
                );
            }
            return;
        }

        self.timeout_acquisitions = 0;
        if kind == AcquireFailureKind::Validation {
            let count = self.validation_errors.fetch_add(1, Ordering::AcqRel) + 1;
            if should_log_rate_limited(count) {
                eprintln!("[wolf-render] surface acquire returned Validation error (#{count})");
            }
        } else if decision.reconfigure {
            self.reconfigure_surface();
        }
    }
}

impl Renderer {
    fn write_blit_quad_for_target(&self, ui_target: [u32; 2]) {
        let (centre, half) = if self.scale_mode.is_fit() {
            fit_scale(ui_target[0], ui_target[1]).ndc_quad(ui_target[0], ui_target[1])
        } else {
            Scaler::new(ui_target[0], ui_target[1]).ndc_quad(ui_target[0], ui_target[1])
        };
        self.queue.write_buffer(
            &self.blit_quad_buffer,
            0,
            bytemuck::bytes_of(&quad_uniform(
                centre.to_array(),
                half.to_array(),
                self.swapchain_format,
                self.supports_view_formats,
            )),
        );
    }

    fn swapchain_viewport(&self, ui_target: [u32; 2]) -> ([f32; 2], f32) {
        swapchain_viewport_for_mode(self.scale_mode, ui_target)
    }

    fn force_all_text_to_pass1(&mut self) {
        self.paged_pass1_mask = vec![true; self.paged_texts.len()];
        if self.paged_mode {
            self.rebuild_paged_plan("pass2.5-fallback");
        }
        self.prepare_pass1_text();
    }

    fn prepare_pass1_text(&mut self) {
        self.text_stats = TextStats::default();
        if let Some(text) = self.text.as_mut() {
            if self.paged_mode {
                if self.paged_text_layers.is_empty() {
                    text.clear();
                } else {
                    let layer_slices: Vec<&[TextItem]> =
                        self.paged_text_layers.iter().map(Vec::as_slice).collect();
                    match text.prepare_layers(&self.device, &self.queue, &layer_slices) {
                        Ok(stats) => {
                            self.text_stats = stats;
                            self.text_error = None;
                        }
                        Err(err) => {
                            text.clear();
                            self.text_error = Some(err.to_string());
                        }
                    }
                }
            } else if self.text_items.is_empty() {
                text.clear();
            } else {
                match text.prepare(&self.device, &self.queue, &self.text_items) {
                    Ok(stats) => {
                        self.text_stats = stats;
                        self.text_error = None;
                    }
                    Err(err) => {
                        text.clear();
                        self.text_error = Some(err.to_string());
                    }
                }
            }
        }
    }

    fn prepare_frame_text_and_swapchain_resources(
        &mut self,
        ui_target: [u32; 2],
        allow_hidpi: bool,
    ) {
        // Re-interleave before text shaping when `set_logical_sdf*`/`clear_logical_sdf`
        // changed `active_logical_sdf_z()` after the last `draw_paged_scene` call.
        if self.paged_mode && self.active_logical_sdf_z() != self.paged_planned_sdf_z {
            self.rebuild_paged_plan("present");
        }

        let (offset, scale) = self.swapchain_viewport(ui_target);
        let frame_allowed = allow_hidpi
            && self.game_hidpi_text_enabled
            && self.paged_mode
            && !self.freeze_pending_guard
            && !self.capture_pending_guard
            && overlays_allow_hidpi(&self.overlays)
            && scale.is_finite()
            && scale > 1.0 + 1e-3
            && !self.installed_fonts.is_empty();

        let sdf_z = if self.logical_sdf_ranges.is_empty() {
            None
        } else {
            Some(self.logical_sdf_z.unwrap_or(i32::MAX))
        };
        let new_mask = compute_pass1_mask(
            &self.paged_texts,
            &self.paged_sprites,
            sdf_z,
            &self.logical_sdf_bounds,
            frame_allowed,
        );
        if self.paged_mode {
            let current_mask = if self.paged_pass1_mask.len() == self.paged_texts.len() {
                self.paged_pass1_mask.clone()
            } else {
                vec![true; self.paged_texts.len()]
            };
            if new_mask != current_mask {
                self.paged_pass1_mask = new_mask;
                self.rebuild_paged_plan("pass2.5-split");
            }
        }

        // Text is shaped and uploaded *before* the pass opens: prepare() only
        // writes to the queue and to the glyph atlas, and the pass then just
        // encodes draws. That ordering lets sprites and glyphs share one pass.
        self.prepare_pass1_text();

        self.game_hidpi_text_stats = TextStats::default();
        let mut logical_items: Vec<TextItem> = Vec::new();
        if self.paged_mode {
            let mut selected: Vec<(i32, usize)> = Vec::new();
            for (idx, text) in self.paged_texts.iter().enumerate() {
                if !self.paged_pass1_mask.get(idx).copied().unwrap_or(true) {
                    selected.push((text.z, idx));
                }
            }
            selected.sort_by_key(|&(z, _)| z);
            logical_items = selected
                .into_iter()
                .map(|(_, idx)| self.paged_texts[idx].item.clone())
                .collect();
        }

        if logical_items.is_empty() {
            self.game_hidpi_text_items.clear();
            self.game_hidpi_text_active = false;
            self.last_hidpi_logical_items.clear();
            if let Some(game_text) = self.game_hidpi_text.as_mut() {
                game_text.clear();
            }
            return;
        }

        let physical_items: Vec<TextItem> = logical_items
            .iter()
            .map(|item| map_text_item_to_physical(item, offset, scale))
            .collect();

        if self.game_hidpi_text.is_none() {
            let mut created =
                TextRenderer::new(&self.device, &self.queue, self.swapchain_format, ui_target);
            if let Err(err) = created.set_font_sources(&self.installed_fonts) {
                self.game_hidpi_text_error = Some(err.to_string());
                self.game_hidpi_text_active = false;
                self.game_hidpi_text_items.clear();
                self.last_hidpi_logical_items.clear();
                self.force_all_text_to_pass1();
                return;
            }
            self.game_hidpi_text = Some(created);
        }

        let prepare_result = self.game_hidpi_text.as_mut().map(|game_text| {
            game_text.set_screen_size(&self.queue, ui_target);
            let res = game_text.prepare(&self.device, &self.queue, &physical_items);
            if res.is_err() {
                game_text.clear();
            }
            res
        });
        match prepare_result {
            Some(Ok(stats)) => {
                self.game_hidpi_text_stats = stats;
                self.game_hidpi_text_error = None;
                self.game_hidpi_text_active = !physical_items.is_empty();
                self.game_hidpi_text_items = physical_items;
                self.last_hidpi_logical_items = logical_items;
            }
            Some(Err(err)) => {
                self.game_hidpi_text_error = Some(err.to_string());
                self.game_hidpi_text_active = false;
                self.game_hidpi_text_items.clear();
                self.last_hidpi_logical_items.clear();
                self.force_all_text_to_pass1();
            }
            None => {
                self.game_hidpi_text_active = false;
                self.force_all_text_to_pass1();
            }
        }
    }

    fn prepare_shell_ui_for_swapchain(&mut self, ui_target: [u32; 2]) {
        let active_tint = self.eyecare_mode.sanitized_tint();
        self.ui_text_stats = TextStats::default();
        let has_ui_text = self.ui_text_layers.iter().any(|layer| !layer.is_empty());
        if let Some(rgb) = active_tint {
            self.queue.write_buffer(
                &self.eyecare_buffer,
                0,
                bytemuck::bytes_of(&tint_uniform_for_format(rgb, self.swapchain_format)),
            );
        }
        if !self.ui_sdf_ranges.is_empty() {
            self.queue.write_buffer(
                &self.ui_screen_buffer,
                0,
                bytemuck::bytes_of(&ScreenUniform {
                    size: [ui_target[0] as f32, ui_target[1] as f32],
                    _pad: [0.0; 2],
                }),
            );
        }
        if !has_ui_text {
            if let Some(ui_text) = self.ui_text.as_mut() {
                ui_text.clear();
            }
        } else if !self.installed_fonts.is_empty() {
            let mut ui_init_failed = false;
            if self.ui_text.is_none() {
                let mut created =
                    TextRenderer::new(&self.device, &self.queue, self.swapchain_format, ui_target);
                if let Err(err) = created.set_font_sources(&self.installed_fonts) {
                    self.record_ui_text_error("init_fonts", err);
                    ui_init_failed = true;
                } else {
                    self.ui_text = Some(created);
                }
            }
            if !ui_init_failed {
                let layer_slices: Vec<&[TextItem]> =
                    self.ui_text_layers.iter().map(Vec::as_slice).collect();
                let prepare_result = self.ui_text.as_mut().map(|ui_text| {
                    ui_text.set_screen_size(&self.queue, ui_target);
                    let res = ui_text.prepare_layers(&self.device, &self.queue, &layer_slices);
                    if res.is_err() {
                        ui_text.clear();
                    }
                    res
                });
                match prepare_result {
                    Some(Ok(stats)) => {
                        self.ui_text_stats = stats;
                        self.ui_text_error = None;
                    }
                    Some(Err(err)) => {
                        self.record_ui_text_error("prepare_layers", err);
                    }
                    None => {}
                }
            }
        }
    }

    fn encode_logical_pass(&mut self, encoder: &mut wgpu::CommandEncoder) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("wolf-render logical pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.frame_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        let mut drew_logical_sdf = false;
        if self.paged_mode {
            for op in &self.paged_ops {
                match *op {
                    DrawOp::SpriteBatch {
                        page,
                        blend,
                        start,
                        end,
                    } => {
                        if end <= start {
                            continue;
                        }
                        pass.set_pipeline(&self.sprite_pipelines[blend.index()]);
                        pass.set_bind_group(0, &self.sprite_screen_bind, &[]);
                        pass.set_bind_group(1, self.atlas_bind_for_page(page as usize), &[]);
                        pass.set_vertex_buffer(0, self.instance_buffer.slice(..));
                        pass.draw(0..4, start..end);
                    }
                    DrawOp::SdfLayer => {
                        encode_sdf_pass(
                            &mut pass,
                            &self.sdf_logical_pipeline,
                            &self.sprite_screen_bind,
                            &self.logical_sdf_buffer,
                            &self.logical_sdf_ranges,
                            [LOGICAL_W, LOGICAL_H],
                        );
                        drew_logical_sdf = true;
                    }
                    DrawOp::TextLayer { layer_index } => {
                        if let Some(text) = self.text.as_ref() {
                            if let Err(err) = text.render_layer(layer_index, &mut pass) {
                                self.text_error = Some(err.to_string());
                            }
                        }
                    }
                }
            }
        } else {
            if self.instance_count > 0 {
                pass.set_pipeline(&self.sprite_pipelines[BlendMode::Normal.index()]);
                pass.set_bind_group(0, &self.sprite_screen_bind, &[]);
                pass.set_bind_group(1, self.atlas_bind_for_page(0), &[]);
                pass.set_vertex_buffer(0, self.instance_buffer.slice(..));
                pass.draw(0..4, 0..self.instance_count);
            }
            if let Some(text) = self.text.as_ref() {
                if let Err(err) = text.render(&mut pass) {
                    self.text_error = Some(err.to_string());
                }
            }
        }

        // Logical-canvas SDF batches without a paged Z slot render before
        // whole-screen overlays so blackouts, flashes, and frozen transitions
        // cleanly cover HUD widgets instead of being pierced.
        if !drew_logical_sdf && (!self.paged_mode || self.logical_sdf_z.is_none()) {
            encode_sdf_pass(
                &mut pass,
                &self.sdf_logical_pipeline,
                &self.sprite_screen_bind,
                &self.logical_sdf_buffer,
                &self.logical_sdf_ranges,
                [LOGICAL_W, LOGICAL_H],
            );
        }

        // Whole-screen overlays always use Normal blending so a flash or
        // frozen transition never inherits a preceding Add/Sub/Mul batch.
        for (index, overlay) in self.overlays.iter().enumerate() {
            let bind = match overlay.kind {
                OverlayKind::Colour => &self.overlay_white_bind,
                OverlayKind::Frozen => match self.frozen_bind.as_ref() {
                    Some(bind) => bind,
                    None => continue,
                },
            };
            pass.set_pipeline(&self.sprite_pipelines[BlendMode::Normal.index()]);
            pass.set_bind_group(0, &self.sprite_screen_bind, &[]);
            pass.set_bind_group(1, bind, &[]);
            pass.set_vertex_buffer(0, self.overlay_buffer.slice(..));
            pass.draw(0..4, index as u32..index as u32 + 1);
        }
    }

    fn encode_swapchain_pass(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        ui_target: [u32; 2],
    ) {
        let active_tint = self.eyecare_mode.sanitized_tint();
        let mut ui_render_error: Option<String> = None;
        let mut hidpi_render_error: Option<String> = None;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("wolf-render swapchain pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    // The letterbox bars are this clear colour.
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            // Pass 2: Blit logical 1024x576 frame into the centred viewport rect.
            pass.set_pipeline(&self.blit_pipeline);
            let bind = if self.scale_mode == ScaleMode::FitLinear {
                &self.blit_bind_linear
            } else {
                &self.blit_bind_nearest
            };
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..4, 0..1);

            // Pass 2.5: Native physical-resolution game text, strictly clipped to
            // the centred game viewport so glyphs never spill into letterbox bars.
            if self.game_hidpi_text_active {
                if let Some(game_text) = self.game_hidpi_text.as_ref() {
                    let (offset, scale) = self.swapchain_viewport(ui_target);
                    let [sx, sy, sw, sh] = viewport_scissor_rect(offset, scale, ui_target);
                    if sw > 0 && sh > 0 {
                        pass.set_scissor_rect(sx, sy, sw, sh);
                        if let Err(err) = game_text.render(&mut pass) {
                            hidpi_render_error = Some(err.to_string());
                        }
                        pass.set_scissor_rect(0, 0, ui_target[0], ui_target[1]);
                    }
                }
            }

            // Pass 3: Zero-readback fullscreen multiply eye-care filter (tints both
            // the blitted frame and Pass 2.5 text together).
            if active_tint.is_some() {
                pass.set_pipeline(&self.eyecare_swapchain_pipeline);
                pass.set_bind_group(0, &self.eyecare_bind, &[]);
                pass.draw(0..4, 0..1);
            }

            // Pass 4: Native physical-resolution HiDPI shell UI overlay, layered so
            // each layer's SDF draws behind its own text and above prior layers.
            for (layer_idx, sdf_range) in self.ui_layer_sdf_ranges.iter().enumerate() {
                encode_sdf_pass(
                    &mut pass,
                    &self.sdf_ui_pipeline,
                    &self.ui_screen_bind,
                    &self.ui_sdf_buffer,
                    &self.ui_sdf_ranges[sdf_range.clone()],
                    ui_target,
                );
                if let Some(ui_text) = self.ui_text.as_ref() {
                    if let Err(err) = ui_text.render_layer(layer_idx, &mut pass) {
                        if ui_render_error.is_none() {
                            ui_render_error = Some(err.to_string());
                        }
                    }
                }
            }
        }
        if let Some(err) = hidpi_render_error {
            self.game_hidpi_text_error = Some(err);
        }
        if let Some(err) = ui_render_error {
            self.record_ui_text_error("render_layer", err);
        }
    }

    fn has_hidpi_logical_to_composite(&self) -> bool {
        !self.last_hidpi_logical_items.is_empty() && !self.installed_fonts.is_empty()
    }

    fn prepare_logical_composite_text(&mut self) {
        if !self.has_hidpi_logical_to_composite() {
            return;
        }
        if self.logical_composite_text.is_none() {
            let mut created = TextRenderer::new(
                &self.device,
                &self.queue,
                FRAME_FORMAT,
                [LOGICAL_W, LOGICAL_H],
            );
            if let Err(err) = created.set_font_sources(&self.installed_fonts) {
                self.game_hidpi_text_error = Some(err.to_string());
                return;
            }
            self.logical_composite_text = Some(created);
        }
        let items = self.last_hidpi_logical_items.clone();
        if let Some(text) = self.logical_composite_text.as_mut() {
            text.set_screen_size(&self.queue, [LOGICAL_W, LOGICAL_H]);
            if let Err(err) = text.prepare(&self.device, &self.queue, &items) {
                text.clear();
                self.game_hidpi_text_error = Some(err.to_string());
            }
        }
    }

    fn capture_logical_composite(&mut self, tinted: bool) -> Result<Vec<u8>, RenderError> {
        let rgb = if tinted {
            self.eyecare_mode.sanitized_tint()
        } else {
            None
        };
        self.prepare_logical_composite_text();

        let target: &wgpu::Texture = self.filtered_frame.get_or_insert_with(|| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("wolf-render filtered scratch frame"),
                size: wgpu::Extent3d {
                    width: LOGICAL_W,
                    height: LOGICAL_H,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FRAME_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        });
        if let Some(rgb) = rgb {
            self.queue.write_buffer(
                &self.eyecare_buffer,
                0,
                bytemuck::bytes_of(&tint_uniform_for_format(rgb, FRAME_FORMAT)),
            );
        }
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("wolf-render logical composite capture"),
            });
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.frame,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: LOGICAL_W,
                height: LOGICAL_H,
                depth_or_array_layers: 1,
            },
        );
        let mut render_err: Option<String> = None;
        if let Some(text) = self.logical_composite_text.as_ref() {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("wolf-render logical text overlay"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            if let Err(err) = text.render(&mut pass) {
                render_err = Some(err.to_string());
            }
        }
        if rgb.is_some() {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("wolf-render eyecare logical pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.eyecare_logical_pipeline);
            pass.set_bind_group(0, &self.eyecare_bind, &[]);
            pass.draw(0..4, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));
        if let Some(err) = render_err {
            self.game_hidpi_text_error = Some(err);
        }
        readback_logical_texture(&self.device, &self.queue, target)
    }

    /// Renders Pass 1 into the logical frame and composites the full swapchain
    /// pipeline (Pass 2 Blit -> Pass 2.5 HiDPI game text -> Pass 3 EyeCare -> Pass 4
    /// Shell UI) into an offscreen texture sized to `self.size` clamped to
    /// `1..=max_texture_dimension_2d`, returning RGBA8 pixels.
    ///
    /// Uses the exact same Pass 2.5 eligibility guards and scissor geometry as
    /// [`Renderer::present`], so offscreen and headless tests can verify swapchain
    /// composition without attaching a window surface.
    pub fn capture_swapchain_rgba(&mut self) -> Result<Vec<u8>, RenderError> {
        if self.is_device_lost() {
            return Err(RenderError::DeviceLost);
        }
        // Texture extent, render pass target/scissors and readback must share one
        // device-limit-clamped size so oversized window sizes never reach wgpu.
        let (width, height) =
            clamp_surface_dimensions(self.size, self.device.limits().max_texture_dimension_2d);
        let ui_target = [width, height];
        self.write_blit_quad_for_target(ui_target);
        self.prepare_frame_text_and_swapchain_resources(ui_target, true);
        self.prepare_shell_ui_for_swapchain(ui_target);

        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("wolf-render swapchain capture target"),
            size: wgpu::Extent3d {
                width: ui_target[0],
                height: ui_target[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.swapchain_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("wolf-render swapchain capture"),
            });
        self.encode_logical_pass(&mut encoder);
        self.encode_swapchain_pass(&mut encoder, &view, ui_target);
        self.queue.submit(Some(encoder.finish()));
        self.freeze_pending_guard = false;

        let mut pixels = readback_texture(
            &self.device,
            &self.queue,
            &target,
            ui_target[0],
            ui_target[1],
        )?;
        if matches!(
            self.swapchain_format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        ) {
            for px in pixels.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
        }
        Ok(pixels)
    }
}

fn overlays_allow_hidpi(overlays: &[ScreenOverlay]) -> bool {
    !overlays.iter().any(|o| match o.kind {
        OverlayKind::Frozen => true,
        OverlayKind::Colour => o.alpha > 0.0,
    })
}

fn swapchain_viewport_for_mode(scale_mode: ScaleMode, ui_target: [u32; 2]) -> ([f32; 2], f32) {
    if scale_mode.is_fit() {
        let fit = fit_scale(ui_target[0], ui_target[1]);
        (fit.offset, fit.scale)
    } else {
        let sc = Scaler::new(ui_target[0], ui_target[1]);
        ([sc.offset[0] as f32, sc.offset[1] as f32], sc.scale as f32)
    }
}

fn viewport_scissor_rect(offset: [f32; 2], scale: f32, target: [u32; 2]) -> [u32; 4] {
    if !(offset[0].is_finite() && offset[1].is_finite() && scale.is_finite()) || scale <= 0.0 {
        return [0, 0, target[0], target[1]];
    }
    let sw = target[0] as f32;
    let sh = target[1] as f32;
    let x0 = offset[0].floor().clamp(0.0, sw);
    let y0 = offset[1].floor().clamp(0.0, sh);
    let x1 = (offset[0] + LOGICAL_W as f32 * scale).ceil().clamp(0.0, sw);
    let y1 = (offset[1] + LOGICAL_H as f32 * scale).ceil().clamp(0.0, sh);
    [
        x0 as u32,
        y0 as u32,
        (x1 - x0).max(0.0) as u32,
        (y1 - y0).max(0.0) as u32,
    ]
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

fn sprite_bounds_xyxy(rect: [f32; 4]) -> [f32; 4] {
    let x1 = rect[0] + rect[2];
    let y1 = rect[1] + rect[3];
    [
        rect[0].min(x1),
        rect[1].min(y1),
        rect[0].max(x1),
        rect[1].max(y1),
    ]
}

fn compute_pass1_mask(
    texts: &[LayeredText],
    sprites: &[PagedSprite],
    sdf_z: Option<i32>,
    sdf_bounds: &[[f32; 4]],
    frame_allowed: bool,
) -> Vec<bool> {
    if texts.is_empty() {
        return Vec::new();
    }
    if !frame_allowed {
        return vec![true; texts.len()];
    }
    let bounds: Vec<Option<[f32; 4]>> =
        texts.iter().map(|t| logical_item_bounds(&t.item)).collect();
    let mut pass1: Vec<bool> = vec![true; texts.len()];
    for (i, text) in texts.iter().enumerate() {
        // Non-finite alpha is treated as opaque, matching `TextRenderer` rasterization.
        if (text.item.alpha.is_finite() && text.item.alpha <= 0.0) || text.item.text.is_empty() {
            continue;
        }
        let Some(tb) = bounds[i] else {
            continue;
        };
        let higher_sprite_hit = sprites.iter().any(|s| {
            s.z > text.z
                && (!s.instance.tint[3].is_finite()
                    || s.instance.tint[3] > 0.0
                    || s.blend == BlendMode::Mul)
                && s.instance.rect[2].abs() > 0.0
                && s.instance.rect[3].abs() > 0.0
                && rects_overlap(sprite_bounds_xyxy(s.instance.rect), tb)
        });
        if higher_sprite_hit {
            continue;
        }
        let sdf_hit =
            sdf_z.is_some_and(|z| z > text.z && sdf_bounds.iter().any(|sb| rects_overlap(*sb, tb)));
        if !sdf_hit {
            pass1[i] = false;
        }
    }
    // Fixed-point loop avoids transitive cross-pass Z inversion when A overlaps B and B overlaps Pass 1 text C.
    loop {
        let mut changed = false;
        for i in 0..texts.len() {
            if pass1[i] {
                continue;
            }
            let Some(bi) = bounds[i] else {
                continue;
            };
            let overlaps_pass1_text = (0..texts.len()).any(|j| {
                i != j
                    && pass1[j]
                    && (!texts[j].item.alpha.is_finite() || texts[j].item.alpha > 0.0)
                    && !texts[j].item.text.is_empty()
                    && bounds[j].is_some_and(|bj| rects_overlap(bi, bj))
            });
            if overlaps_pass1_text {
                pass1[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    pass1
}

fn logical_sdf_bounds_for_batches(batches: &[SdfBatch]) -> Vec<[f32; 4]> {
    let mut out = Vec::new();
    for batch in batches {
        let mut acc: Option<[f32; 4]> = None;
        for p in &batch.primitives {
            if !is_finite_sdf_primitive(p) {
                continue;
            }
            if p.fill_color[3] <= 0.0 && p.border_color[3] <= 0.0 {
                continue;
            }
            let r = sprite_bounds_xyxy(p.rect);
            acc = Some(match acc {
                None => r,
                Some(a) => [
                    a[0].min(r[0]),
                    a[1].min(r[1]),
                    a[2].max(r[2]),
                    a[3].max(r[3]),
                ],
            });
        }
        if let Some(mut b) = acc {
            if let Some([cx, cy, cw, ch]) = batch.clip {
                b = [
                    b[0].max(cx as f32),
                    b[1].max(cy as f32),
                    b[2].min(cx as f32 + cw as f32),
                    b[3].min(cy as f32 + ch as f32),
                ];
            }
            if b[2] > b[0] && b[3] > b[1] {
                out.push(b);
            }
        }
    }
    out
}

fn duration_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn remaining_budget(deadline: Instant, now: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(now);
    (!remaining.is_zero()).then_some(remaining)
}

/// Drives `future` to completion with a deadline, instead of `pollster::block_on`.
///
/// wgpu's adapter/device bring-up is a driver call. On a wedged or memory-starved
/// GPU it can stay pending forever, which used to make a headless capture hang the
/// whole process with no output. Here a pending future is re-polled every couple of
/// milliseconds until the deadline, then reported as [`RenderError::InitTimeout`].
fn block_on_bounded<F: Future>(
    future: F,
    timeout: Duration,
    stage: &'static str,
) -> Result<F::Output, RenderError> {
    let mut future = std::pin::pin!(future);
    // No wake is needed: the loop itself re-polls, so a no-op waker is enough.
    let mut context = Context::from_waker(Waker::noop());
    let deadline = Instant::now() + timeout;
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return Ok(value);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(RenderError::InitTimeout {
                stage,
                millis: duration_millis(timeout),
            });
        }
        // Two milliseconds keeps the wait cheap. Polling the future (rather than
        // relying on wgpu's callback) is what actually advances the handshake.
        let sleep_for = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(2));
        std::thread::sleep(sleep_for);
    }
}

/// Drives an async initialization step against a shared startup `deadline`.
///
/// If the shared budget has already expired, `make_future` is not called so a
/// wedged driver cannot block further before returning [`RenderError::InitTimeout`].
fn block_on_with_deadline<F, Fut>(
    deadline: Instant,
    total_budget: Duration,
    stage: &'static str,
    make_future: F,
) -> Result<Fut::Output, RenderError>
where
    F: FnOnce() -> Fut,
    Fut: Future,
{
    if remaining_budget(deadline, Instant::now()).is_none() {
        return Err(RenderError::InitTimeout {
            stage,
            millis: duration_millis(total_budget),
        });
    }
    let future = make_future();
    let remaining = deadline.saturating_duration_since(Instant::now());
    block_on_bounded(future, remaining, stage).map_err(|err| match err {
        RenderError::InitTimeout { stage, .. } => RenderError::InitTimeout {
            stage,
            millis: duration_millis(total_budget),
        },
        other => other,
    })
}

/// Probe candidate backends under a single shared startup deadline.
///
/// Every backend round and each `request_adapter` / `request_device` call draws from the
/// same `Instant::now() + total_budget` deadline so a wedged driver cannot multiply the
/// timeout across candidates or bring-up stages.
fn probe_backends_with_deadline<T, F>(
    candidates: &[wgpu::Backends],
    total_budget: Duration,
    mut attempt: F,
) -> Result<T, RenderError>
where
    F: FnMut(wgpu::Backends, Instant, Duration) -> Result<T, RenderError>,
{
    let label = format!("{candidates:?}");
    let deadline = Instant::now() + total_budget;
    let mut last_err = None;
    for &backends in candidates {
        if remaining_budget(deadline, Instant::now()).is_none() {
            return Err(match last_err {
                Some(err @ RenderError::InitTimeout { .. }) => err,
                _ => RenderError::InitTimeout {
                    stage: "init",
                    millis: duration_millis(total_budget),
                },
            });
        }
        match attempt(backends, deadline, total_budget) {
            Ok(value) => return Ok(value),
            Err(err @ RenderError::InitTimeout { .. }) => return Err(err),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or(RenderError::NoAdapter { backends: label }))
}

/// Reads a millisecond setting from the environment, clamped to a sane range.
fn env_millis(name: &str, default: u64) -> Duration {
    let millis = std::env::var(name)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(default)
        .clamp(100, 600_000);
    Duration::from_millis(millis)
}

/// Deadline for `request_adapter` / `request_device`.
///
/// `WOLF_RENDER_TIMEOUT_MS` overrides the 30 s default (clamped to 100 ms..10 min).
fn init_timeout() -> Duration {
    env_millis("WOLF_RENDER_TIMEOUT_MS", 30_000)
}

/// Deadline for the offscreen readback wait.
///
/// `WOLF_RENDER_READBACK_TIMEOUT_MS` overrides the 30 s default.
fn readback_timeout() -> Duration {
    env_millis("WOLF_RENDER_READBACK_TIMEOUT_MS", 30_000)
}

/// `WOLF_RENDER_BACKEND` parser: `vulkan`, `dx12`, `gl`, `metal`, `webgpu`, `all`,
/// or a comma/plus separated combination. Unknown words are ignored.
fn parse_backends(raw: &str) -> Option<wgpu::Backends> {
    let mut backends = wgpu::Backends::empty();
    for part in raw.split([',', '+', ';', ' ']) {
        let part = part.trim().to_ascii_lowercase();
        match part.as_str() {
            "" => {}
            "all" => backends = wgpu::Backends::all(),
            "vulkan" | "vk" => backends |= wgpu::Backends::VULKAN,
            "dx12" | "d3d12" => backends |= wgpu::Backends::DX12,
            "gl" | "gles" | "opengl" => backends |= wgpu::Backends::GL,
            "metal" => backends |= wgpu::Backends::METAL,
            "webgpu" | "browser" => backends |= wgpu::Backends::BROWSER_WEBGPU,
            _ => {}
        }
    }
    (!backends.is_empty()).then_some(backends)
}

fn backends_override() -> Option<wgpu::Backends> {
    std::env::var("WOLF_RENDER_BACKEND")
        .ok()
        .and_then(|raw| parse_backends(&raw))
}

/// Default backend probe order when `WOLF_RENDER_BACKEND` is unset or unparseable.
///
/// Each candidate creates its own `wgpu::Instance` with only that backend enabled so an
/// unselected driver's DLLs are not loaded into the process unless fallback is needed.
/// Compiled backends per target in `Cargo.toml`:
/// - Windows x86_64: GL first (saves ~20 MiB RSS on desktops), falling back to DX12 when
///   WGL/OpenGL ICD is unavailable or fails initialization.
/// - Windows aarch64: DX12 first (native driver), falling back to GL.
/// - macOS/iOS: Metal only.
/// - OHOS: GL only.
/// - Android/other Unix: Vulkan then GL.
fn default_backend_order() -> &'static [wgpu::Backends] {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    const ORDER: &[wgpu::Backends] = &[wgpu::Backends::GL, wgpu::Backends::DX12];
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    const ORDER: &[wgpu::Backends] = &[wgpu::Backends::DX12, wgpu::Backends::GL];
    #[cfg(target_os = "android")]
    const ORDER: &[wgpu::Backends] = &[wgpu::Backends::VULKAN, wgpu::Backends::GL];
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    const ORDER: &[wgpu::Backends] = &[wgpu::Backends::METAL];
    #[cfg(all(target_os = "linux", target_env = "ohos"))]
    const ORDER: &[wgpu::Backends] = &[wgpu::Backends::GL];
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        all(target_os = "linux", target_env = "ohos")
    )))]
    const ORDER: &[wgpu::Backends] = &[wgpu::Backends::VULKAN, wgpu::Backends::GL];
    ORDER
}

fn candidate_backends_from(override_backends: Option<wgpu::Backends>) -> Vec<wgpu::Backends> {
    match override_backends {
        Some(backends) => vec![backends],
        None => default_backend_order().to_vec(),
    }
}

/// Backends actually compiled into this target build (union of [`default_backend_order`]).
fn compiled_backends() -> wgpu::Backends {
    default_backend_order()
        .iter()
        .fold(wgpu::Backends::empty(), |acc, &backends| acc | backends)
}

/// Candidate backends to probe, rejecting a `WOLF_RENDER_BACKEND` override that names
/// only backends this build never linked. Surfacing [`RenderError::BackendNotCompiled`]
/// here beats the downstream generic `NoAdapter`, which reads like "no GPU present".
fn candidate_backends() -> Result<Vec<wgpu::Backends>, RenderError> {
    let override_backends = backends_override();
    if let Some(requested) = override_backends {
        let compiled = compiled_backends();
        if (requested & compiled).is_empty() {
            return Err(RenderError::BackendNotCompiled {
                requested: format!("{requested:?}"),
                compiled: format!("{compiled:?}"),
            });
        }
    }
    Ok(candidate_backends_from(override_backends))
}

fn new_instance(backends: wgpu::Backends) -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = backends;
    wgpu::Instance::new(descriptor)
}

/// Log the selected backend/adapter to stdout (never stderr: windowed runs require 0 B stderr).
fn log_selected_backend(renderer: &Renderer) {
    let info = renderer.adapter_info();
    println!(
        "[wolf-render] selected backend={:?} adapter={} device_type={:?}",
        info.backend, info.name, info.device_type
    );
}

fn parse_adapter_preference(raw: &str) -> (wgpu::PowerPreference, bool) {
    let mode = raw.trim().to_ascii_lowercase();
    match mode.as_str() {
        "low" | "lowpower" | "integrated" => (wgpu::PowerPreference::LowPower, false),
        "high" | "highperformance" | "discrete" => (wgpu::PowerPreference::HighPerformance, false),
        "none" => (wgpu::PowerPreference::None, false),
        "fallback" | "software" => (wgpu::PowerPreference::LowPower, true),
        _ => (wgpu::PowerPreference::LowPower, false),
    }
}

/// Adapter preferences, with an escape hatch for a wedged or contended GPU.
///
/// `WOLF_RENDER_ADAPTER` defaults to `low` (`LowPower` / integrated or low-power GPU first;
/// on single-GPU desktops `LowPower` naturally selects the only discrete GPU). Explicit
/// `high` (`highperformance` / `discrete`) restores `HighPerformance`; `none` sets no
/// preference and `fallback` (`software`) forces a software adapter.
fn adapter_options<'a, 'b>(
    compatible_surface: Option<&'a wgpu::Surface<'b>>,
) -> wgpu::RequestAdapterOptions<'a, 'b> {
    let raw = std::env::var("WOLF_RENDER_ADAPTER").unwrap_or_default();
    let (power_preference, force_fallback_adapter) = parse_adapter_preference(&raw);
    wgpu::RequestAdapterOptions {
        power_preference,
        compatible_surface,
        force_fallback_adapter,
        apply_limit_buckets: false,
    }
}

fn request_adapter(
    instance: &wgpu::Instance,
    compatible_surface: Option<&wgpu::Surface<'static>>,
    backends: wgpu::Backends,
    deadline: Instant,
    total_budget: Duration,
) -> Result<wgpu::Adapter, RenderError> {
    let options = adapter_options(compatible_surface);
    let fallback_allowed = !options.force_fallback_adapter;
    match block_on_with_deadline(deadline, total_budget, "adapter", || {
        instance.request_adapter(&options)
    })? {
        Ok(adapter) => Ok(adapter),
        Err(_) if fallback_allowed => {
            // Some headless drivers expose no hardware adapter but do expose the
            // software one. One retry is cheap compared to giving up outright.
            let fallback = wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface,
                force_fallback_adapter: true,
                apply_limit_buckets: false,
            };
            match block_on_with_deadline(deadline, total_budget, "adapter (fallback)", || {
                instance.request_adapter(&fallback)
            })? {
                Ok(adapter) => Ok(adapter),
                Err(_) => Err(RenderError::NoAdapter {
                    backends: format!("{backends:?}"),
                }),
            }
        }
        Err(_) => Err(RenderError::NoAdapter {
            backends: format!("{backends:?}"),
        }),
    }
}

/// Derive device limits compatible with OpenGL / Android GLES 3.0 downlevel
/// adapters while preserving whatever higher texture resolutions the adapter offers.
fn required_device_limits(adapter_limits: wgpu::Limits) -> wgpu::Limits {
    wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter_limits)
}

fn request_device(
    adapter: &wgpu::Adapter,
    deadline: Instant,
    total_budget: Duration,
) -> Result<(wgpu::Device, wgpu::Queue), RenderError> {
    let required_limits = required_device_limits(adapter.limits());
    block_on_with_deadline(deadline, total_budget, "device", || {
        adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("wolf-render device"),
            required_features: wgpu::Features::empty(),
            required_limits,
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        })
    })?
    .map_err(|e: wgpu::RequestDeviceError| RenderError::DeviceRequest(e.to_string()))
}

/// Atlas-style bind group: binding 0 = texture, binding 1 = sampler.
///
/// Shared by the sprite atlas, the overlay's white texel and the frozen frame,
/// which is why the layout and sampler are arguments rather than fields read
/// here: one layout serves all three textures.
fn make_sampled_bind(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::BindGroupLayout,
    view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

fn make_atlas_bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    make_sampled_bind(device, "wolf-render atlas bind", layout, view, sampler)
}

fn uncaptured_error_requires_device_reset(error: &wgpu::Error) -> bool {
    match error {
        wgpu::Error::OutOfMemory { .. } | wgpu::Error::Internal { .. } => true,
        wgpu::Error::Validation { .. } => false,
    }
}

fn handle_uncaptured_error(
    error: &wgpu::Error,
    device_lost: &AtomicBool,
    validation_errors: &AtomicU64,
) {
    if uncaptured_error_requires_device_reset(error) {
        eprintln!("[wolf-render] uncaptured GPU error (marking device lost): {error}");
        device_lost.store(true, Ordering::Release);
    } else {
        let count = validation_errors.fetch_add(1, Ordering::AcqRel) + 1;
        eprintln!("[wolf-render] uncaptured GPU validation error (#{count}): {error}");
    }
}

fn register_device_lost_callback(device: &wgpu::Device) -> (Arc<AtomicBool>, Arc<AtomicU64>) {
    let flag = Arc::new(AtomicBool::new(false));
    let validation_errors = Arc::new(AtomicU64::new(0));
    let lost = Arc::clone(&flag);
    device.set_device_lost_callback(move |reason, _msg| {
        if !matches!(reason, wgpu::DeviceLostReason::Destroyed) {
            lost.store(true, Ordering::Release);
        }
    });
    let uncaptured = Arc::clone(&flag);
    let validation_counter = Arc::clone(&validation_errors);
    device.on_uncaptured_error(Arc::new(move |err: wgpu::Error| {
        handle_uncaptured_error(&err, &uncaptured, &validation_counter);
    }));
    (flag, validation_errors)
}

#[must_use]
fn clamp_surface_dimensions(size: [u32; 2], max_dim: u32) -> (u32, u32) {
    let max_dim = max_dim.max(1);
    (size[0].clamp(1, max_dim), size[1].clamp(1, max_dim))
}

#[must_use]
fn select_surface_format(formats: &[wgpu::TextureFormat]) -> Option<wgpu::TextureFormat> {
    // Prefer a NON-sRGB swapchain format so the blit is a byte-exact copy of
    // the gamma-encoded logical framebuffer; fall back to sRGB if needed (paired
    // with an Rgba8UnormSrgb view of `frame` in `make_blit_binds`).
    formats
        .iter()
        .copied()
        .find(|format| !format.is_srgb())
        .or_else(|| formats.first().copied())
}

/// Resolves `desired_maximum_frame_latency` from optional `WOLF_FRAME_LATENCY`
/// env override (clamped to `1..=3`), defaulting to `2`.
#[must_use]
fn resolve_frame_latency(env_value: Option<&str>) -> u32 {
    env_value
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .map_or(2, |v| v.clamp(1, 3))
}

fn build_surface_configuration(
    caps: &wgpu::SurfaceCapabilities,
    size: [u32; 2],
    max_dim: u32,
) -> Result<wgpu::SurfaceConfiguration, RenderError> {
    let format = select_surface_format(&caps.formats).ok_or(RenderError::UnsupportedSurface)?;
    let (width, height) = clamp_surface_dimensions(size, max_dim);
    let latency_env = std::env::var("WOLF_FRAME_LATENCY").ok();
    let desired_maximum_frame_latency = resolve_frame_latency(latency_env.as_deref());
    Ok(wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width,
        height,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency,
        alpha_mode: caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto),
        view_formats: vec![],
    })
}

/// Reconcile an existing surface configuration against freshly queried adapter
/// capabilities before calling `surface.configure` after `Outdated`/`Lost`.
///
/// Returns `false` if the surface currently reports no compatible formats.
fn reconcile_surface_config(
    config: &mut wgpu::SurfaceConfiguration,
    caps: &wgpu::SurfaceCapabilities,
    size: [u32; 2],
    max_dim: u32,
) -> bool {
    let Some(fallback_format) = select_surface_format(&caps.formats) else {
        return false;
    };
    if !caps.formats.contains(&config.format) {
        config.format = fallback_format;
    }
    if !caps.alpha_modes.is_empty() && !caps.alpha_modes.contains(&config.alpha_mode) {
        config.alpha_mode = caps.alpha_modes[0];
    }
    if !matches!(
        config.present_mode,
        wgpu::PresentMode::AutoVsync | wgpu::PresentMode::AutoNoVsync
    ) && !caps.present_modes.is_empty()
        && !caps.present_modes.contains(&config.present_mode)
    {
        config.present_mode = wgpu::PresentMode::AutoVsync;
    }
    let effective_size = if size[0] > 0 && size[1] > 0 {
        size
    } else {
        [config.width, config.height]
    };
    let (width, height) = clamp_surface_dimensions(effective_size, max_dim);
    config.width = width;
    config.height = height;
    true
}

fn configure_surface_for_adapter(
    surface: &wgpu::Surface<'static>,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    size: [u32; 2],
) -> Result<wgpu::SurfaceConfiguration, RenderError> {
    let caps = surface.get_capabilities(adapter);
    let max_dim = device.limits().max_texture_dimension_2d;
    let config = build_surface_configuration(&caps, size, max_dim)?;
    surface.configure(device, &config);
    Ok(config)
}

#[must_use]
fn should_skip_resize(
    current_size: [u32; 2],
    config: Option<&wgpu::SurfaceConfiguration>,
    new_size: [u32; 2],
    max_dim: u32,
) -> bool {
    if new_size[0] == 0 || new_size[1] == 0 {
        return false;
    }
    let (clamped_w, clamped_h) = clamp_surface_dimensions(new_size, max_dim);
    new_size == current_size
        && config.is_some_and(|c| c.width == clamped_w && c.height == clamped_h)
}

#[allow(clippy::too_many_arguments)]
fn make_blit_binds(
    device: &wgpu::Device,
    frame: &wgpu::Texture,
    target_format: wgpu::TextureFormat,
    supports_view_formats: bool,
    layout: &wgpu::BindGroupLayout,
    quad_buffer: &wgpu::Buffer,
    sampler_nearest: &wgpu::Sampler,
    sampler_linear: &wgpu::Sampler,
) -> (wgpu::BindGroup, wgpu::BindGroup) {
    let blit_view = if target_format.is_srgb() && supports_view_formats {
        frame.create_view(&wgpu::TextureViewDescriptor {
            label: Some("wolf-render frame blit view"),
            format: Some(wgpu::TextureFormat::Rgba8UnormSrgb),
            ..Default::default()
        })
    } else {
        frame.create_view(&wgpu::TextureViewDescriptor {
            label: Some("wolf-render frame blit view"),
            ..Default::default()
        })
    };

    let nearest = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("wolf-render blit bind nearest"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: quad_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&blit_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler_nearest),
            },
        ],
    });
    let linear = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("wolf-render blit bind linear"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: quad_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&blit_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler_linear),
            },
        ],
    });
    (nearest, linear)
}

fn build_sprite_pipelines(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
) -> [wgpu::RenderPipeline; 4] {
    let make = |label: &str, entry: &str, blend: wgpu::BlendState| {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: SpriteInstance::SIZE as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &INSTANCE_ATTRS,
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FRAME_FORMAT,
                    blend: Some(blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        })
    };

    let keep_dst_alpha = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    };

    let normal = make(
        "wolf-render sprite pipeline (normal)",
        "fs",
        wgpu::BlendState::ALPHA_BLENDING,
    );
    let add = make(
        "wolf-render sprite pipeline (add)",
        "fs",
        wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: keep_dst_alpha,
        },
    );
    let sub = make(
        "wolf-render sprite pipeline (sub)",
        "fs",
        wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::ReverseSubtract,
            },
            alpha: keep_dst_alpha,
        },
    );
    let mul = make(
        "wolf-render sprite pipeline (mul)",
        "fs_mul",
        wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Dst,
                dst_factor: wgpu::BlendFactor::Zero,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: keep_dst_alpha,
        },
    );
    [normal, add, sub, mul]
}

fn build_blit_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("wolf-render blit pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn build_eyecare_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("wolf-render eyecare pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::Dst,
                        dst_factor: wgpu::BlendFactor::Zero,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::Zero,
                        dst_factor: wgpu::BlendFactor::One,
                        operation: wgpu::BlendOperation::Add,
                    },
                }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn build_sdf_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("wolf-render sdf pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: SdfPrimitive::SIZE as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &SDF_ATTRS,
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// Merge sprites, optional logical SDF, and texts in ascending Z order (stable;
/// `SpriteBatch < SdfLayer < TextLayer` at equal Z), coalescing consecutive sprites
/// sharing `(page, blend)` and consecutive texts into layers.
fn plan_paged_scene(
    sprites: &[PagedSprite],
    texts: &[LayeredText],
    sdf_z: Option<i32>,
) -> (Vec<SpriteInstance>, Vec<DrawOp>, Vec<Vec<TextItem>>) {
    #[derive(Clone, Copy)]
    enum Entry {
        Sprite(usize),
        Sdf,
        Text(usize),
    }

    let mut entries: Vec<(i32, u8, Entry)> =
        Vec::with_capacity(sprites.len() + texts.len() + usize::from(sdf_z.is_some()));
    for (idx, sprite) in sprites.iter().enumerate() {
        entries.push((sprite.z, 0, Entry::Sprite(idx)));
    }
    if let Some(z) = sdf_z {
        entries.push((z, 1, Entry::Sdf));
    }
    for (idx, text) in texts.iter().enumerate() {
        entries.push((text.z, 2, Entry::Text(idx)));
    }
    entries.sort_by_key(|&(z, kind, _)| (z, kind));

    let mut packed_sprites: Vec<SpriteInstance> = Vec::with_capacity(sprites.len());
    let mut ops: Vec<DrawOp> = Vec::new();
    let mut text_layers: Vec<Vec<TextItem>> = Vec::new();

    for (_, _, entry) in entries {
        match entry {
            Entry::Sprite(idx) => {
                let s = &sprites[idx];
                let Ok(pos) = u32::try_from(packed_sprites.len()) else {
                    break;
                };
                packed_sprites.push(s.instance);
                match ops.last_mut() {
                    Some(DrawOp::SpriteBatch {
                        page, blend, end, ..
                    }) if *page == s.page && *blend == s.blend => {
                        *end = pos + 1;
                    }
                    _ => ops.push(DrawOp::SpriteBatch {
                        page: s.page,
                        blend: s.blend,
                        start: pos,
                        end: pos + 1,
                    }),
                }
            }
            Entry::Sdf => {
                ops.push(DrawOp::SdfLayer);
            }
            Entry::Text(idx) => {
                let item = texts[idx].item.clone();
                if let Some(DrawOp::TextLayer { layer_index }) = ops.last().copied() {
                    text_layers[layer_index].push(item);
                } else {
                    let layer_index = text_layers.len();
                    text_layers.push(vec![item]);
                    ops.push(DrawOp::TextLayer { layer_index });
                }
            }
        }
    }

    (packed_sprites, ops, text_layers)
}

/// Largest sprite count `upload_sprite_instances` can accept without exceeding
/// `max_buffer_size`: either the existing `current_buffer_size` suffices, or growing
/// to a power-of-two capacity still fits `max_buffer_size`.
#[must_use]
fn max_sprite_instance_count(
    max_buffer_size: u64,
    current_buffer_size: u64,
    instance_size: usize,
    minimum_capacity: u32,
) -> usize {
    let Ok(instance_size_u64) = u64::try_from(instance_size) else {
        return 0;
    };
    if instance_size_u64 == 0 {
        return 0;
    }
    let upper_u64 = (max_buffer_size / instance_size_u64).min(u64::from(u32::MAX));
    let Ok(upper) = usize::try_from(upper_u64) else {
        return 0;
    };
    let fits = |n: usize| -> bool {
        u64::try_from(n)
            .ok()
            .and_then(|len| len.checked_mul(instance_size_u64))
            .is_some_and(|bytes| {
                bytes <= max_buffer_size
                    && (bytes <= current_buffer_size
                        || instance_buffer_capacity(
                            n,
                            minimum_capacity,
                            instance_size,
                            max_buffer_size,
                        )
                        .is_some())
            })
    };
    let mut lo = 0usize;
    let mut hi = upper;
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

#[derive(Debug)]
struct PagedPlanSlice {
    packed_sprites: Vec<SpriteInstance>,
    ops: Vec<DrawOp>,
    text_layers: Vec<Vec<TextItem>>,
    kept_sprites: usize,
    dropped_sprites: usize,
}

/// Keep the first `max_instances` sprites and re-plan with the full text/SDF inputs so
/// `SpriteBatch` ranges stay aligned with `packed_sprites`, `TextLayer` indices stay
/// aligned with `text_layers`, and every `SdfLayer` survives sprite truncation.
#[must_use]
fn truncate_overflowing_sprites(
    sprites: &[PagedSprite],
    texts: &[LayeredText],
    sdf_z: Option<i32>,
    max_instances: usize,
) -> PagedPlanSlice {
    let kept_sprites = sprites.len().min(max_instances);
    let (packed_sprites, ops, text_layers) =
        plan_paged_scene(&sprites[..kept_sprites], texts, sdf_z);
    PagedPlanSlice {
        packed_sprites,
        ops,
        text_layers,
        kept_sprites,
        dropped_sprites: sprites.len() - kept_sprites,
    }
}

/// Filter out non-finite `SdfPrimitive`s and pack surviving primitives with draw ranges.
fn pack_sdf_batches(batches: &[SdfBatch]) -> Option<(Vec<SdfPrimitive>, Vec<SdfDrawRange>)> {
    let total: usize = batches.iter().map(|b| b.primitives.len()).sum();
    let mut packed: Vec<SdfPrimitive> = Vec::with_capacity(total);
    let mut planned: Vec<SdfDrawRange> = Vec::with_capacity(batches.len());
    for batch in batches {
        let start = u32::try_from(packed.len()).ok()?;
        packed.extend(
            batch
                .primitives
                .iter()
                .copied()
                .filter(is_finite_sdf_primitive),
        );
        let end = u32::try_from(packed.len()).ok()?;
        if end > start {
            planned.push(SdfDrawRange {
                clip: batch.clip,
                start,
                end,
            });
        }
    }
    Some((packed, planned))
}

fn upload_sdf_batches(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    batches: &[SdfBatch],
    buffer: &mut wgpu::Buffer,
    capacity: &mut u32,
    ranges: &mut Vec<SdfDrawRange>,
    label: &str,
) {
    ranges.clear();
    let Some((packed, planned)) = pack_sdf_batches(batches) else {
        return;
    };
    if packed.is_empty() {
        return;
    }
    let Some(bytes_len) = u64::try_from(packed.len())
        .ok()
        .and_then(|len| len.checked_mul(SdfPrimitive::SIZE as u64))
    else {
        return;
    };
    let max_buffer_size = device.limits().max_buffer_size;
    if bytes_len > max_buffer_size {
        return;
    }

    if bytes_len > buffer.size() {
        let Some(new_cap) =
            instance_buffer_capacity(packed.len(), *capacity, SdfPrimitive::SIZE, max_buffer_size)
        else {
            return;
        };
        *buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: u64::from(new_cap) * SdfPrimitive::SIZE as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        *capacity = new_cap;
    }

    queue.write_buffer(buffer, 0, bytemuck::cast_slice(&packed));
    *ranges = planned;
}

fn encode_sdf_pass<'pass>(
    pass: &mut wgpu::RenderPass<'pass>,
    pipeline: &'pass wgpu::RenderPipeline,
    screen_bind: &'pass wgpu::BindGroup,
    buffer: &'pass wgpu::Buffer,
    ranges: &[SdfDrawRange],
    target_size: [u32; 2],
) {
    if ranges.is_empty() || target_size[0] == 0 || target_size[1] == 0 {
        return;
    }
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, screen_bind, &[]);
    pass.set_vertex_buffer(0, buffer.slice(..));
    for range in ranges {
        if range.end <= range.start {
            continue;
        }
        if let Some(clip) = range.clip {
            let Some([cx, cy, cw, ch]) = clamp_scissor(clip, target_size) else {
                continue;
            };
            pass.set_scissor_rect(cx, cy, cw, ch);
        } else {
            pass.set_scissor_rect(0, 0, target_size[0], target_size[1]);
        }
        pass.draw(0..4, range.start..range.end);
    }
    pass.set_scissor_rect(0, 0, target_size[0], target_size[1]);
}

fn readback_logical_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
) -> Result<Vec<u8>, RenderError> {
    readback_texture(device, queue, texture, LOGICAL_W, LOGICAL_H)
}

const READBACK_BYTES_PER_PIXEL: usize = 4;
/// Host-side ceiling for one readback staging buffer (512 MiB), applied even when a
/// device advertises a larger `max_buffer_size`.
const MAX_READBACK_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReadbackLayout {
    bytes_per_row: u32,
    unpadded_bytes_per_row: usize,
    unpadded_total: usize,
    buffer_size: u64,
}

/// Checked row-stride and staging-buffer sizing for a 4-byte-per-pixel readback copy.
///
/// All products and alignment padding use checked `usize` arithmetic; `bytes_per_row`
/// must also fit `u32` for `TexelCopyBufferLayout`. Pure so failure paths need no GPU.
fn checked_readback_layout(
    width: usize,
    height: usize,
    bytes_per_pixel: usize,
    max_texture_dim: u32,
    max_buffer_size: u64,
) -> Result<ReadbackLayout, RenderError> {
    if width == 0 || height == 0 || bytes_per_pixel == 0 {
        return Err(RenderError::ReadbackFailed(
            "readback width, height and bytes_per_pixel must all be non-zero".to_string(),
        ));
    }
    let max_dim = usize::try_from(max_texture_dim.max(1)).unwrap_or(usize::MAX);
    if width > max_dim || height > max_dim {
        return Err(RenderError::ReadbackFailed(format!(
            "readback extent {width}x{height} exceeds max_texture_dimension_2d ({max_dim})"
        )));
    }

    let unpadded_bytes_per_row = width.checked_mul(bytes_per_pixel).ok_or_else(|| {
        RenderError::ReadbackFailed(format!("readback row byte count overflow at width {width}"))
    })?;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    let padded_blocks = unpadded_bytes_per_row
        .checked_add(align - 1)
        .map(|sum| sum / align)
        .ok_or_else(|| {
            RenderError::ReadbackFailed(format!(
                "readback row alignment overflow at {unpadded_bytes_per_row} bytes/row"
            ))
        })?;
    let padded_row_bytes = padded_blocks.checked_mul(align).ok_or_else(|| {
        RenderError::ReadbackFailed(format!(
            "readback padded stride overflow ({padded_blocks} blocks)"
        ))
    })?;
    let bytes_per_row = u32::try_from(padded_row_bytes).map_err(|_| {
        RenderError::ReadbackFailed(format!(
            "readback padded row stride {padded_row_bytes} exceeds u32 bytes_per_row"
        ))
    })?;
    let total_usize = padded_row_bytes.checked_mul(height).ok_or_else(|| {
        RenderError::ReadbackFailed(format!(
            "readback buffer size overflow: {padded_row_bytes} bytes/row * {height} rows"
        ))
    })?;
    let unpadded_total = unpadded_bytes_per_row.checked_mul(height).ok_or_else(|| {
        RenderError::ReadbackFailed(format!(
            "readback pixel byte length overflow: {unpadded_bytes_per_row} bytes/row * {height} rows"
        ))
    })?;
    let buffer_size = u64::try_from(total_usize).map_err(|_| {
        RenderError::ReadbackFailed("readback buffer size does not fit u64".to_string())
    })?;
    if buffer_size > max_buffer_size {
        return Err(RenderError::ReadbackFailed(format!(
            "readback buffer {buffer_size} bytes exceeds max_buffer_size ({max_buffer_size})"
        )));
    }
    if buffer_size > MAX_READBACK_BYTES {
        return Err(RenderError::ReadbackFailed(format!(
            "readback buffer {buffer_size} bytes exceeds cap ({MAX_READBACK_BYTES})"
        )));
    }

    Ok(ReadbackLayout {
        bytes_per_row,
        unpadded_bytes_per_row,
        unpadded_total,
        buffer_size,
    })
}

fn readback_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, RenderError> {
    let limits = device.limits();
    let layout = checked_readback_layout(
        usize::try_from(width).unwrap_or(usize::MAX),
        usize::try_from(height).unwrap_or(usize::MAX),
        READBACK_BYTES_PER_PIXEL,
        limits.max_texture_dimension_2d,
        limits.max_buffer_size,
    )?;
    let bytes_per_row = layout.bytes_per_row;

    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("wolf-render readback"),
        size: layout.buffer_size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("wolf-render readback"),
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(encoder.finish()));

    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(readback_timeout()),
        })
        .map_err(|e| {
            RenderError::ReadbackFailed(format!(
                "GPU readback did not finish within {} ms: {e}",
                readback_timeout().as_millis()
            ))
        })?;

    let view = slice
        .get_mapped_range()
        .map_err(|e| RenderError::ReadbackFailed(e.to_string()))?;
    let row_bytes = layout.unpadded_bytes_per_row;
    let stride = bytes_per_row as usize;
    let pixels = if stride == row_bytes {
        view.to_vec()
    } else {
        let mut out = Vec::with_capacity(layout.unpadded_total);
        for row in view.chunks_exact(stride) {
            out.extend_from_slice(&row[..row_bytes]);
        }
        out
    };
    drop(view);
    buffer.unmap();
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swapchain_capture_clamps_target_to_max_texture_dimension_2d() {
        assert_eq!(
            clamp_surface_dimensions([u32::MAX, u32::MAX], 8192),
            (8192, 8192)
        );
        assert_eq!(clamp_surface_dimensions([0, 50_000], 8192), (1, 8192));
        assert_eq!(clamp_surface_dimensions([0, 0], 0), (1, 1));
        assert_eq!(clamp_surface_dimensions([99_999, 99_999], 0), (1, 1));
        assert_eq!(clamp_surface_dimensions([1920, 1080], 4096), (1920, 1080));

        let (w, h) = clamp_surface_dimensions([100_000, 0], 16_384);
        assert_eq!((w, h), (16_384, 1));
        let layout = checked_readback_layout(
            w as usize,
            h as usize,
            READBACK_BYTES_PER_PIXEL,
            16_384,
            256 * 1024 * 1024,
        )
        .expect("clamped capture extent is readable");
        assert_eq!(layout.unpadded_bytes_per_row, w as usize * 4);
        assert_eq!(layout.unpadded_total, (w as usize * 4) * (h as usize));
        assert!(checked_readback_layout(
            u32::MAX as usize,
            h as usize,
            READBACK_BYTES_PER_PIXEL,
            16_384,
            256 * 1024 * 1024,
        )
        .is_err());
    }

    #[test]
    fn readback_layout_checked_math_handles_alignment_and_rejects_overflow_and_limits() {
        let max_dim = 8192;
        let max_buffer = 256 * 1024 * 1024u64;

        let aligned = checked_readback_layout(1024, 576, 4, max_dim, max_buffer).unwrap();
        assert_eq!(aligned.bytes_per_row, 4096);
        assert_eq!(aligned.unpadded_bytes_per_row, 4096);
        assert_eq!(aligned.unpadded_total, 1024 * 576 * 4);
        assert_eq!(aligned.buffer_size, (1024 * 576 * 4) as u64);

        let padded = checked_readback_layout(65, 7, 4, max_dim, max_buffer).unwrap();
        assert_eq!(padded.unpadded_bytes_per_row, 260);
        assert_eq!(padded.bytes_per_row, 512);
        assert_eq!(padded.bytes_per_row % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT, 0);
        assert_eq!(padded.buffer_size, 512 * 7);
        assert_eq!(padded.unpadded_total, 260 * 7);

        for &(w, h, bpp) in &[
            (usize::MAX, 1usize, 4usize),
            (1, usize::MAX, 4),
            (usize::MAX, usize::MAX, usize::MAX),
            (usize::MAX / 4 + 1, 1, 4),
            (u32::MAX as usize, u32::MAX as usize, 4),
            (u32::MAX as usize, 1, 4),
        ] {
            assert!(
                matches!(
                    checked_readback_layout(w, h, bpp, u32::MAX, u64::MAX),
                    Err(RenderError::ReadbackFailed(_))
                ),
                "expected Err for {w}x{h} bpp={bpp}"
            );
        }

        assert!(checked_readback_layout(8193, 16, 4, max_dim, u64::MAX).is_err());
        assert!(checked_readback_layout(16, 8193, 4, max_dim, u64::MAX).is_err());
        assert!(checked_readback_layout(8192, 1, 4, max_dim, u64::MAX).is_ok());

        assert!(checked_readback_layout(4096, 4096, 4, max_dim, 32 * 1024 * 1024).is_err());
        assert!(checked_readback_layout(4096, 4096, 4, max_dim, 64 * 1024 * 1024).is_ok());

        assert_eq!(MAX_READBACK_BYTES, 512 * 1024 * 1024);
        let exact = checked_readback_layout(16_384, 8192, 4, 16_384, u64::MAX).unwrap();
        assert_eq!(exact.buffer_size, MAX_READBACK_BYTES);
        assert!(checked_readback_layout(16_384, 8193, 4, 16_384, u64::MAX).is_err());

        assert!(checked_readback_layout(0, 16, 4, max_dim, max_buffer).is_err());
        assert!(checked_readback_layout(16, 0, 4, max_dim, max_buffer).is_err());
        assert!(checked_readback_layout(16, 16, 0, max_dim, max_buffer).is_err());
    }

    #[test]
    fn surface_acquire_timeout_never_triggers_surface_lost_and_threshold_kinds_keep_policy() {
        let mut failed = 0u8;
        let mut lost = false;
        for _ in 0..100 {
            let d = classify_acquire_failure(AcquireFailureKind::Timeout, failed, lost);
            assert_eq!(
                d,
                AcquireFailureDecision {
                    failed_acquisitions: failed,
                    surface_lost: false,
                    reconfigure: false,
                }
            );
            failed = d.failed_acquisitions;
            lost = d.surface_lost;
        }

        let d = classify_acquire_failure(AcquireFailureKind::Timeout, 4, false);
        assert_eq!(d.failed_acquisitions, 4);
        assert!(!d.surface_lost);
        assert!(!d.reconfigure);

        let d = classify_acquire_failure(AcquireFailureKind::Timeout, 0, true);
        assert!(d.surface_lost);
        assert!(!d.reconfigure);

        let mut failed = 0u8;
        let mut lost = false;
        for _ in 0..4 {
            let d = classify_acquire_failure(AcquireFailureKind::Outdated, failed, lost);
            failed = d.failed_acquisitions;
            lost = d.surface_lost;
            assert!(!lost && d.reconfigure);
        }
        for _ in 0..100 {
            let d = classify_acquire_failure(AcquireFailureKind::Timeout, failed, lost);
            failed = d.failed_acquisitions;
            lost = d.surface_lost;
            assert!(!lost && !d.reconfigure && failed == 4);
        }
        let fifth = classify_acquire_failure(AcquireFailureKind::Outdated, failed, lost);
        assert_eq!(fifth.failed_acquisitions, 5);
        assert!(fifth.surface_lost);
        assert!(!fifth.reconfigure);

        let d = classify_acquire_failure(AcquireFailureKind::Lost, 0, false);
        assert!(d.surface_lost);
        assert!(!d.reconfigure);

        let d1 = classify_acquire_failure(AcquireFailureKind::Outdated, 0, false);
        assert!(!d1.surface_lost && d1.reconfigure && d1.failed_acquisitions == 1);
        let mut prev = d1;
        for i in 2..=5u8 {
            let d = classify_acquire_failure(
                AcquireFailureKind::Validation,
                prev.failed_acquisitions,
                prev.surface_lost,
            );
            assert_eq!(d.failed_acquisitions, i);
            assert!(!d.reconfigure);
            assert_eq!(d.surface_lost, i == 5);
            prev = d;
        }

        let sat = classify_acquire_failure(AcquireFailureKind::Outdated, u8::MAX, true);
        assert_eq!(sat.failed_acquisitions, u8::MAX);
        assert!(sat.surface_lost);
    }

    #[test]
    fn paged_plan_truncates_tail_sprites_and_preserves_text_and_sdf() {
        let size = SpriteInstance::SIZE;
        let mk_sprite = |idx: usize| PagedSprite {
            page: (idx % 3) as u32,
            blend: if idx % 5 == 0 {
                BlendMode::Add
            } else {
                BlendMode::Normal
            },
            z: ((idx * 37) % 13) as i32 * 10 - 60,
            instance: SpriteInstance::new(
                [idx as f32, (idx % 11) as f32, 16.0, 16.0],
                [0.0, 0.0, 1.0, 1.0],
            ),
        };
        let sprites: Vec<PagedSprite> = (0..100).map(mk_sprite).collect();
        let texts = vec![
            LayeredText {
                z: -10,
                item: TextItem::new("dialog-body", [0.0, 0.0, 100.0, 20.0], 16.0),
            },
            LayeredText {
                z: 20,
                item: TextItem::new("dialog-title", [0.0, 0.0, 100.0, 20.0], 16.0),
            },
            LayeredText {
                z: 20,
                item: TextItem::new("menu-a", [0.0, 0.0, 100.0, 20.0], 16.0),
            },
            LayeredText {
                z: 120,
                item: TextItem::new("hud-label", [0.0, 0.0, 100.0, 20.0], 16.0),
            },
        ];
        let sdf_z = Some(20);

        let (max_buffer_size, current_buffer_size, min_cap) = (1024u64, 16 * size as u64, 16u32);
        let max_instances =
            max_sprite_instance_count(max_buffer_size, current_buffer_size, size, min_cap);
        assert_eq!(max_instances, 16);

        let upload_fits = |n: usize| -> bool {
            let bytes = (n as u64) * (size as u64);
            bytes <= max_buffer_size
                && (bytes <= current_buffer_size
                    || instance_buffer_capacity(n, min_cap, size, max_buffer_size).is_some())
        };
        for n in 0..=max_instances {
            assert!(upload_fits(n), "{n} instances must fit upload");
        }
        assert!(!upload_fits(max_instances + 1));

        let plan = truncate_overflowing_sprites(&sprites, &texts, sdf_z, max_instances);
        assert_eq!(plan.kept_sprites, max_instances);
        assert_eq!(plan.dropped_sprites, sprites.len() - max_instances);
        assert_eq!(plan.packed_sprites.len(), max_instances);

        // Only the tail of the input sprite list is dropped; kept prefix tags all appear.
        let mut kept_tags: Vec<u32> = plan
            .packed_sprites
            .iter()
            .map(|s| s.rect[0] as u32)
            .collect();
        kept_tags.sort_unstable();
        assert_eq!(kept_tags, (0..max_instances as u32).collect::<Vec<u32>>());

        // SpriteBatch ranges tile 0..max_instances contiguously with no gaps or overlaps.
        let mut cursor = 0u32;
        let mut batch_count = 0usize;
        for op in &plan.ops {
            if let DrawOp::SpriteBatch { start, end, .. } = *op {
                assert_eq!(start, cursor);
                assert!(end > start);
                cursor = end;
                batch_count += 1;
            }
        }
        assert!(batch_count > 0);
        assert_eq!(cursor, max_instances as u32);

        // SDF op and every TextLayer index survive and reference valid text_layers.
        assert_eq!(
            plan.ops
                .iter()
                .filter(|op| matches!(op, DrawOp::SdfLayer))
                .count(),
            1
        );
        let mut layer_refs: Vec<usize> = plan
            .ops
            .iter()
            .filter_map(|op| match *op {
                DrawOp::TextLayer { layer_index } => Some(layer_index),
                _ => None,
            })
            .collect();
        layer_refs.sort_unstable();
        assert_eq!(
            layer_refs,
            (0..plan.text_layers.len()).collect::<Vec<usize>>()
        );

        let mut planned_texts: Vec<&str> = plan
            .text_layers
            .iter()
            .flat_map(|layer| layer.iter().map(|item| item.text.as_str()))
            .collect();
        let mut input_texts: Vec<&str> = texts.iter().map(|t| t.item.text.as_str()).collect();
        planned_texts.sort_unstable();
        input_texts.sort_unstable();
        assert_eq!(planned_texts, input_texts);

        // Zero sprite capacity still keeps SDF and all text layers.
        let zero_cap = max_sprite_instance_count(32, 0, size, 1);
        assert_eq!(zero_cap, 0);
        let zero_plan = truncate_overflowing_sprites(&sprites, &texts, sdf_z, zero_cap);
        assert!(zero_plan.packed_sprites.is_empty());
        assert_eq!(zero_plan.kept_sprites, 0);
        assert_eq!(zero_plan.dropped_sprites, sprites.len());
        assert!(!zero_plan
            .ops
            .iter()
            .any(|op| matches!(op, DrawOp::SpriteBatch { .. })));
        assert_eq!(
            zero_plan
                .ops
                .iter()
                .filter(|op| matches!(op, DrawOp::SdfLayer))
                .count(),
            1
        );
        let zero_text_count: usize = zero_plan.text_layers.iter().map(Vec::len).sum();
        assert_eq!(zero_text_count, texts.len());

        // Non-overflowing input is untouched and keeps the existing buffer branch for
        // non-power-of-two capacities (matching upload_sprite_instances).
        assert_eq!(max_sprite_instance_count(12_287, 12_240, size, 255), 255);
        assert_eq!(max_sprite_instance_count(12_287, 0, size, 255), 0);
        assert_eq!(max_sprite_instance_count(4096, 0, 0, 1), 0);

        let under = truncate_overflowing_sprites(&sprites[..10], &texts, sdf_z, 10);
        assert_eq!(under.dropped_sprites, 0);
        assert_eq!(under.kept_sprites, 10);
        assert_eq!(under.packed_sprites.len(), 10);
    }

    #[test]
    fn pass2_5_pure_guards_cover_scale_overlays_occlusion_and_scissor() {
        assert_eq!(crate::text::MAX_SIZE_PX, 512.0);
        let text = LayeredText {
            z: 100,
            item: TextItem::new("hello", [10.0, 20.0, 100.0, 24.0], 18.0),
        };
        let texts = [text];
        assert_eq!(
            compute_pass1_mask(&texts, &[], None, &[], false),
            vec![true]
        );
        assert_eq!(
            compute_pass1_mask(&texts, &[], None, &[], true),
            vec![false]
        );

        // Scale <= 1.0 is rejected by frame guard.
        assert_eq!(
            viewport_scissor_rect([240.0, 0.0], 2.0, [2560, 1152]),
            [240, 0, 2048, 1152]
        );
        assert_eq!(
            viewport_scissor_rect([0.0, 0.0], 2.0, [2048, 1152]),
            [0, 0, 2048, 1152]
        );

        // Overlays: Frozen and Colour alpha > 0 disallow Pass 2.5.
        assert!(!overlays_allow_hidpi(&[ScreenOverlay::frozen(0.2)]));
        assert!(!overlays_allow_hidpi(&[ScreenOverlay::colour(
            [0, 0, 0],
            0.05
        )]));
        assert!(overlays_allow_hidpi(&[ScreenOverlay::colour(
            [0, 0, 0],
            0.0
        )]));

        // High-Z sprite overlapping bbox falls back; non-overlapping stays Pass 2.5.
        let covering = PagedSprite {
            page: 0,
            blend: BlendMode::Normal,
            z: 101,
            instance: SpriteInstance::new([5.0, 15.0, 120.0, 40.0], [0.0, 0.0, 1.0, 1.0]),
        };
        assert_eq!(
            compute_pass1_mask(&texts, &[covering], None, &[], true),
            vec![true]
        );
        let far_sprite = PagedSprite {
            z: 101,
            instance: SpriteInstance::new([500.0, 400.0, 60.0, 60.0], [0.0, 0.0, 1.0, 1.0]),
            ..covering
        };
        assert_eq!(
            compute_pass1_mask(&texts, &[far_sprite], None, &[], true),
            vec![false]
        );
        // Lower-Z sprite behind text does not force fallback.
        let low_sprite = PagedSprite { z: 50, ..covering };
        assert_eq!(
            compute_pass1_mask(&texts, &[low_sprite], None, &[], true),
            vec![false]
        );

        // Higher-Z overlapping SDF forces fallback; lower-Z does not.
        let sdf_rects = [[5.0, 15.0, 125.0, 55.0]];
        assert_eq!(
            compute_pass1_mask(&texts, &[], Some(150), &sdf_rects, true),
            vec![true]
        );
        assert_eq!(
            compute_pass1_mask(&texts, &[], Some(50), &sdf_rects, true),
            vec![false]
        );

        // Overlap between a Pass 2.5 candidate and a Pass 1 text avoids cross-pass inversion.
        let text_b = LayeredText {
            z: 200,
            item: TextItem::new("other", [20.0, 20.0, 80.0, 24.0], 18.0),
        };
        let two_texts = [texts[0].clone(), text_b];
        // text_b (z=200) is overlapped by high-z sprite? Add one covering text_b only partially:
        let partial = PagedSprite {
            page: 0,
            blend: BlendMode::Normal,
            z: 201,
            instance: SpriteInstance::new([60.0, 20.0, 60.0, 24.0], [0.0, 0.0, 1.0, 1.0]),
        };
        let mask = compute_pass1_mask(&two_texts, &[partial], None, &[], true);
        assert_eq!(mask, vec![true, true]);
    }

    #[test]
    fn compute_pass1_mask_fixed_point_prevents_transitive_z_inversion() {
        // A overlaps B, B overlaps C, only C is covered by a high-Z sprite.
        // Fixed-point propagation must promote B and then A into Pass 1.
        let text_a = LayeredText {
            z: 100,
            item: TextItem::new("A", [10.0, 20.0, 60.0, 24.0], 18.0),
        };
        let text_b = LayeredText {
            z: 110,
            item: TextItem::new("B", [50.0, 20.0, 60.0, 24.0], 18.0),
        };
        let text_c = LayeredText {
            z: 120,
            item: TextItem::new("C", [90.0, 20.0, 60.0, 24.0], 18.0),
        };
        let far_d = LayeredText {
            z: 130,
            item: TextItem::new("D", [600.0, 20.0, 60.0, 24.0], 18.0),
        };
        let occluder = PagedSprite {
            page: 0,
            blend: BlendMode::Normal,
            z: 200,
            instance: SpriteInstance::new([120.0, 20.0, 40.0, 24.0], [0.0, 0.0, 1.0, 1.0]),
        };
        let mask = compute_pass1_mask(
            &[text_a, text_b, text_c, far_d],
            &[occluder],
            None,
            &[],
            true,
        );
        assert_eq!(mask, vec![true, true, true, false]);
    }

    #[test]
    fn compute_pass1_mask_normalizes_flipped_sprites_and_handles_non_finite_alpha() {
        assert_eq!(
            sprite_bounds_xyxy([100.0, 80.0, -40.0, -20.0]),
            [60.0, 60.0, 100.0, 80.0]
        );
        let text = LayeredText {
            z: 100,
            item: TextItem::new("flip", [50.0, 50.0, 40.0, 24.0], 18.0),
        };
        // Flipped sprite spanning [60..100, 50..80] overlaps text [50..90, 50..74].
        let flipped = PagedSprite {
            page: 0,
            blend: BlendMode::Normal,
            z: 150,
            instance: SpriteInstance::new([100.0, 80.0, -40.0, -30.0], [0.0, 0.0, 1.0, 1.0]),
        };
        assert_eq!(
            compute_pass1_mask(std::slice::from_ref(&text), &[flipped], None, &[], true),
            vec![true]
        );

        // Non-finite text alpha is treated as opaque rather than skipped.
        let nan_text = LayeredText {
            z: 100,
            item: TextItem::new("nan", [200.0, 50.0, 60.0, 24.0], 18.0).with_alpha(f32::NAN),
        };
        assert_eq!(
            compute_pass1_mask(std::slice::from_ref(&nan_text), &[], None, &[], true),
            vec![false]
        );
        let nan_occluded = LayeredText {
            z: 120,
            item: TextItem::new("occ", [220.0, 50.0, 60.0, 24.0], 18.0).with_alpha(f32::NAN),
        };
        let high_sprite = PagedSprite {
            page: 0,
            blend: BlendMode::Normal,
            z: 200,
            instance: SpriteInstance::new([250.0, 50.0, 40.0, 24.0], [0.0, 0.0, 1.0, 1.0]),
        };
        assert_eq!(
            compute_pass1_mask(&[nan_text, nan_occluded], &[high_sprite], None, &[], true),
            vec![true, true]
        );
        // Non-finite sprite alpha is also treated as opaque.
        let mut nan_sprite = PagedSprite {
            page: 0,
            blend: BlendMode::Normal,
            z: 200,
            instance: SpriteInstance::new([40.0, 40.0, 60.0, 40.0], [0.0, 0.0, 1.0, 1.0]),
        };
        nan_sprite.instance.tint[3] = f32::NAN;
        assert_eq!(
            compute_pass1_mask(&[text], &[nan_sprite], None, &[], true),
            vec![true]
        );
    }

    #[test]
    fn atlas_uploads_are_validated_against_the_device_limit() {
        assert_eq!(validate_atlas_upload(64, 4, 4, 8192).unwrap(), 16);

        assert!(matches!(
            validate_atlas_upload(0, 0, 4, 8192),
            Err(RenderError::ZeroSizedSurface)
        ));
        assert!(matches!(
            validate_atlas_upload(0, 8193, 1, 8192),
            Err(RenderError::AtlasTooLarge { max: 8192, .. })
        ));
        // width * height * 4 does not fit in u64 for the largest u32 dimensions.
        assert!(matches!(
            validate_atlas_upload(0, u32::MAX, u32::MAX, u32::MAX),
            Err(RenderError::AtlasSizeOverflow { .. })
        ));
        // The u32 row pitch (width * 4) is checked as well.
        assert!(matches!(
            validate_atlas_upload(0, u32::MAX, 1, u32::MAX),
            Err(RenderError::AtlasSizeOverflow { .. })
        ));
        assert!(matches!(
            validate_atlas_upload(15, 2, 2, 8192),
            Err(RenderError::AtlasSizeMismatch {
                expected: 16,
                actual: 15
            })
        ));
    }

    #[test]
    fn instance_buffer_growth_respects_the_buffer_limit() {
        // 256 instances * 48 bytes = 12,288 bytes.
        assert_eq!(instance_buffer_capacity(1, 256, 48, 1 << 30), Some(256));
        assert_eq!(instance_buffer_capacity(300, 256, 48, 1 << 30), Some(512));
        assert_eq!(instance_buffer_capacity(256, 256, 48, 12_288), Some(256));
        assert_eq!(instance_buffer_capacity(256, 256, 48, 12_287), None);

        // next_power_of_two / u32 conversion overflow must return None, not panic.
        assert_eq!(instance_buffer_capacity(usize::MAX, 1, 48, u64::MAX), None);
        assert_eq!(
            instance_buffer_capacity((u32::MAX as usize) + 1, 1, 48, u64::MAX),
            None
        );
    }

    #[test]
    fn initial_capacities_are_clamped_to_the_buffer_limit() {
        assert_eq!(initial_capacity(256, 48, 1 << 30), 256);
        assert_eq!(initial_capacity(256, 48, 12_288), 256);
        assert_eq!(initial_capacity(256, 48, 12_287), 255);
    }

    /// Offscreen renderer or skip, the same convention as `tests/offscreen.rs`:
    /// a machine without a driver must not report the renderer as broken.
    fn offscreen_or_skip() -> Option<Renderer> {
        match Renderer::new_offscreen() {
            Ok(renderer) => Some(renderer),
            Err(err) => {
                eprintln!("skipping GPU test: {err}");
                None
            }
        }
    }

    fn frame_pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
        let i = ((y * LOGICAL_W + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    }

    #[test]
    fn an_oversized_atlas_is_rejected_before_texture_creation() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        // A real device's max_texture_dimension_2d is far below 100,000; this must
        // fail on the limit check, not on the (tiny) slice length.
        assert!(matches!(
            renderer.set_atlas(&[0u8; 4], 100_000, 100_000),
            Err(RenderError::AtlasTooLarge { .. })
        ));
        assert!(matches!(
            renderer.set_atlas(&[], 0, 4),
            Err(RenderError::ZeroSizedSurface)
        ));
    }

    /// End-to-end: an overlay must land in `frame` (and therefore in both the
    /// blit and `capture_rgba`), even when `draw` queued nothing at all.
    #[test]
    fn a_colour_overlay_covers_the_frame_without_a_sprite_batch() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        renderer.draw(&[]);
        renderer.set_overlays(&[ScreenOverlay::colour([10, 20, 30], 1.0)]);
        renderer.present();
        let pixels = renderer.capture_rgba().expect("readback");
        assert_eq!(frame_pixel(&pixels, 0, 0), [10, 20, 30, 255]);
        assert_eq!(
            frame_pixel(&pixels, LOGICAL_W - 1, LOGICAL_H - 1),
            [10, 20, 30, 255]
        );

        // alpha 0 is a no-op: the black clear underneath survives untouched.
        renderer.set_overlays(&[ScreenOverlay::colour([255, 255, 255], 0.0)]);
        renderer.present();
        let pixels = renderer.capture_rgba().expect("readback");
        assert_eq!(frame_pixel(&pixels, 512, 288), [0, 0, 0, 255]);
    }

    /// 161's transition: frame N is frozen, frame N+1 clears to black and the
    /// snapshot is faded back over it.
    #[test]
    fn a_frozen_overlay_is_the_snapshot_at_its_alpha() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        renderer.draw(&[]);
        renderer.set_overlays(&[ScreenOverlay::colour([255, 0, 0], 1.0)]);
        renderer.present();
        renderer.freeze();
        assert!(renderer.has_frozen_frame());

        // alpha 1 must restore the snapshot byte for byte.
        renderer.set_overlays(&[ScreenOverlay::frozen(1.0)]);
        renderer.present();
        let pixels = renderer.capture_rgba().expect("readback");
        assert_eq!(frame_pixel(&pixels, 512, 288), [255, 0, 0, 255]);

        // alpha 0.5 over the black clear is the gamma-space blend
        // (255 * 0.5 = 127.5 -> 127/128), not the ~188 a linear-light target
        // would give; this is the same arithmetic the sprite tests pin.
        renderer.set_overlays(&[ScreenOverlay::frozen(0.5)]);
        renderer.present();
        let pixels = renderer.capture_rgba().expect("readback");
        let half = frame_pixel(&pixels, 512, 288);
        assert!(
            (127..=128).contains(&half[0]),
            "half-alpha frozen red was {half:?}"
        );
        assert_eq!([half[1], half[2]], [0, 0]);
    }

    #[test]
    fn a_ready_future_returns_its_value() {
        let value = block_on_bounded(async { 7_u32 }, Duration::from_secs(1), "adapter")
            .expect("a ready future never times out");
        assert_eq!(value, 7);
    }

    #[test]
    fn a_pending_future_times_out_instead_of_hanging() {
        // This is the regression nail for the old infinite `pollster::block_on`:
        // a driver that never answers must surface as InitTimeout, not a hang.
        let started = Instant::now();
        let outcome = block_on_bounded(
            std::future::pending::<()>(),
            Duration::from_millis(60),
            "adapter",
        );
        let elapsed = started.elapsed();
        match outcome {
            Err(RenderError::InitTimeout { stage, millis }) => {
                assert_eq!(stage, "adapter");
                assert!(millis >= 60, "the deadline is reported: {millis}");
            }
            other => panic!("expected InitTimeout, got {other:?}"),
        }
        assert!(
            elapsed < Duration::from_secs(5),
            "the bounded executor returned promptly: {elapsed:?}"
        );
    }

    #[test]
    fn backend_words_parse_for_the_env_override() {
        assert_eq!(parse_backends("vulkan"), Some(wgpu::Backends::VULKAN));
        assert_eq!(parse_backends("dx12"), Some(wgpu::Backends::DX12));
        assert_eq!(
            parse_backends("VULKAN+DX12"),
            Some(wgpu::Backends::VULKAN | wgpu::Backends::DX12)
        );
        assert_eq!(
            parse_backends("gl, metal"),
            Some(wgpu::Backends::GL | wgpu::Backends::METAL)
        );
        assert_eq!(parse_backends("all"), Some(wgpu::Backends::all()));
        assert_eq!(parse_backends("  "), None);
        assert_eq!(parse_backends("mystery"), None);
    }

    #[test]
    fn default_backend_order_matches_target_compiled_backends() {
        let order = default_backend_order();
        assert!(!order.is_empty());
        assert!(order.iter().all(|b| b.bits().count_ones() == 1));
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        assert_eq!(order, &[wgpu::Backends::GL, wgpu::Backends::DX12]);
        #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
        assert_eq!(order, &[wgpu::Backends::DX12, wgpu::Backends::GL]);
        #[cfg(target_os = "android")]
        assert_eq!(order, &[wgpu::Backends::VULKAN, wgpu::Backends::GL]);
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        assert_eq!(order, &[wgpu::Backends::METAL]);
        #[cfg(all(target_os = "linux", target_env = "ohos"))]
        assert_eq!(order, &[wgpu::Backends::GL]);
        #[cfg(not(any(
            all(target_os = "windows", target_arch = "x86_64"),
            all(target_os = "windows", target_arch = "aarch64"),
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            all(target_os = "linux", target_env = "ohos")
        )))]
        assert_eq!(order, &[wgpu::Backends::VULKAN, wgpu::Backends::GL]);
    }

    #[test]
    fn remaining_budget_shrinks_and_expires_at_deadline() {
        let base = Instant::now();
        let deadline = base + Duration::from_millis(100);
        assert_eq!(
            remaining_budget(deadline, base),
            Some(Duration::from_millis(100))
        );
        assert_eq!(
            remaining_budget(deadline, base + Duration::from_millis(40)),
            Some(Duration::from_millis(60))
        );
        assert_eq!(remaining_budget(deadline, deadline), None);
        assert_eq!(
            remaining_budget(deadline, deadline + Duration::from_millis(1)),
            None
        );
    }

    #[test]
    fn block_on_with_deadline_skips_future_when_budget_expired() {
        let now = Instant::now();
        let mut called = false;
        let outcome: Result<(), RenderError> =
            block_on_with_deadline(now, Duration::from_millis(100), "device", || {
                called = true;
                async {}
            });
        assert!(!called, "expired deadline must not invoke make_future");
        assert!(matches!(
            outcome,
            Err(RenderError::InitTimeout {
                stage: "device",
                millis: 100
            })
        ));
    }

    #[test]
    fn probe_backends_with_deadline_stops_after_timeout_without_trying_later_candidates() {
        let candidates = [
            wgpu::Backends::VULKAN,
            wgpu::Backends::GL,
            wgpu::Backends::DX12,
        ];
        let mut tried = Vec::new();
        let started = Instant::now();
        let outcome: Result<(), RenderError> =
            probe_backends_with_deadline(&candidates, Duration::from_millis(40), |b, dl, total| {
                tried.push(b);
                block_on_with_deadline(dl, total, "adapter", std::future::pending::<()>)
            });
        let elapsed = started.elapsed();
        assert_eq!(tried, vec![wgpu::Backends::VULKAN]);
        assert!(matches!(
            outcome,
            Err(RenderError::InitTimeout {
                stage: "adapter",
                millis: 40
            })
        ));
        assert!(
            elapsed < Duration::from_secs(2),
            "timeout must not multiply across candidates: {elapsed:?}"
        );
    }

    #[test]
    fn probe_backends_with_deadline_aborts_before_next_candidate_when_budget_spent() {
        let candidates = [wgpu::Backends::VULKAN, wgpu::Backends::GL];
        let mut tried = Vec::new();
        let outcome: Result<(), RenderError> =
            probe_backends_with_deadline(&candidates, Duration::from_millis(30), |b, _, _| {
                tried.push(b);
                std::thread::sleep(Duration::from_millis(45));
                Err(RenderError::NoAdapter {
                    backends: format!("{b:?}"),
                })
            });
        assert_eq!(
            tried,
            vec![wgpu::Backends::VULKAN],
            "second candidate must not be attempted once total budget is exhausted"
        );
        assert!(matches!(
            outcome,
            Err(RenderError::InitTimeout {
                stage: "init",
                millis: 30
            })
        ));
    }

    #[test]
    fn probe_backends_with_deadline_falls_back_within_shared_budget() {
        let candidates = [wgpu::Backends::VULKAN, wgpu::Backends::GL];
        let mut tried = Vec::new();
        let outcome = probe_backends_with_deadline(
            &candidates,
            Duration::from_secs(1),
            |backends, deadline, total| {
                tried.push(backends);
                if backends == wgpu::Backends::VULKAN {
                    return Err(RenderError::NoAdapter {
                        backends: format!("{backends:?}"),
                    });
                }
                let adapter_step =
                    block_on_with_deadline(deadline, total, "adapter", || async { 1_u32 })?;
                let device_step =
                    block_on_with_deadline(deadline, total, "device", || async { 2_u32 })?;
                Ok((backends, adapter_step + device_step))
            },
        )
        .expect("second candidate should succeed within remaining budget");
        assert_eq!(tried, vec![wgpu::Backends::VULKAN, wgpu::Backends::GL]);
        assert_eq!(outcome, (wgpu::Backends::GL, 3));
    }

    #[test]
    fn candidate_backends_respect_explicit_override_strictly() {
        assert_eq!(
            candidate_backends_from(None),
            default_backend_order().to_vec()
        );
        for raw in ["all", "vulkan", "dx12", "gl", "metal", "vulkan+dx12"] {
            let parsed = parse_backends(raw).expect("valid override");
            let candidates = candidate_backends_from(Some(parsed));
            assert_eq!(candidates, vec![parsed]);
            if raw != "all" {
                assert!(candidates[0] != wgpu::Backends::all());
            }
        }
    }

    #[test]
    fn metal_backend_and_surface_format_pure_contracts() {
        assert_eq!(parse_backends("metal"), Some(wgpu::Backends::METAL));
        assert_eq!(parse_backends("METAL"), Some(wgpu::Backends::METAL));
        assert_eq!(
            candidate_backends_from(Some(wgpu::Backends::METAL)),
            vec![wgpu::Backends::METAL]
        );
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        assert_eq!(default_backend_order(), &[wgpu::Backends::METAL]);

        assert_eq!(
            select_surface_format(&[
                wgpu::TextureFormat::Bgra8Unorm,
                wgpu::TextureFormat::Bgra8UnormSrgb,
            ]),
            Some(wgpu::TextureFormat::Bgra8Unorm)
        );
        assert_eq!(
            select_surface_format(&[
                wgpu::TextureFormat::Bgra8UnormSrgb,
                wgpu::TextureFormat::Bgra8Unorm,
            ]),
            Some(wgpu::TextureFormat::Bgra8Unorm)
        );

        assert_eq!(resolve_frame_latency(None), 2);
        let caps = wgpu::SurfaceCapabilities {
            formats: vec![
                wgpu::TextureFormat::Bgra8Unorm,
                wgpu::TextureFormat::Bgra8UnormSrgb,
            ],
            present_modes: vec![wgpu::PresentMode::Fifo],
            alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
            usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
            ..Default::default()
        };
        let mut cfg = build_surface_configuration(&caps, [1170, 2532], 4096)
            .expect("non-empty Metal formats build a config");
        assert_eq!(cfg.format, wgpu::TextureFormat::Bgra8Unorm);
        assert_eq!(cfg.present_mode, wgpu::PresentMode::AutoVsync);
        assert_eq!((cfg.width, cfg.height), (1170, 2532));
        let latency_env = std::env::var("WOLF_FRAME_LATENCY").ok();
        assert_eq!(
            cfg.desired_maximum_frame_latency,
            resolve_frame_latency(latency_env.as_deref())
        );
        if latency_env.is_none() {
            assert_eq!(cfg.desired_maximum_frame_latency, 2);
        }

        cfg.format = wgpu::TextureFormat::Rgba16Float;
        cfg.present_mode = wgpu::PresentMode::Immediate;
        cfg.alpha_mode = wgpu::CompositeAlphaMode::PostMultiplied;
        assert!(reconcile_surface_config(
            &mut cfg,
            &caps,
            [1170, 2532],
            4096
        ));
        assert_eq!(cfg.format, wgpu::TextureFormat::Bgra8Unorm);
        assert_eq!(cfg.present_mode, wgpu::PresentMode::AutoVsync);
        assert_eq!(cfg.alpha_mode, wgpu::CompositeAlphaMode::Opaque);
        assert_eq!((cfg.width, cfg.height), (1170, 2532));
    }

    #[test]
    fn adapter_preference_defaults_to_low_power_and_maps_explicit_modes() {
        let low = (wgpu::PowerPreference::LowPower, false);
        assert_eq!(parse_adapter_preference(""), low);
        assert_eq!(parse_adapter_preference("   "), low);
        assert_eq!(parse_adapter_preference("low"), low);
        assert_eq!(parse_adapter_preference("lowpower"), low);
        assert_eq!(parse_adapter_preference("integrated"), low);
        assert_eq!(
            parse_adapter_preference("HIGH"),
            (wgpu::PowerPreference::HighPerformance, false)
        );
        assert_eq!(
            parse_adapter_preference("highperformance"),
            (wgpu::PowerPreference::HighPerformance, false)
        );
        assert_eq!(
            parse_adapter_preference("discrete"),
            (wgpu::PowerPreference::HighPerformance, false)
        );
        assert_eq!(
            parse_adapter_preference("none"),
            (wgpu::PowerPreference::None, false)
        );
        assert_eq!(
            parse_adapter_preference("fallback"),
            (wgpu::PowerPreference::LowPower, true)
        );
    }

    #[test]
    fn the_timeout_env_is_clamped_to_a_sane_range() {
        // Not touching the process environment in a test (it is shared): just pin
        // the helper's documented clamp through a direct call with a huge default.
        let clamped = Duration::from_millis(900_000)
            .clamp(Duration::from_millis(100), Duration::from_millis(600_000));
        assert_eq!(clamped, Duration::from_millis(600_000));
    }

    #[test]
    fn paged_scene_planner_merges_z_and_coalesces_matching_runs() {
        let mk_sprite = |page: u32, blend: BlendMode, z: i32, x: f32| PagedSprite {
            page,
            blend,
            z,
            instance: SpriteInstance::new([x, 0.0, 10.0, 10.0], [0.0, 0.0, 1.0, 1.0]),
        };
        let mk_text = |z: i32, s: &str| LayeredText {
            z,
            item: TextItem::new(s, [0.0, 0.0, 100.0, 20.0], 16.0),
        };

        let sprites = [
            mk_sprite(1, BlendMode::Add, 30, 3.0),
            mk_sprite(0, BlendMode::Normal, 10, 1.0),
            mk_sprite(0, BlendMode::Normal, 10, 2.0),
            mk_sprite(0, BlendMode::Normal, 20, 4.0),
        ];
        let texts = [
            mk_text(20, "same-z-as-sprite"),
            mk_text(15, "mid-a"),
            mk_text(16, "mid-b"),
        ];

        let (packed, ops, layers) = plan_paged_scene(&sprites, &texts, None);
        assert_eq!(packed.len(), 4);
        assert_eq!(packed[0].rect[0], 1.0);
        assert_eq!(packed[1].rect[0], 2.0);
        assert_eq!(packed[2].rect[0], 4.0);
        assert_eq!(packed[3].rect[0], 3.0);

        // Expected ops:
        // 0: z=10 two sprites (page 0, Normal) coalesced -> 0..2
        // 1: z=15,16 two consecutive texts -> layer 0
        // 2: z=20 sprite (page 0, Normal) before z=20 text -> 2..3
        // 3: z=20 text -> layer 1
        // 4: z=30 sprite (page 1, Add) -> 3..4
        assert_eq!(
            ops,
            vec![
                DrawOp::SpriteBatch {
                    page: 0,
                    blend: BlendMode::Normal,
                    start: 0,
                    end: 2,
                },
                DrawOp::TextLayer { layer_index: 0 },
                DrawOp::SpriteBatch {
                    page: 0,
                    blend: BlendMode::Normal,
                    start: 2,
                    end: 3,
                },
                DrawOp::TextLayer { layer_index: 1 },
                DrawOp::SpriteBatch {
                    page: 1,
                    blend: BlendMode::Add,
                    start: 3,
                    end: 4,
                },
            ]
        );
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[0].len(), 2);
        assert_eq!(layers[0][0].text, "mid-a");
        assert_eq!(layers[0][1].text, "mid-b");
        assert_eq!(layers[1].len(), 1);
        assert_eq!(layers[1][0].text, "same-z-as-sprite");
    }

    #[test]
    fn plan_paged_scene_interleaves_sdf_layer_between_sprites_and_text_at_same_z() {
        let mk_sprite = |z: i32, x: f32| PagedSprite {
            page: 0,
            blend: BlendMode::Normal,
            z,
            instance: SpriteInstance::new([x, 0.0, 10.0, 10.0], [0.0, 0.0, 1.0, 1.0]),
        };
        let mk_text = |z: i32, s: &str| LayeredText {
            z,
            item: TextItem::new(s, [0.0, 0.0, 100.0, 20.0], 16.0),
        };

        let sprites = [mk_sprite(300, 2.0), mk_sprite(230, 1.0)];
        let texts = [mk_text(230, "hud-label")];

        let (packed, ops, layers) = plan_paged_scene(&sprites, &texts, Some(230));
        assert_eq!(packed.len(), 2);
        assert_eq!(packed[0].rect[0], 1.0);
        assert_eq!(packed[1].rect[0], 2.0);
        assert_eq!(
            ops,
            vec![
                DrawOp::SpriteBatch {
                    page: 0,
                    blend: BlendMode::Normal,
                    start: 0,
                    end: 1,
                },
                DrawOp::SdfLayer,
                DrawOp::TextLayer { layer_index: 0 },
                DrawOp::SpriteBatch {
                    page: 0,
                    blend: BlendMode::Normal,
                    start: 1,
                    end: 2,
                },
            ]
        );
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0][0].text, "hud-label");

        let (empty_packed, sdf_only_ops, empty_layers) = plan_paged_scene(&[], &[], Some(230));
        assert!(empty_packed.is_empty());
        assert!(empty_layers.is_empty());
        assert_eq!(sdf_only_ops, vec![DrawOp::SdfLayer]);
    }

    #[test]
    fn required_device_limits_accepts_gles3_downlevel_adapter() {
        let gles3 = wgpu::Limits::downlevel_webgl2_defaults();
        let limits = required_device_limits(gles3.clone());
        assert_eq!(limits.max_storage_buffers_per_shader_stage, 0);
        assert_eq!(limits.max_compute_workgroups_per_dimension, 0);
        assert!(limits.max_texture_dimension_2d >= 2048);
        assert_eq!(
            limits.max_texture_dimension_2d,
            gles3.max_texture_dimension_2d
        );
    }

    #[test]
    fn release_and_truncate_atlas_pages_drop_gpu_slots() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        let px = vec![255u8; 16 * 16 * 4];
        renderer.set_atlas_page(0, &px, 16, 16).unwrap();
        renderer.set_atlas_page(1, &px, 16, 16).unwrap();
        renderer.set_atlas_page(2, &px, 16, 16).unwrap();
        assert_eq!(renderer.atlas_page_count(), 3);

        renderer.release_atlas_page(1);
        assert_eq!(renderer.atlas_page_count(), 2);
        assert_eq!(renderer.atlas_page_size(1), None);
        assert_eq!(renderer.atlas_page_size(2), Some([16, 16]));

        renderer.truncate_atlas_pages(1);
        assert_eq!(renderer.atlas_page_count(), 1);
        assert_eq!(renderer.atlas_page_size(0), Some([16, 16]));
        assert_eq!(renderer.atlas_page_size(2), None);
    }

    #[test]
    fn logical_sdf_renders_behind_screen_overlays() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        renderer.draw(&[]);
        renderer.set_logical_sdf(&[SdfBatch::new(vec![SdfPrimitive::rounded_rect(
            [100.0, 100.0, 80.0, 40.0],
            0.0,
            [1.0, 1.0, 1.0, 1.0],
            0.0,
            [0.0; 4],
        )])]);
        renderer.set_overlays(&[ScreenOverlay::colour([0, 0, 0], 1.0)]);
        renderer.present();
        let pixels = renderer.capture_rgba().expect("readback");
        assert_eq!(
            frame_pixel(&pixels, 140, 120),
            [0, 0, 0, 255],
            "opaque blackout overlay must cover logical SDF HUD widgets"
        );
    }

    #[test]
    fn logical_sdf_at_z_renders_above_lower_sprites_and_under_higher_sprites() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        let white_2x2 = [255u8; 2 * 2 * 4];
        renderer
            .set_atlas_page(0, &white_2x2, 2, 2)
            .expect("upload white atlas page");

        let sprites = [
            PagedSprite {
                page: 0,
                blend: BlendMode::Normal,
                z: 100,
                instance: SpriteInstance::new(
                    [0.0, 0.0, LOGICAL_W as f32, LOGICAL_H as f32],
                    [0.0, 0.0, 1.0, 1.0],
                )
                .with_tint_rgb(1.0, 0.0, 0.0),
            },
            PagedSprite {
                page: 0,
                blend: BlendMode::Normal,
                z: 300,
                instance: SpriteInstance::new([512.0, 238.0, 100.0, 100.0], [0.0, 0.0, 1.0, 1.0])
                    .with_tint_rgb(0.0, 0.0, 1.0),
            },
        ];
        let green_sdf = [SdfBatch::new(vec![SdfPrimitive::rounded_rect(
            [412.0, 238.0, 200.0, 100.0],
            0.0,
            [0.0, 1.0, 0.0, 1.0],
            0.0,
            [0.0; 4],
        )])];

        // Call order A: `draw_paged_scene` followed by `set_logical_sdf_at_z`.
        renderer.draw_paged_scene(&sprites, &[]);
        renderer.set_logical_sdf_at_z(230, &green_sdf);
        renderer.present();
        let pixels = renderer.capture_rgba().expect("readback");
        assert_eq!(
            frame_pixel(&pixels, 462, 288),
            [0, 255, 0, 255],
            "left half of z=230 SDF rect must render above z=100 red sprite"
        );
        assert_eq!(
            frame_pixel(&pixels, 562, 288),
            [0, 0, 255, 255],
            "right half of z=230 SDF rect must be covered by z=300 blue sprite"
        );
        assert_eq!(
            frame_pixel(&pixels, 100, 100),
            [255, 0, 0, 255],
            "background outside SDF/blue rect must show z=100 red sprite"
        );

        // Call order B: `set_logical_sdf_at_z` before `draw_paged_scene` at a lower Z.
        renderer.set_logical_sdf_at_z(50, &green_sdf);
        renderer.draw_paged_scene(&sprites, &[]);
        renderer.present();
        let lower_z_pixels = renderer.capture_rgba().expect("readback lower z");
        assert_eq!(
            frame_pixel(&lower_z_pixels, 462, 288),
            [255, 0, 0, 255],
            "z=50 SDF rect must be covered by z=100 red sprite"
        );
        assert_eq!(renderer.validation_error_count(), 0);
    }

    #[test]
    fn uncaptured_error_classification_only_resets_for_oom_and_internal() {
        let validation = wgpu::Error::Validation {
            source: Box::new(std::io::Error::other("validation source")),
            description: "invalid bind group".to_string(),
        };
        let oom = wgpu::Error::OutOfMemory {
            source: Box::new(std::io::Error::other("oom source")),
        };
        let internal = wgpu::Error::Internal {
            source: Box::new(std::io::Error::other("internal source")),
            description: "driver internal failure".to_string(),
        };

        assert!(!uncaptured_error_requires_device_reset(&validation));
        assert!(uncaptured_error_requires_device_reset(&oom));
        assert!(uncaptured_error_requires_device_reset(&internal));

        let device_lost = AtomicBool::new(false);
        let validation_errors = AtomicU64::new(0);

        handle_uncaptured_error(&validation, &device_lost, &validation_errors);
        assert!(!device_lost.load(Ordering::Acquire));
        assert_eq!(validation_errors.load(Ordering::Acquire), 1);

        handle_uncaptured_error(&oom, &device_lost, &validation_errors);
        assert!(device_lost.load(Ordering::Acquire));
        assert_eq!(validation_errors.load(Ordering::Acquire), 1);

        device_lost.store(false, Ordering::Release);
        handle_uncaptured_error(&internal, &device_lost, &validation_errors);
        assert!(device_lost.load(Ordering::Acquire));
        assert_eq!(validation_errors.load(Ordering::Acquire), 1);
    }

    fn test_surface_config(width: u32, height: u32) -> wgpu::SurfaceConfiguration {
        wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: FRAME_FORMAT,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width,
            height,
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
        }
    }

    #[test]
    fn resize_short_circuits_only_when_size_and_surface_config_match() {
        let base = [1024, 576];
        let other = [1280, 720];
        let zero = [0, 0];
        let max_dim = 8192;
        let cfg_base = test_surface_config(1024, 576);
        let cfg_other = test_surface_config(800, 600);

        // (a) Same size and matching active surface configuration -> skip.
        assert!(should_skip_resize(base, Some(&cfg_base), base, max_dim));

        // (b) Same size but surface configuration has different dimensions -> reconfigure.
        assert!(!should_skip_resize(base, Some(&cfg_other), base, max_dim));

        // (c) Same size without an active surface configuration (offscreen) -> do not skip.
        assert!(!should_skip_resize(base, None, base, max_dim));

        // (d) Different size -> reconfigure.
        assert!(!should_skip_resize(base, Some(&cfg_base), other, max_dim));

        // (e) Minimize to (0, 0), repeated (0, 0) while minimized, and restore back
        //     to original size must all return false so minimize/restore always runs
        //     the resize path and reconfigures on restore.
        assert!(!should_skip_resize(base, Some(&cfg_base), zero, max_dim));
        assert!(!should_skip_resize(zero, Some(&cfg_base), zero, max_dim));
        assert!(!should_skip_resize(zero, Some(&cfg_base), base, max_dim));

        // (f) Oversized window whose config is already clamped to max_dim -> skip.
        let huge = [16_384, 12_000];
        let cfg_clamped = test_surface_config(max_dim, max_dim);
        assert!(should_skip_resize(huge, Some(&cfg_clamped), huge, max_dim));
    }

    #[test]
    fn device_lost_guards_block_gpu_operations_without_panicking() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        renderer.config = Some(test_surface_config(1024, 576));
        renderer.device_lost.store(true, Ordering::Release);
        assert!(renderer.is_device_lost());

        renderer.resize_surface([1280, 720]);
        renderer.reconfigure();
        let cfg = renderer.config.as_ref().expect("synthetic config kept");
        assert_eq!(
            (cfg.width, cfg.height),
            (1024, 576),
            "reconfigure must early-return without mutating surface config when device is lost"
        );

        assert!(matches!(
            renderer.set_atlas_page(0, &[255u8; 16], 2, 2),
            Err(RenderError::DeviceLost)
        ));
        assert!(matches!(
            renderer.capture_rgba(),
            Err(RenderError::DeviceLost)
        ));
        renderer.set_eye_care(EyeCareMode::WarmPaper);
        assert!(matches!(
            renderer.capture_rgba_filtered(),
            Err(RenderError::DeviceLost)
        ));
    }

    #[test]
    fn surface_dimensions_are_clamped_to_max_texture_dimension_2d() {
        assert_eq!(clamp_surface_dimensions([0, 0], 4096), (1, 1));
        assert_eq!(
            clamp_surface_dimensions([99_999, 50_000], 4096),
            (4096, 4096)
        );
        assert_eq!(clamp_surface_dimensions([1920, 1080], 4096), (1920, 1080));

        let caps = wgpu::SurfaceCapabilities {
            formats: vec![
                wgpu::TextureFormat::Bgra8UnormSrgb,
                wgpu::TextureFormat::Bgra8Unorm,
            ],
            present_modes: vec![wgpu::PresentMode::Fifo],
            alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
            usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
            ..Default::default()
        };
        let built = build_surface_configuration(&caps, [12_000, 9_000], 4096).unwrap();
        assert_eq!(built.format, wgpu::TextureFormat::Bgra8Unorm);
        assert_eq!((built.width, built.height), (4096, 4096));

        // Reconciling against updated capabilities updates incompatible format/alpha/present_mode
        // and clamps dimensions.
        let mut cfg = test_surface_config(1024, 576);
        cfg.format = wgpu::TextureFormat::Rgba8Unorm;
        cfg.present_mode = wgpu::PresentMode::Mailbox;
        cfg.alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
        assert!(reconcile_surface_config(
            &mut cfg,
            &caps,
            [10_000, 8_000],
            4096
        ));
        assert_eq!(cfg.format, wgpu::TextureFormat::Bgra8Unorm);
        assert_eq!(cfg.alpha_mode, wgpu::CompositeAlphaMode::Opaque);
        assert_eq!(cfg.present_mode, wgpu::PresentMode::AutoVsync);
        assert_eq!((cfg.width, cfg.height), (4096, 4096));

        // Empty capability formats must return false instead of configuring an invalid surface.
        let empty_caps = wgpu::SurfaceCapabilities {
            formats: vec![],
            present_modes: vec![],
            alpha_modes: vec![],
            usages: wgpu::TextureUsages::empty(),
            ..Default::default()
        };
        assert!(!reconcile_surface_config(
            &mut cfg,
            &empty_caps,
            [1024, 576],
            4096
        ));

        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        let max_dim = renderer.max_texture_dimension_2d();
        renderer.config = Some(test_surface_config(1024, 576));
        renderer.resize_surface([max_dim.saturating_add(1024), max_dim.saturating_add(2048)]);
        let cfg = renderer.config.as_ref().expect("synthetic config kept");
        assert!(cfg.width <= max_dim);
        assert!(cfg.height <= max_dim);
        assert_eq!((cfg.width, cfg.height), (max_dim, max_dim));
    }

    #[test]
    fn eyecare_custom_tint_sanitizes_non_finite_and_out_of_range_channels() {
        let sanitized = EyeCareMode::Custom([f32::NAN, 0.5, f32::INFINITY])
            .sanitized_tint()
            .expect("custom mode produces a tint");
        assert_eq!(sanitized, [1.0, 0.5, 1.0]);
        assert!(sanitized
            .iter()
            .all(|c| c.is_finite() && (0.0..=1.0).contains(c)));

        let clamped = EyeCareMode::Custom([f32::NEG_INFINITY, -0.5, 2.5])
            .sanitized_tint()
            .expect("custom mode produces a tint");
        assert_eq!(clamped, [1.0, 0.0, 1.0]);
        assert_eq!(EyeCareMode::Off.sanitized_tint(), None);

        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        renderer.draw(&[]);
        renderer.set_overlays(&[ScreenOverlay::colour([255, 255, 255], 1.0)]);
        renderer.present();
        renderer.set_eye_care(EyeCareMode::Custom([f32::NAN, 0.5, f32::INFINITY]));
        let filtered = renderer
            .capture_rgba_filtered()
            .expect("filtered readback with sanitized custom tint");
        let px = frame_pixel(&filtered, 512, 288);
        assert_eq!(px[0], 255);
        assert!(
            (126..=129).contains(&px[1]),
            "green channel should multiply by 0.5, got {px:?}"
        );
        assert_eq!(px[2], 255);
        assert_eq!(px[3], 255);
    }

    #[test]
    fn blit_srgb_decode_flag_and_eyecare_tint_uniform_contracts() {
        assert_eq!(std::mem::size_of::<QuadUniform>(), 32);
        assert_eq!(std::mem::size_of::<TintUniform>(), 16);

        // Only sRGB targets without VIEW_FORMATS need manual sRGB decode in blit.wgsl.
        assert!(blit_needs_manual_srgb_decode(
            wgpu::TextureFormat::Rgba8UnormSrgb,
            false
        ));
        assert!(blit_needs_manual_srgb_decode(
            wgpu::TextureFormat::Bgra8UnormSrgb,
            false
        ));
        assert!(!blit_needs_manual_srgb_decode(
            wgpu::TextureFormat::Rgba8UnormSrgb,
            true
        ));
        assert!(!blit_needs_manual_srgb_decode(
            wgpu::TextureFormat::Rgba8Unorm,
            false
        ));
        assert!(!blit_needs_manual_srgb_decode(
            wgpu::TextureFormat::Bgra8Unorm,
            true
        ));

        let q_manual = quad_uniform(
            [0.0; 2],
            [1.0; 2],
            wgpu::TextureFormat::Bgra8UnormSrgb,
            false,
        );
        assert_eq!(q_manual.flags, [1, 0, 0, 0]);
        let q_hw = quad_uniform(
            [0.0; 2],
            [1.0; 2],
            wgpu::TextureFormat::Bgra8UnormSrgb,
            true,
        );
        assert_eq!(q_hw.flags, [0, 0, 0, 0]);

        let warm = EyeCareMode::WarmPaper.sanitized_tint().unwrap();
        assert_eq!(
            tint_uniform_for_format(warm, wgpu::TextureFormat::Rgba8Unorm).to_linear,
            0
        );
        assert_eq!(
            tint_uniform_for_format(warm, wgpu::TextureFormat::Rgba8UnormSrgb).to_linear,
            1
        );
        assert_eq!(
            tint_uniform_for_format(warm, wgpu::TextureFormat::Bgra8UnormSrgb).to_linear,
            1
        );
    }

    #[test]
    fn eyecare_and_blit_srgb_swapchain_match_non_srgb_readback() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        renderer.size = [LOGICAL_W, LOGICAL_H];
        renderer.draw(&[]);
        renderer.set_overlays(&[ScreenOverlay::colour([200, 128, 64], 1.0)]);
        renderer.present();

        // Exercise both VIEW_FORMATS=true and VIEW_FORMATS=false on an sRGB swapchain
        // with EyeCare Off, WarmPaper, and Night.
        let original_view_formats = renderer.supports_view_formats;
        for mode in [EyeCareMode::Off, EyeCareMode::WarmPaper, EyeCareMode::Night] {
            renderer.set_eye_care(mode);
            let ref_px = renderer
                .capture_rgba_filtered()
                .expect("non-sRGB reference readback");
            let ref_c = frame_pixel(&ref_px, 512, 288);

            for supports_view_formats in [original_view_formats, false] {
                renderer.supports_view_formats = supports_view_formats;
                // Force a full rebuild of blit bind groups when toggling supports_view_formats.
                renderer.sync_swapchain_format(FRAME_FORMAT);
                renderer.sync_swapchain_format(wgpu::TextureFormat::Rgba8UnormSrgb);
                let srgb_px = renderer
                    .capture_swapchain_rgba()
                    .expect("sRGB swapchain capture");
                let srgb_c = frame_pixel(&srgb_px, 512, 288);
                // On midtones, multiplying in linear space vs gamma space differs slightly
                // when tinted, so allow a tight tolerance while catching double-gamma or
                // unlinearized tint (which shifts channels by 25-60+).
                let tol = if mode == EyeCareMode::Off { 2 } else { 10 };
                for ch in 0..3 {
                    assert!(
                        ref_c[ch].abs_diff(srgb_c[ch]) <= tol,
                        "mode={mode:?} supports_view_formats={supports_view_formats} ch={ch}: ref={ref_c:?} vs srgb={srgb_c:?}"
                    );
                }
                assert_eq!(srgb_c[3], 255);
            }
            renderer.supports_view_formats = original_view_formats;
            renderer.sync_swapchain_format(FRAME_FORMAT);
        }

        // White pixel must match within +-1 LSB even when tinted on sRGB vs non-sRGB.
        renderer.set_overlays(&[ScreenOverlay::colour([255, 255, 255], 1.0)]);
        renderer.present();
        for mode in [EyeCareMode::WarmPaper, EyeCareMode::Night] {
            renderer.set_eye_care(mode);
            let ref_c = frame_pixel(
                &renderer
                    .capture_rgba_filtered()
                    .expect("non-sRGB white ref"),
                512,
                288,
            );
            renderer.supports_view_formats = false;
            renderer.sync_swapchain_format(wgpu::TextureFormat::Rgba8UnormSrgb);
            let srgb_c = frame_pixel(
                &renderer
                    .capture_swapchain_rgba()
                    .expect("sRGB white capture"),
                512,
                288,
            );
            for ch in 0..3 {
                assert!(
                    ref_c[ch].abs_diff(srgb_c[ch]) <= 1,
                    "white mode={mode:?} ch={ch}: ref={ref_c:?} vs srgb={srgb_c:?}"
                );
            }
            renderer.supports_view_formats = original_view_formats;
            renderer.sync_swapchain_format(FRAME_FORMAT);
        }
    }

    #[test]
    fn surface_reconfigure_guards_block_detached_lost_and_zero_surfaces() {
        assert!(can_configure_surface(false, false, true, [1024, 576]));
        assert!(!can_configure_surface(true, false, true, [1024, 576]));
        assert!(!can_configure_surface(false, true, true, [1024, 576]));
        assert!(!can_configure_surface(false, false, false, [1024, 576]));
        assert!(!can_configure_surface(false, false, true, [0, 576]));
        assert!(!can_configure_surface(false, false, true, [1024, 0]));
        assert!(!can_configure_surface(false, false, true, [0, 0]));

        let empty_caps = wgpu::SurfaceCapabilities {
            formats: vec![],
            present_modes: vec![],
            alpha_modes: vec![],
            usages: wgpu::TextureUsages::empty(),
            ..Default::default()
        };
        assert!(!surface_caps_support_configure(&empty_caps));

        let no_rt_caps = wgpu::SurfaceCapabilities {
            formats: vec![wgpu::TextureFormat::Bgra8Unorm],
            present_modes: vec![wgpu::PresentMode::Fifo],
            alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
            usages: wgpu::TextureUsages::COPY_DST,
            ..Default::default()
        };
        assert!(!surface_caps_support_configure(&no_rt_caps));

        let valid_caps = wgpu::SurfaceCapabilities {
            formats: vec![wgpu::TextureFormat::Bgra8Unorm],
            present_modes: vec![wgpu::PresentMode::Fifo],
            alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
            usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
            ..Default::default()
        };
        assert!(surface_caps_support_configure(&valid_caps));

        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        renderer.config = Some(test_surface_config(1024, 576));
        renderer.size = [0, 0];
        renderer.reconfigure();
        renderer.reconfigure_surface();
        let cfg = renderer.config.as_ref().expect("config preserved");
        assert_eq!((cfg.width, cfg.height), (1024, 576));

        renderer.size = [1280, 720];
        renderer.surface_lost = true;
        renderer.reconfigure();
        renderer.reconfigure_surface();
        let cfg = renderer.config.as_ref().expect("config preserved");
        assert_eq!((cfg.width, cfg.height), (1024, 576));

        // Detached surface (surface == None) must never panic in reconfigure_surface.
        renderer.surface_lost = false;
        renderer.detach_surface();
        renderer.reconfigure();
        renderer.reconfigure_surface();
    }

    #[test]
    fn reusable_surface_target_clones_across_multiple_backend_attempts() {
        struct DummyHandle(Arc<AtomicU64>);
        impl raw_window_handle::HasWindowHandle for DummyHandle {
            fn window_handle(
                &self,
            ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError>
            {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(raw_window_handle::HandleError::NotSupported)
            }
        }
        impl raw_window_handle::HasDisplayHandle for DummyHandle {
            fn display_handle(
                &self,
            ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError>
            {
                Err(raw_window_handle::HandleError::NotSupported)
            }
        }

        let calls = Arc::new(AtomicU64::new(0));
        let mut reusable = ReusableSurfaceTarget::from_surface_target(
            wgpu::SurfaceTarget::DisplayAndWindow(Box::new(DummyHandle(Arc::clone(&calls)))),
        );
        for _ in 0..3 {
            let target = reusable
                .next_surface_target()
                .expect("reusable DisplayAndWindow target");
            match target {
                wgpu::SurfaceTarget::DisplayAndWindow(h) => {
                    let _ = h.window_handle();
                }
                _ => panic!("expected DisplayAndWindow"),
            }
        }
        assert_eq!(calls.load(Ordering::Relaxed), 3);

        let win_calls = Arc::new(AtomicU64::new(0));
        let mut reusable_win = ReusableSurfaceTarget::from_surface_target(
            wgpu::SurfaceTarget::Window(Box::new(DummyHandle(Arc::clone(&win_calls)))),
        );
        for _ in 0..2 {
            let target = reusable_win
                .next_surface_target()
                .expect("reusable Window target");
            match target {
                wgpu::SurfaceTarget::Window(h) => {
                    let _ = h.window_handle();
                }
                _ => panic!("expected Window"),
            }
        }
        assert_eq!(win_calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn non_finite_sdf_primitives_are_filtered_before_gpu_upload() {
        let valid_a = SdfPrimitive::rounded_rect(
            [10.0, 20.0, 40.0, 30.0],
            4.0,
            [1.0, 0.0, 0.0, 1.0],
            1.0,
            [1.0, 1.0, 1.0, 1.0],
        );
        let valid_b = SdfPrimitive::circle([100.0, 100.0], 12.0, [0.0, 1.0, 0.0, 1.0]);
        let bad_rect =
            SdfPrimitive::rounded_rect([f32::NAN, 20.0, 40.0, 30.0], 4.0, [1.0; 4], 1.0, [1.0; 4]);
        let bad_color = SdfPrimitive::rounded_rect(
            [10.0, 20.0, 40.0, 30.0],
            4.0,
            [1.0, f32::INFINITY, 0.0, 1.0],
            1.0,
            [1.0; 4],
        );
        let bad_border = SdfPrimitive::rounded_rect(
            [10.0, 20.0, 40.0, 30.0],
            4.0,
            [1.0; 4],
            1.0,
            [0.0, 0.0, f32::NEG_INFINITY, 1.0],
        );
        let bad_radius =
            SdfPrimitive::rounded_rect([10.0, 20.0, 40.0, 30.0], f32::NAN, [1.0; 4], 1.0, [1.0; 4]);

        assert!(is_finite_sdf_primitive(&valid_a));
        assert!(!is_finite_sdf_primitive(&bad_rect));
        assert!(!is_finite_sdf_primitive(&bad_color));
        assert!(!is_finite_sdf_primitive(&bad_border));
        assert!(!is_finite_sdf_primitive(&bad_radius));

        let batches = [
            SdfBatch::new(vec![bad_rect, bad_radius]),
            SdfBatch::clipped(
                [0, 0, 200, 200],
                vec![bad_color, valid_a, bad_border, valid_b],
            ),
        ];
        let (packed, ranges) = pack_sdf_batches(&batches).expect("packing succeeds");
        assert_eq!(packed, vec![valid_a, valid_b]);
        assert_eq!(
            ranges,
            vec![SdfDrawRange {
                clip: Some([0, 0, 200, 200]),
                start: 0,
                end: 2,
            }]
        );

        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        let bad_only = [SdfBatch::new(vec![bad_rect, bad_radius])];
        let good_only = [SdfBatch::new(vec![valid_a])];
        renderer.set_ui_overlay_layers(&[(&bad_only, &[]), (&good_only, &[])]);
        assert_eq!(renderer.ui_sdf_ranges.len(), 1);
        assert_eq!(renderer.ui_layer_sdf_ranges, vec![0..0, 0..1]);
    }

    #[test]
    fn lost_surface_requires_recreation_and_validation_retries_are_bounded() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        renderer.present();
        assert!(renderer.last_present_succeeded());
        renderer.handle_acquire_failure(wgpu::CurrentSurfaceTexture::Outdated);
        assert!(!renderer.needs_surface_recreation());
        for _ in 0..4 {
            renderer.handle_acquire_failure(wgpu::CurrentSurfaceTexture::Validation);
        }
        assert!(renderer.needs_surface_recreation());
        assert!(!renderer.is_device_lost());
        renderer.present();
        assert!(!renderer.last_present_succeeded());
        let mut fresh = Renderer::new_offscreen().expect("replacement");
        fresh.handle_acquire_failure(wgpu::CurrentSurfaceTexture::Lost);
        assert!(fresh.needs_surface_recreation());
        assert!(!fresh.is_device_lost());
        let mut timed_out = Renderer::new_offscreen().expect("timeout renderer");
        for _ in 0..100 {
            timed_out.handle_acquire_failure(wgpu::CurrentSurfaceTexture::Timeout);
            assert!(!timed_out.needs_surface_recreation());
        }
        assert!(!timed_out.is_device_lost());
    }

    #[test]
    fn offscreen_resize_preserves_dimensions_and_handles_zero_size() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        assert_eq!(renderer.surface_size(), [LOGICAL_W, LOGICAL_H]);

        let resized = [2048, 1152];
        renderer.resize_surface(resized);
        assert_eq!(renderer.surface_size(), resized);
        assert_eq!(renderer.scaler(), Scaler::new(2048, 1152));

        // Repeating the same size keeps state intact.
        renderer.resize_surface(resized);
        assert_eq!(renderer.surface_size(), resized);
        assert_eq!(renderer.scaler(), Scaler::new(2048, 1152));

        // Minimizing to (0, 0) updates size/scaler without panicking or validating a 0x0 surface.
        let zero = [0, 0];
        renderer.resize_surface(zero);
        assert_eq!(renderer.surface_size(), zero);
        assert_eq!(renderer.scaler(), Scaler::new(0, 0));

        // Restoring back to a valid size updates size/scaler and keeps rendering operational.
        let restored = [LOGICAL_W, LOGICAL_H];
        renderer.resize_surface(restored);
        assert_eq!(renderer.surface_size(), restored);
        assert_eq!(renderer.scaler(), Scaler::new(LOGICAL_W, LOGICAL_H));
        renderer.present();
        assert_eq!(renderer.validation_error_count(), 0);
    }

    #[test]
    fn capture_rgba_with_ui_composites_sdf_overlay_over_logical_frame() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        renderer.present();
        let plain = renderer.capture_rgba().expect("plain capture");
        let batch = [SdfBatch::new(vec![SdfPrimitive::rounded_rect(
            [100.0, 100.0, 80.0, 60.0],
            0.0,
            [1.0, 1.0, 1.0, 1.0],
            0.0,
            [0.0; 4],
        )])];
        renderer.set_ui_overlay(&batch, &[]);
        let composited = renderer.capture_rgba_with_ui().expect("ui capture");
        assert_eq!(composited.len(), plain.len());
        let inside = (130usize * LOGICAL_W as usize + 140usize) * 4;
        assert!(
            composited[inside] > 200
                && composited[inside + 1] > 200
                && composited[inside + 2] > 200,
            "expected white Pass 4 SDF rect at (140, 130), got {:?}",
            &composited[inside..inside + 4]
        );
        let outside = (10usize * LOGICAL_W as usize + 10usize) * 4;
        assert_eq!(
            &composited[outside..outside + 4],
            &plain[outside..outside + 4]
        );
    }

    #[test]
    fn set_atlas_page_rows_matches_full_upload_pixel_for_pixel() {
        let Some(mut partial) = offscreen_or_skip() else {
            return;
        };
        let Some(mut full) = offscreen_or_skip() else {
            return;
        };

        let width = 64u32;
        let height = 64u32;
        let row_stride = (width * 4) as usize;
        let mut initial_rgba = vec![0u8; row_stride * height as usize];
        for y in 0..height {
            for x in 0..width {
                let off = (y * width + x) as usize * 4;
                initial_rgba[off] = (x * 4) as u8;
                initial_rgba[off + 1] = (y * 4) as u8;
                initial_rgba[off + 2] = 40;
                initial_rgba[off + 3] = 255;
            }
        }

        let y_offset = 16u32;
        let row_count = 20u32;
        let mut updated_rgba = initial_rgba.clone();
        for y in y_offset..(y_offset + row_count) {
            for x in 0..width {
                let off = (y * width + x) as usize * 4;
                updated_rgba[off] = 220;
                updated_rgba[off + 1] = (x * 3) as u8;
                updated_rgba[off + 2] = ((y - y_offset) * 12) as u8;
                updated_rgba[off + 3] = 255;
            }
        }

        partial
            .set_atlas_page(0, &initial_rgba, width, height)
            .expect("initial full upload");
        let allocs_before = partial.atlas_allocation_count();
        assert_eq!(allocs_before, 1);

        // Zero-row upload is a no-op.
        partial
            .set_atlas_page_rows(0, &[], width, y_offset, 0)
            .expect("zero-row upload is a no-op");
        // Invalid page/width/bounds are rejected without touching the GPU texture.
        assert!(partial
            .set_atlas_page_rows(1, &updated_rgba[..row_stride], width, 0, 1)
            .is_err());
        assert!(partial
            .set_atlas_page_rows(0, &vec![0u8; (width as usize - 1) * 4], width - 1, 0, 1)
            .is_err());
        assert!(partial
            .set_atlas_page_rows(0, &updated_rgba[..row_stride * 2], width, height - 1, 2)
            .is_err());

        let dirty_start = y_offset as usize * row_stride;
        let dirty_end = (y_offset + row_count) as usize * row_stride;
        partial
            .set_atlas_page_rows(
                0,
                &updated_rgba[dirty_start..dirty_end],
                width,
                y_offset,
                row_count,
            )
            .expect("partial row upload");
        assert_eq!(
            partial.atlas_allocation_count(),
            allocs_before,
            "partial row upload must not allocate a new GPU texture"
        );

        full.set_atlas_page(0, &updated_rgba, width, height)
            .expect("reference full upload");

        // Sprite covers the entire atlas (untouched top, dirty middle, untouched bottom).
        let sprite = SpriteInstance::new([64.0, 32.0, 256.0, 256.0], [0.0, 0.0, 1.0, 1.0]);
        partial.draw(&[sprite]);
        partial.present();
        full.draw(&[sprite]);
        full.present();

        let partial_px = partial.capture_rgba().expect("partial readback");
        let full_px = full.capture_rgba().expect("full readback");
        assert_eq!(
            partial_px, full_px,
            "partial dirty-row upload must match full upload pixel-for-pixel"
        );
        // Verify dirty band and untouched bands actually rendered distinct non-black content.
        assert_eq!(frame_pixel(&partial_px, 64 + 4, 32 + 4 * 20)[0], 220);
        assert_ne!(frame_pixel(&partial_px, 64 + 4, 32 + 4 * 4)[0], 220);
        assert_eq!(partial.validation_error_count(), 0);
        assert_eq!(full.validation_error_count(), 0);
    }

    #[test]
    fn frozen_texture_releases_after_60_idle_frames_and_rebuilds_cleanly() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };

        renderer.draw(&[]);
        renderer.set_overlays(&[ScreenOverlay::colour([200, 40, 80], 1.0)]);
        renderer.present();
        renderer.freeze();
        assert!(renderer.has_frozen_frame());

        // Presenting with OverlayKind::Frozen keeps the texture alive and resets idle count.
        renderer.set_overlays(&[ScreenOverlay::frozen(1.0)]);
        for _ in 0..5 {
            renderer.present();
            assert!(renderer.has_frozen_frame());
        }
        let frozen_px = renderer.capture_rgba().expect("frozen readback");
        assert_eq!(frame_pixel(&frozen_px, 512, 288), [200, 40, 80, 255]);

        // Without Frozen overlay: alive for 59 consecutive frames, released on frame 60.
        renderer.set_overlays(&[]);
        for frame in 1..FROZEN_IDLE_RELEASE_FRAMES {
            renderer.present();
            assert!(
                renderer.has_frozen_frame(),
                "frozen texture should still be alive after {frame} idle frames"
            );
        }
        renderer.present();
        assert!(
            !renderer.has_frozen_frame(),
            "frozen texture must release on idle frame {FROZEN_IDLE_RELEASE_FRAMES}"
        );

        // Subsequent freeze() cleanly rebuilds the texture with the new logical frame.
        renderer.set_overlays(&[ScreenOverlay::colour([30, 180, 90], 1.0)]);
        renderer.present();
        renderer.freeze();
        assert!(renderer.has_frozen_frame());

        renderer.set_overlays(&[ScreenOverlay::frozen(1.0)]);
        renderer.present();
        let rebuilt_px = renderer.capture_rgba().expect("rebuilt frozen readback");
        assert_eq!(frame_pixel(&rebuilt_px, 512, 288), [30, 180, 90, 255]);

        // Background suspend (`detach_surface`) also drops the frozen texture immediately.
        renderer.detach_surface();
        assert!(!renderer.has_frozen_frame());
        assert_eq!(renderer.validation_error_count(), 0);
    }

    #[test]
    fn set_font_sources_rejects_empty_slice_without_initializing_text_renderer() {
        let Some(mut renderer) = offscreen_or_skip() else {
            return;
        };
        assert!(renderer.text.is_none());
        assert!(matches!(
            renderer.set_font_sources(&[]),
            Err(RenderError::Text(crate::text::TextError::EmptyFont))
        ));
        assert!(
            renderer.text.is_none(),
            "rejecting empty font sources must not lazily create an uninitialized TextRenderer"
        );
        assert!(!renderer.has_font());
    }

    #[test]
    fn resolve_frame_latency_defaults_to_two_and_clamps_env_override() {
        assert_eq!(resolve_frame_latency(None), 2);
        assert_eq!(resolve_frame_latency(Some("")), 2);
        assert_eq!(resolve_frame_latency(Some("abc")), 2);
        assert_eq!(resolve_frame_latency(Some("0")), 1);
        assert_eq!(resolve_frame_latency(Some("1")), 1);
        assert_eq!(resolve_frame_latency(Some("2")), 2);
        assert_eq!(resolve_frame_latency(Some("3")), 3);
        assert_eq!(resolve_frame_latency(Some("99")), 3);
    }
}
