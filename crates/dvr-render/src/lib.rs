//! # dvr-render
//!
//! The GPU painting layer of **DVR**, UAR's native rendering stack. Where a browser turns HTML/CSS into
//! pixels, this crate turns a DVR display list — rectangles, rounded rectangles, images and text — into a
//! wgpu/WGSL frame presented straight to a window surface. It draws everything itself: there is no DOM, no
//! WebView and no layout engine here.
//!
//! ## Shape of a frame
//!
//! [`Renderer::new`] brings up instance → surface → adapter → device/queue and builds the four pipelines from
//! the WGSL in `shaders/`. The application then records one frame — [`Renderer::rect`], [`Renderer::rrect`],
//! [`Renderer::image`], [`Renderer::text`] — and hands it to [`Renderer::present`], which uploads the instance
//! data, encodes a single render pass (cleared to the configured background) and submits it.
//!
//! ## Isolation from windowing
//!
//! The renderer takes a platform window only as a value convertible into a [`wgpu::SurfaceTarget`], so it is
//! handed an `Arc<Window>` by `dvr-window` and never names winit itself. That keeps the GPU and windowing
//! backends independently replaceable — the runtime's whole "one representation, swappable presentation"
//! premise in miniature.
//!
//! ## Milestone-1 limits
//!
//! Rounded rectangles use a per-corner SDF (no strokes/shadows/clip paths yet); text is a single horizontal
//! run with no kerning or shaping (the HarfBuzz seam is [`text`]); images are RGBA uploaded once with no
//! mipmaps or atlas packing. Colour is authored in sRGB and, where the surface allows it, targeted at a
//! non-sRGB format so no double gamma transform occurs.

mod instance;
mod pack;
mod renderer;
mod text;

pub use instance::{Globals, RRectInstance, RectInstance, TexInstance, TextInstance, to_ndc};
pub use pack::{ShelfPacker, Slot};
pub use renderer::{ImageHandle, Renderer};
pub use text::{Glyph, GlyphAtlas};

// The windowing types re-enter only as a surface target; the renderer must not depend on winit.
pub use wgpu;
