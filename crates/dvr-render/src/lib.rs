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
//!
//! ## Milestone 6: the device side of the resource lifecycle
//!
//! [`dvr_resource`] decides what an asset *is* and when it may be forgotten; the `resource` module is the only place
//! that decision meets a `wgpu` device. An application registers images with a [`ResourceHost`], calls
//! [`Renderer::sync_resources`] once per frame, and hands [`Renderer::resource_images`] to the drawing code it
//! already had: one texture per distinct content, uploads capped per frame, a texture that outlives the resource
//! that created it while another still draws, and every device figure reported as the estimate it is.
//!
//! Fonts go through the same engine ([`Renderer::font_of`], [`Renderer::sync_fonts`]) and end up in the glyph atlas,
//! whose cache is owned by the renderer: glyphs are reused until they are not drawn for a while, a replaced face
//! cannot be sampled through its predecessor, and a text change costs the atlas rows it touched rather than the
//! megabyte it lives in.

mod cache;
mod change;
mod composition;
mod damage;
mod incremental;
mod instance;
mod pack;
mod renderer;
mod resource;
mod scene;
mod slots;
mod stats;
mod text;

// Milestone 5 render cache: subtree fingerprinting and a bounded, dependency-aware command cache.
pub use cache::{CacheStats, Fingerprint, RenderCache, RenderCacheEntry, subtree_fingerprints};
// Milestone 5 composition: the CPU scheduler and the GPU compositor behind it.
pub use composition::{
    Compositor, GpuWork, IncrementalReport, Pixels, PlanKind, RenderPlan, Scheduler,
    SchedulerConfig,
};
// Milestone 5 scene→damage bridge.
pub use change::{ChangeKind, FrameChange, analyse};
// Milestone 5 damage tracking: GPU-free region maths, merging and the per-frame tracker.
pub use damage::{DamageRegion, DamageTracker, MergeConfig, merge};
// Milestone 5 pipeline facade: diff → damage → cache → schedule → partial GPU frame → blit.
pub use incremental::{FrameOutcome, IncrementalConfig, IncrementalPipeline};
pub use instance::{Globals, RRectInstance, RectInstance, TexInstance, TextInstance, to_ndc};
pub use pack::{ShelfPacker, Slot};
pub use renderer::{
    DEFAULT_GLYPH_MAX_AGE, DeviceLossReport, ImageHandle, Renderer, ResourceDamage,
};
// Milestone 6 GPU store: the device half of the resource lifecycle, which is the only place `dvr-resource` and
// `wgpu` meet. The logical API is re-exported so an application needs no extra dependency to drive it: the
// configuration types are included, because a program that sets a memory budget should not have to know that a
// second crate is behind it.
pub use dvr_resource::{
    AssetBudget, AssetLimits, AssetOrigin, ContentFingerprint, DecodedImage, DeviceStats,
    EvictionPolicy, LoaderConfig, MemoryBudget, ResourceHandle, ResourceHost, ResourceKind,
    ResourceState, ResourceStats, SubmitOutcome,
};
pub use resource::{GpuBudget, GpuStats, GpuSyncReport};
// Milestone 2 scene bridge: the GPU-free command list and the snapshot→command conversion (testable headless).
pub use scene::{SceneCommand, node_commands, snapshot_commands};
pub use stats::{CumulativeStats, RenderStats};
// Milestone 6 text: the face registry, the CPU glyph cache and the one texture they share.
pub use text::{
    DirtyRows, FontSlot, FontSyncReport, Fonts, Glyph, GlyphAtlas, GlyphKey, GlyphStats,
    GlyphStore, Ink,
};

// The windowing types re-enter only as a surface target; the renderer must not depend on winit.
pub use wgpu;
