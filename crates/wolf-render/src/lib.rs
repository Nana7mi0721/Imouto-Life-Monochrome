//! GPU renderer for the 1024x576 logical framebuffer.
//!
//! The crate is deliberately narrow: it knows about quads, one atlas page and
//! window scaling (integer or a fractional fit), and nothing about tiles, WOLF layer
//! bands or the script VM.
//! That keeps the wgpu churn isolated -- this is the part of the workspace most
//! likely to need a rewrite when wgpu breaks its API again, so nothing else
//! depends on the GPU stack directly.
//!
//! Typical frame:
//!
//! ```no_run
//! use wolf_render::{Renderer, SpriteInstance};
//!
//! fn frame(
//!     target: wgpu::SurfaceTarget<'static>,
//!     size: [u32; 2],
//! ) -> Result<(), Box<dyn std::error::Error>> {
//!     let mut renderer = Renderer::new_with_surface_target(target, size)?;
//!     renderer.set_atlas(&vec![0u8; 2048 * 2048 * 4], 2048, 2048)?;
//!     renderer.draw(&[SpriteInstance::new(
//!         [0.0, 0.0, 1024.0, 576.0],
//!         [0.0, 0.0, 0.5, 0.5],
//!     )]);
//!     renderer.present();
//!     Ok(())
//! }
//! ```
//!
//! Design notes for the pieces below live in docs/ARCHITECTURE.md sections 3.4
//! (integer scaling), 3.5 (layer bands) and 3.7 (tile batching).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod diff;
mod error;
mod overlay;
mod renderer;
mod scaler;
mod sdf;
mod sprite;
mod text;

pub use diff::{compare, diff_image, rgba_at, DiffReport, WorstPixel, DIFF_GAIN, WORST_LIMIT};
pub use error::RenderError;
pub use overlay::{
    overlay_instances, OverlayKind, ScreenOverlay, INITIAL_OVERLAY_CAPACITY, OVERLAY_RECT,
    OVERLAY_UV,
};
#[cfg(feature = "winit")]
pub use renderer::window_surface_size;
pub use renderer::{EyeCareMode, Renderer, FRAME_FORMAT, MAX_ATLAS_PAGES};
pub use scaler::{fit_scale, integer_scale, FitScaler, ScaleMode, Scaler, LOGICAL_H, LOGICAL_W};
pub use sdf::{clamp_scissor, SdfBatch, SdfPrimitive};
pub use sprite::{BlendMode, PagedSprite, SpriteInstance};
pub use text::{
    font_source_covers, layout_box, logical_item_bounds, map_text_item_to_physical, missing_glyphs,
    substitute_missing, LayeredText, LayoutBox, Outline, SharedFontBytes, TextAlign, TextError,
    TextItem, TextRenderer, TextStats, AUTO_BOX_THRESHOLD, LINE_HEIGHT_FACTOR, MAX_SIZE_PX,
    MIN_SIZE_PX, REPLACEMENT_CHAR,
};
