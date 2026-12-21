//! The wgpu painting backend.
//!
//! [`Renderer`] owns the GPU objects a DVR frame needs — instance, adapter, device, queue, surface, the four
//! pipelines (rect, rounded-rect, image, text) and the glyph atlas — and exposes a record-then-present model:
//! the app calls [`Renderer::rect`], [`Renderer::rrect`], [`Renderer::image`] and [`Renderer::text`] to build a
//! display list for one frame, then [`Renderer::present`] encodes it into a single render pass and submits it.
//! Transient swapchain failures (surface lost / out of date / timeout) are absorbed by reconfiguring and
//! skipping the frame, so the caller's loop keeps running across window moves and driver resets.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dvr_core::{Color, Corners, Error, Rect, Result, RuntimeConfig};
use dvr_resource::{DeviceStats, ResourceHandle, ResourceHost, ResourceVersions};
use dvr_scene::{NodeId, Paint, ResourceId, SceneSnapshot};
use wgpu::util::DeviceExt;

use crate::cache::{RenderCache, RenderCacheEntry, subtree_fingerprints};
use crate::change::FrameChange;
use crate::composition::{Compositor, GpuWork, IncrementalReport, Pixels, PlanKind, RenderPlan};
use crate::instance::{Globals, RRectInstance, RectInstance, TexInstance, TextInstance, UNIT_QUAD};
use crate::resource::{
    GpuBudget, GpuStats, GpuSyncReport, Realization, ResourceGpu, expected_realization,
};
use crate::scene::{SceneCommand, node_commands, record_commands};
use crate::text::{FontSyncReport, Fonts, GlyphAtlas, GlyphStats};

const RECT_SHADER: &str = include_str!("../shaders/rect.wgsl");
const RRECT_SHADER: &str = include_str!("../shaders/rrect.wgsl");
const IMAGE_SHADER: &str = include_str!("../shaders/image.wgsl");
const TEXT_SHADER: &str = include_str!("../shaders/text.wgsl");

const ATLAS_W: u32 = 1024;
const ATLAS_H: u32 = 1024;

/// How many frames a glyph may go undrawn and still be kept through a compaction.
///
/// A glyph that is on screen is asked for every frame, so its age is always zero; this is the grace period for one
/// that is briefly off screen (a page swap, an alternating animation) before its atlas space is reclaimed.
pub const DEFAULT_GLYPH_MAX_AGE: u64 = 4;

/// An opaque handle to an uploaded image, returned by [`Renderer::upload_image`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageHandle(u32);

struct ImageTex {
    // Kept alive so the texture outlives the bind group that samples it; the view is owned by the bind group.
    #[allow(dead_code)]
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

/// One node's tessellated instances, the unit of attribution the incremental pipeline repaints by.
///
/// The shapes are kept split per pipeline (as [`Renderer::present`] does) so a region can be rebuilt with one
/// batched draw per pipeline. A batch is cheap to move between frames, which is what makes "keep the nodes that
/// did not change" a real saving rather than a claim.
#[derive(Clone, Debug, Default)]
pub(crate) struct DrawBatch {
    rects: Vec<RectInstance>,
    rrects: Vec<RRectInstance>,
    images: Vec<(ImageHandle, Rect)>,
    texts: Vec<TextInstance>,
}

/// Instance buffers uploaded for one draw sequence, kept alive for the lifetime of the pass that binds them.
struct Batches {
    rect: Option<wgpu::Buffer>,
    rect_n: u32,
    rrect: Option<wgpu::Buffer>,
    rrect_n: u32,
    text: Option<wgpu::Buffer>,
    text_n: u32,
    image: Option<wgpu::Buffer>,
    images: Vec<(ImageHandle, Rect)>,
}

/// The static GPU objects every backend needs — windowed or offscreen: layouts, buffers, pipelines, atlas.
///
/// The atlas itself is owned by the [`Renderer`] (which is what lets [`Renderer::recover_device`] keep its cached
/// glyphs while replacing the texture behind them); `Shared` holds only the binding that samples it.
struct Shared {
    globals_buf: wgpu::Buffer,
    globals_bind: wgpu::BindGroup,
    globals_bgl: wgpu::BindGroupLayout,
    quad_buf: wgpu::Buffer,
    rect_pipe: wgpu::RenderPipeline,
    rrect_pipe: wgpu::RenderPipeline,
    image_pipe: wgpu::RenderPipeline,
    text_pipe: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    texture_bgl: wgpu::BindGroupLayout,
    atlas_bind: wgpu::BindGroup,
}

/// What one device-loss boundary gave up, and what it re-armed. Every number is a count of *device* objects;
/// the logical identities and their CPU bytes are untouched, which is the point of the boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceLossReport {
    /// Texture handles dropped: application uploads and the engine's realizations alike.
    pub textures: usize,
    /// Resources the engine pulled back out of a realized state, so a later sync re-realizes them.
    pub resources: usize,
    /// Cached node batches discarded — every one of them named a texture or an atlas that no longer exists.
    pub batches: usize,
    /// Glyph entries kept alive. The atlas' CPU mirror survives a device loss, so a recovery re-uploads shapes
    /// instead of rasterizing them again; this is the number that did *not* have to be re-made.
    pub glyphs_retained: usize,
}

/// What the resource engine has moved that the next frame has yet to pay for — the §16 bridge, in the shape a
/// frame loop can log. Every field is a count of pending work, and all of them go to zero when
/// [`IncrementalPipeline::render`] folds the damage into a frame (or when [`Renderer::present`] draws a whole
/// frame, which needs no damage because it caches nothing).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceDamage {
    /// Resources whose content version moved, or which vanished, since the last fold.
    pub resources: usize,
    /// Faces whose bytes were replaced, or whose font resource is gone, since the last fold.
    pub faces: usize,
    /// A texture was destroyed or created since the last fold, so a cached batch may name something other than what
    /// its resource draws now.
    pub stale_batches: bool,
}

impl ResourceDamage {
    /// Nothing owed: the resource engine has no claim on the next frame.
    pub fn is_clean(&self) -> bool {
        self.resources == 0 && self.faces == 0 && !self.stale_batches
    }
}

/// One content change the renderer has noticed and has yet to see drawn.
///
/// `want` names the realization the new bytes need, recorded while the host was in reach. The fold compares it with
/// what the store holds afterwards, which is how a change whose upload the frame budget deferred keeps its damage
/// rather than being reported as a frame that needed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingContent {
    /// Whose bytes, at which version: the group's canonical and its version, so a follower is satisfied by the
    /// texture its group already shares.
    want: Realization,
    /// Whether the store already had these bytes on the device when the change arrived — the usual case, where the
    /// version bump and the upload happen in one [`Renderer::sync_resources`]. Such a change is paid for by the very
    /// next frame and does not need a second one.
    on_arrival: bool,
    /// Whether a frame has folded this change into its damage already.
    folded: bool,
}

/// A GPU renderer bound to one window surface.
pub struct Renderer {
    /// `None` for the offscreen renderer built by [`Renderer::new_headless`], which has no surface to present.
    surface: Option<wgpu::Surface<'static>>,
    /// Kept for the device-loss boundary: a replacement device is requested from the same instance, so recovery
    /// needs no new window and no second wgpu abstraction.
    instance: wgpu::Instance,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    clear: Color,
    /// Set by wgpu's device-lost callback and by [`Renderer::handle_device_loss`]. Shared because the callback is
    /// `Send + 'static` and outlives any borrow of the renderer.
    lost: Arc<AtomicBool>,
    /// Which device this renderer is on: 1 for the one it was built with, one more after each recovery. Texture
    /// handles are never reused across a generation, so a handle from a dead device can only ever miss.
    device_generation: u64,

    globals_buf: wgpu::Buffer,
    globals_bind: wgpu::BindGroup,
    quad_buf: wgpu::Buffer,

    rect_pipe: wgpu::RenderPipeline,
    rrect_pipe: wgpu::RenderPipeline,
    image_pipe: wgpu::RenderPipeline,
    text_pipe: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,

    rects: Vec<RectInstance>,
    rrects: Vec<RRectInstance>,
    images: Vec<(ImageHandle, Rect)>,
    texts: Vec<TextInstance>,

    image_bgl: wgpu::BindGroupLayout,
    globals_bgl: wgpu::BindGroupLayout,
    images_map: HashMap<u32, ImageTex>,
    next_image: u32,
    /// Milestone 6: the textures the resource engine has realized on this device, keyed by content rather than by
    /// handle, with their users and their accounting (see [`crate::resource`]).
    resources: ResourceGpu,
    /// Milestone 6 §16: the versions this renderer has accounted for, which is what turns a resource change into
    /// damage instead of into a stale frame. [`Renderer::handle_device_loss`] clears it, because after a rebuild no
    /// realization anybody cached can be trusted.
    versions: ResourceVersions,
    /// Content that has moved and not yet been drawn, each with the realization its change is waiting for.
    content: HashMap<ResourceId, PendingContent>,
    /// Resources the engine no longer holds. Folded once — the nodes still naming one must stop showing pixels of an
    /// asset that is gone — and then forgotten, so a dead id cannot make a frame dirty forever.
    vanished: HashSet<ResourceId>,
    /// Faces whose bytes were replaced, or whose font resource is gone, so a batch recorded from the shapes the old
    /// face produced cannot be reused.
    moved_faces: HashSet<u32>,
    /// A texture was destroyed since the last fold, so a cached batch may still name one that is not there.
    stale_batches: bool,

    /// The loaded faces, their identity and their epochs (see [`crate::text`]).
    fonts: Fonts,
    atlas: GlyphAtlas,
    atlas_bind: wgpu::BindGroup,
    /// Which face index each engine font resource was built into, and the atlas's frame-boundary flag:
    /// `atlas_due` is true once a frame has been drawn and cleared until that frame's boundary has run.
    face_of_font: HashMap<ResourceId, u32>,
    glyph_max_age: u64,
    atlas_due: bool,

    /// The persistent intermediate target; `None` until incremental rendering is switched on.
    compositor: Option<Compositor>,
    /// Node-attributed batches, parallel to `batch_nodes` (snapshot order of the last sync).
    node_batches: Vec<DrawBatch>,
    batch_nodes: Vec<NodeId>,
    /// Debug geometry drawn after every node, plus the commands it was built from (see
    /// [`Renderer::set_overlay`]).
    overlay: DrawBatch,
    overlay_commands: Vec<SceneCommand>,
}

impl Renderer {
    /// Bring up the GPU stack for a window surface: instance → surface → adapter → device/queue → pipelines.
    ///
    /// `surface_target` is any `'static` value convertible into a [`wgpu::SurfaceTarget`] — in practice the
    /// `Arc<Window>` handed over by `dvr-window`. Naming only a wgpu type here (never winit) is what keeps
    /// the painting backend independent of the windowing backend.
    pub fn new(
        surface_target: impl Into<wgpu::SurfaceTarget<'static>>,
        window_size: (u32, u32),
        config: &RuntimeConfig,
    ) -> Result<Renderer> {
        let instance = wgpu::Instance::default();
        let surface = instance
            .create_surface(surface_target)
            .map_err(|e| Error::Surface(e.to_string()))?;

        let lost = Arc::new(AtomicBool::new(false));
        let (device, queue, adapter) =
            request_device(&instance, Some(&surface), "dvr.device", &lost)?;

        // Surface configuration: prefer a non-sRGB unorm format so authored colours reach the display
        // without a double gamma transform; fall back to the first supported format.
        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !is_srgb(*f))
            .or_else(|| caps.formats.first().copied())
            .ok_or_else(|| Error::Surface("surface reports no supported formats".into()))?;
        let present_mode = pick_present_mode(&caps.present_modes, config.present_mode);
        let alpha_mode = caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);

        let size = window_size;
        let sc = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.0.max(1),
            height: size.1.max(1),
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&device, &sc);

        let atlas = GlyphAtlas::new(&device, ATLAS_W, ATLAS_H);
        let shared = bootstrap(&device, format, &atlas);

        Ok(Renderer {
            surface: Some(surface),
            instance,
            device,
            queue,
            config: sc,
            clear: config.clear_color,
            lost,
            device_generation: 1,
            globals_buf: shared.globals_buf,
            globals_bind: shared.globals_bind,
            globals_bgl: shared.globals_bgl,
            quad_buf: shared.quad_buf,
            rect_pipe: shared.rect_pipe,
            rrect_pipe: shared.rrect_pipe,
            image_pipe: shared.image_pipe,
            text_pipe: shared.text_pipe,
            sampler: shared.sampler,
            rects: Vec::new(),
            rrects: Vec::new(),
            images: Vec::new(),
            texts: Vec::new(),
            image_bgl: shared.texture_bgl,
            images_map: HashMap::new(),
            next_image: 0,
            resources: ResourceGpu::default(),
            versions: ResourceVersions::new(),
            content: HashMap::new(),
            vanished: HashSet::new(),
            moved_faces: HashSet::new(),
            stale_batches: false,
            fonts: Fonts::new(),
            atlas,
            atlas_bind: shared.atlas_bind,
            face_of_font: HashMap::new(),
            glyph_max_age: DEFAULT_GLYPH_MAX_AGE,
            atlas_due: true,
            compositor: None,
            node_batches: Vec::new(),
            batch_nodes: Vec::new(),
            overlay: DrawBatch::default(),
            overlay_commands: Vec::new(),
        })
    }

    /// Bring up the GPU stack with **no window**: an offscreen target of `size` and nothing to present to.
    ///
    /// This exists so incremental rendering can be *verified* rather than asserted: paint a scene, call
    /// [`Renderer::present_incremental`], then [`Renderer::read_target_pixels`] and compare byte-for-byte with a
    /// full redraw (see `tests/incremental_pixels.rs`). The target format is non-sRGB `Rgba8Unorm`, so readback
    /// bytes equal the authored colours. [`Renderer::present`] is unavailable here and returns an error.
    pub fn new_headless(size: (u32, u32), clear: Color) -> Result<Renderer> {
        let instance = wgpu::Instance::default();
        let lost = Arc::new(AtomicBool::new(false));
        let (device, queue, _adapter) =
            request_device(&instance, None, "dvr.device.offscreen", &lost)?;

        let format = wgpu::TextureFormat::Rgba8Unorm;
        let atlas = GlyphAtlas::new(&device, ATLAS_W, ATLAS_H);
        let shared = bootstrap(&device, format, &atlas);
        let compositor = Compositor::new(
            &device,
            format,
            (size.0.max(1), size.1.max(1)),
            &shared.globals_bgl,
            &shared.texture_bgl,
            &shared.sampler,
        );
        let sc = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.0.max(1),
            height: size.1.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 1,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
        };

        Ok(Renderer {
            surface: None,
            instance,
            device,
            queue,
            config: sc,
            clear,
            lost,
            device_generation: 1,
            globals_buf: shared.globals_buf,
            globals_bind: shared.globals_bind,
            globals_bgl: shared.globals_bgl,
            quad_buf: shared.quad_buf,
            rect_pipe: shared.rect_pipe,
            rrect_pipe: shared.rrect_pipe,
            image_pipe: shared.image_pipe,
            text_pipe: shared.text_pipe,
            sampler: shared.sampler,
            rects: Vec::new(),
            rrects: Vec::new(),
            images: Vec::new(),
            texts: Vec::new(),
            image_bgl: shared.texture_bgl,
            images_map: HashMap::new(),
            next_image: 0,
            resources: ResourceGpu::default(),
            versions: ResourceVersions::new(),
            content: HashMap::new(),
            vanished: HashSet::new(),
            moved_faces: HashSet::new(),
            stale_batches: false,
            fonts: Fonts::new(),
            atlas,
            atlas_bind: shared.atlas_bind,
            face_of_font: HashMap::new(),
            glyph_max_age: DEFAULT_GLYPH_MAX_AGE,
            atlas_due: true,
            compositor: Some(compositor),
            node_batches: Vec::new(),
            batch_nodes: Vec::new(),
            overlay: DrawBatch::default(),
            overlay_commands: Vec::new(),
        })
    }

    /// The surface format shapes must target.
    pub fn surface_format(&self) -> wgpu::TextureFormat {
        self.config.format
    }
    /// Whether this renderer has a window surface to present to (it has none when built by
    /// [`Renderer::new_headless`]).
    pub fn has_surface(&self) -> bool {
        self.surface.is_some()
    }
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
    pub fn sampler(&self) -> &wgpu::Sampler {
        &self.sampler
    }

    /// Reconfigure the swapchain after a resize and rebuild the intermediate target, which loses its pixels —
    /// so the caller's next frame is reported as a full redraw until something is painted again.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.config.width = width.max(1);
        self.config.height = height.max(1);
        if let Some(surface) = self.surface.as_ref() {
            surface.configure(&self.device, &self.config);
        }
        if let Some(comp) = self.compositor.as_mut() {
            comp.resize(&self.device, (self.config.width, self.config.height));
        }
    }

    /// Load a font (TTF/OTF bytes); returns its id for [`Renderer::text`].
    ///
    /// The id is stable for the renderer's lifetime: [`Renderer::replace_font`] swaps the face behind it without
    /// renumbering, so every call site keeps working. Bytes that do not parse are refused — no half-loaded face and
    /// no id are ever handed out.
    pub fn load_font(&mut self, bytes: Vec<u8>) -> Result<u32> {
        self.fonts.add(bytes)
    }

    /// Replace the face behind `font`, keeping its id.
    ///
    /// The id is what callers hold, so a font can be swapped without rebuilding the app. The old face's cached
    /// glyphs are retired immediately (their key carries the face's epoch, so they can never be found again) and
    /// their atlas space is reclaimed at the next frame boundary. The nodes that drew with the face are *owed* a
    /// repaint rather than having their batches thrown away with the rest of the cache: the face is recorded as
    /// moved, and the next incremental frame damages exactly the text that used it (§16).
    pub fn replace_font(&mut self, font: u32, bytes: &[u8]) -> Result<()> {
        self.fonts.replace(font, bytes)?;
        self.atlas.forget_face(font);
        self.moved_faces.insert(font);
        Ok(())
    }

    /// Decode and upload a PNG/JPEG into a texture; returns a handle for [`Renderer::image`].
    pub fn upload_image(&mut self, bytes: &[u8]) -> Result<ImageHandle> {
        self.ensure_live()?;
        let img = image::load_from_memory(bytes)
            .map_err(|e| Error::io("image", std::io::Error::other(e.to_string())))?
            .to_rgba8();
        let (w, h) = img.dimensions();
        Ok(self.insert_texture("dvr.image", w, h, img.as_raw()))
    }

    /// Create an RGBA8 texture from tight rows, bind it for sampling, register it, return its handle.
    ///
    /// The one texture-creation path, shared by the application-driven [`Renderer::upload_image`] above and the
    /// resource-driven [`Renderer::sync_resources`] below, so an image is drawn the same way whoever asked for it.
    fn insert_texture(
        &mut self,
        label: &'static str,
        w: u32,
        h: u32,
        pixels: &[u8],
    ) -> ImageHandle {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        // Rgba8 rows need 256-byte alignment for a buffer->texture copy. image's tight rows generally satisfy
        // it for common widths; write_texture uses wgpu's copy staging so the bytes_per_row we pass is honoured.
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("dvr.image.bind"),
            layout: &self.image_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        let id = self.next_image;
        self.next_image += 1;
        self.images_map.insert(
            id,
            ImageTex {
                texture,
                bind_group,
            },
        );
        ImageHandle(id)
    }

    // ---- Milestone 6: the device side of the resource lifecycle ----

    /// Realize the resource engine's queued work on this device: destroy what it released, then upload what it
    /// has decoded, one texture per distinct content.
    ///
    /// Call once per frame, before recording. Everything here is a device operation, so it belongs on the render
    /// thread — the engine's workers never see a texture, and the engine never sees this one.
    ///
    /// Nothing is created while the device is lost ([`Renderer::is_device_lost`]): the work counters stay at zero
    /// and the engine's queued tickets stay queued, because a texture counted here would be counted on a device that
    /// cannot have one. The records the store still *names* are reported as they are, which is what
    /// [`Renderer::handle_device_loss`] is about to give up. Call this again after
    /// [`Renderer::recover_device`] to realize everything anew.
    ///
    /// Every successful call also reads the engine's versions (§16), so a content change made since the last one
    /// becomes damage the next frame pays for; see [`Renderer::resource_damage`].
    pub fn sync_resources(&mut self, host: &mut ResourceHost) -> GpuSyncReport {
        if self.is_device_lost() {
            let held = self.resources.stats();
            return GpuSyncReport {
                objects: held.objects,
                bytes_held: held.bytes_held,
                ..GpuSyncReport::default()
            };
        }
        // The store needs this renderer's device, queue and texture registry while it holds its own state, so it
        // steps outside `self` for the duration of the call: two owners, one borrow checker, no `RefCell`.
        let mut resources = std::mem::take(&mut self.resources);
        let report = resources.sync(self, host);
        self.resources = resources;
        self.note_resources(host, &report);
        report
    }

    /// §16: turn what the engine moved into damage the next frame owes.
    ///
    /// The engine's version record is the only input, which is the point: a resource replaced under the handle a
    /// scene already names changes nothing the scene diff can see, and the version is what says the pixels showing
    /// the old content are stale. A change is owed only when something realizable backs it — an id with no bytes
    /// behind it draws nothing, so there are no stale pixels to chase — and an id the engine has dropped leaves the
    /// record rather than staying in it, so a dead reference cannot make every frame dirty.
    fn note_resources(&mut self, host: &ResourceHost, report: &GpuSyncReport) {
        self.content
            .retain(|id, _| host.is_live(ResourceHandle::unpack(*id)));
        for id in self.versions.sync(host.registry()) {
            let resource = ResourceHandle::unpack(id);
            if !host.is_live(resource) {
                // Gone rather than changed: its nodes owe one repaint, and no more.
                self.vanished.insert(id);
                continue;
            }
            // A resource with nothing verifiable behind it (`Loading`, `Failed`) draws nothing, so there are no
            // stale pixels to chase. A follower is owed its group's texture, not a copy of its own.
            let Some(want) = expected_realization(host, resource) else {
                continue;
            };
            let on_arrival = self.resources.realized(resource) == Some(want);
            self.content.insert(
                id,
                PendingContent {
                    want,
                    on_arrival,
                    folded: false,
                },
            );
        }
        if report.uploads + report.reuses + report.releases > 0 {
            // The device mapping moved: a texture was created, adopted or destroyed. Whatever a cached batch recorded
            // is now suspect, and a resource can come back under a new handle without its version ever moving (an
            // eviction that re-realizes the same bytes), which no version record would ever report.
            self.stale_batches = true;
        }
    }

    /// The device behind these textures is gone: forget every resource record without touching a dead device, and
    /// report how many objects were held. The engine is notified separately (`ResourceHost::device_lost`); the next
    /// [`Renderer::sync_resources`] realizes again whatever the CPU store can still produce, under new objects.
    ///
    /// This is the store half of [`Renderer::handle_device_loss`], which is what a frame loop should call.
    pub fn forget_resources(&mut self) -> usize {
        self.resources.invalidate()
    }

    /// Create the texture backing one logical resource. Kept `pub(crate)`: a device object may only be created by
    /// the store that will account for it and destroy it.
    pub(crate) fn create_resource_texture(
        &mut self,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> ImageHandle {
        self.insert_texture("dvr.resource", width, height, pixels)
    }

    /// Destroy a resource texture. The engine has already dropped its share of the accounting for it.
    pub(crate) fn drop_resource_texture(&mut self, handle: ImageHandle) {
        self.images_map.remove(&handle.0);
    }

    /// The texture a scene resource draws, or `None` if it is not realized on this device.
    pub fn image_of_resource(&self, resource: ResourceId) -> Option<ImageHandle> {
        self.resources.image_of(resource)
    }

    /// Every drawable resource mapped to its texture handle — the `images` argument [`Renderer::paint_scene`]
    /// and the incremental pipeline already take, so a Milestone-5 frame loop adopts the engine unchanged.
    pub fn resource_images(&self, host: &ResourceHost) -> HashMap<ResourceId, ImageHandle> {
        self.resources.resolved_images(host)
    }

    /// Device numbers for the engine's report: what this renderer holds, which the CPU engine cannot know.
    ///
    /// `uploads` counts every texture this renderer has ever created, application-uploaded ones included, because
    /// that is what "completed since startup" means from here; the resource store's own split is in
    /// [`Renderer::resource_stats`].
    pub fn device_stats(&self) -> DeviceStats {
        let gpu = self.resources.stats();
        DeviceStats {
            // Every live texture in the registry, resource-backed or hand-uploaded.
            gpu_resources: self.images_map.len(),
            pending_uploads: gpu.pending,
            uploads: self.next_image as u64,
            releases: gpu.releases,
        }
    }

    /// The resource store's own accounting.
    pub fn resource_stats(&self) -> GpuStats {
        self.resources.stats()
    }

    /// How much device work one [`Renderer::sync_resources`] call may take on.
    pub fn gpu_budget(&self) -> GpuBudget {
        self.resources.budget()
    }

    pub fn set_gpu_budget(&mut self, budget: GpuBudget) {
        self.resources.set_budget(budget);
    }

    // ---- Milestone 6: fonts and the glyph atlas ----

    /// The face index to draw a font resource with, parsing its bytes the first time it is asked for.
    ///
    /// `None` means there is nothing to draw with: the resource has no retained bytes (still loading, failed,
    /// evicted, never registered as a font) or they do not parse. A bad font is refused without an entry, so a later
    /// call can succeed once the engine has better bytes, and the id handed out never changes when the bytes behind
    /// it are replaced.
    pub fn font_of(&mut self, host: &ResourceHost, resource: ResourceHandle) -> Option<u32> {
        if let Some(&index) = self.face_of_font.get(&resource.pack()) {
            return Some(index);
        }
        let bytes = host.font(resource)?;
        let index = self.fonts.add(bytes.to_vec()).ok()?;
        self.fonts.set_source(
            index,
            (resource.pack(), host.version(resource).unwrap_or(0)),
        );
        self.face_of_font.insert(resource.pack(), index);
        Some(index)
    }

    /// Bring the loaded faces in line with the resource engine.
    ///
    /// The engine's content version is the only signal read: a face remembers the `(resource, version)` pair its
    /// bytes came from, so a replaced font is noticed through the same versioning M5 change detection uses rather
    /// than by a second way of tracking edits. Replacement keeps the index and raises the epoch, which retires the
    /// predecessor's glyphs by making them unreachable; a resource that is gone gives up its face and its glyphs.
    /// Bytes that no longer parse leave the working face exactly as it was and are counted, never panicked on.
    ///
    /// Call once per frame, before recording text — the same place as [`Renderer::sync_resources`]. A face whose
    /// bytes were replaced makes the nodes drawing it owed a repaint ([`Renderer::resource_damage`]); the shapes
    /// retired with it are reclaimed at the next frame boundary, so a font change costs its own regions.
    pub fn sync_fonts(&mut self, host: &ResourceHost) -> FontSyncReport {
        let mut report = FontSyncReport::default();
        let mut released = Vec::new();
        for (&id, &index) in &self.face_of_font {
            let resource = ResourceHandle::unpack(id);
            // No version means no live identity: `stale` below, never a face kept on trust.
            let Some(version) = host.version(resource) else {
                released.push((id, index));
                continue;
            };
            if self.fonts.source(index) == Some((id, version)) {
                continue;
            }
            if self.fonts.failed(index) == Some((id, version)) {
                // These exact bytes already refused to parse. Reporting them once is honest; re-parsing them every
                // frame is how a broken asset would turn into a permanent per-frame cost.
                continue;
            }
            match host.font(resource) {
                None => {
                    // The identity is live but its bytes are not resident (evicted from the CPU store, or the load
                    // failed since): keep drawing the face those bytes built. Dropping to no text here would turn a
                    // cache decision into a visual regression.
                }
                Some(bytes) => match self.fonts.replace(index, bytes) {
                    Ok(_) => {
                        self.fonts.set_source(index, (id, version));
                        report.replaced += 1;
                        report.glyphs_retired += self.atlas.forget_face(index);
                        // §16: the batches that recorded this face's shapes name glyphs that no longer exist.
                        self.moved_faces.insert(index);
                    }
                    Err(_) => {
                        self.fonts.note_failed(index, (id, version));
                        report.failed += 1;
                    }
                },
            }
        }
        for (id, index) in released {
            self.face_of_font.remove(&id);
            self.fonts.forget_source(id);
            report.released += 1;
            report.glyphs_retired += self.atlas.forget_face(index);
            self.moved_faces.insert(index);
        }
        report
    }

    /// The glyph cache's own numbers — resident entries, reuse, refusals, evictions, rebuilds, bytes.
    pub fn glyph_stats(&self) -> GlyphStats {
        self.atlas.stats()
    }

    /// How many undrawn frames a glyph survives a compaction through (see [`DEFAULT_GLYPH_MAX_AGE`]).
    pub fn set_glyph_max_age(&mut self, frames: u64) {
        self.glyph_max_age = frames;
    }

    pub fn glyph_max_age(&self) -> u64 {
        self.glyph_max_age
    }

    /// The atlas's frame boundary: advance its clock and, when a glyph was refused for want of room, re-pack it.
    ///
    /// Runs at the point a frame's recording begins — [`Renderer::clear_frame`], [`Renderer::paint_scene`] or
    /// [`Renderer::sync_scene_batches`], whichever comes first — and re-arms when a frame is drawn, so it happens
    /// exactly once per frame and never after the glyph positions have already been recorded. Surviving glyphs move
    /// during a re-pack, so the cached node batches (recorded glyph positions) and the target go with them and the
    /// frame re-records everything. Between boundaries a text change costs the rows it touched.
    pub(crate) fn atlas_frame_boundary(&mut self) {
        if !self.atlas_due {
            return;
        }
        self.atlas_due = false;
        self.atlas.begin_frame(self.glyph_max_age);
        if self.atlas.rebuilt() {
            self.reset_node_batches();
        }
    }

    // ---- Milestone 6 §16: resource changes into frame damage ----

    /// What the engine has moved that no frame has paid for yet.
    ///
    /// A clean report means the resource system has no claim on the next frame: every content change it noticed has
    /// been folded into damage, and every texture it destroyed has been accounted for by the batches that named it.
    /// The records go clean when [`IncrementalPipeline::render`] pays for them, when [`Renderer::present`] draws a
    /// whole frame, or when [`Renderer::reset_node_batches`] leaves nothing cached to be stale.
    pub fn resource_damage(&self) -> ResourceDamage {
        ResourceDamage {
            resources: self.content.len() + self.vanished.len(),
            faces: self.moved_faces.len(),
            stale_batches: self.stale_batches,
        }
    }

    /// The paths that cache nothing pay for a resource change by drawing it, so they take the debt with them.
    fn clear_resource_damage(&mut self) {
        self.content.clear();
        self.vanished.clear();
        self.moved_faces.clear();
        self.stale_batches = false;
    }

    /// Fold the resource changes into `change`, between [`crate::change::analyse`] and the scheduler's decision.
    ///
    /// This is the §16 seam, and it deliberately has nothing to say about *how much* to repaint. Three kinds of
    /// stale arrive here that a scene diff cannot see, because the node itself never changed: an image whose content
    /// version moved, or whose resource is gone; text recorded from a face whose bytes have since been replaced; and
    /// a cached batch naming a texture that has been destroyed. Each one is added to the frame's change report as
    /// the paint difference it is — box into the damage tracker, id into the invalidation set, out of the reuse
    /// count — so merging, the coverage threshold and whole-region reconstruction apply to a hot-swapped icon
    /// exactly as they apply to a moved node. The resource system does not bypass M5 invalidation because it does
    /// not invalidate anything itself: it tells M5 what changed, and M5 decides.
    ///
    /// Returns how many nodes the fold newly damaged, and retires what this frame has been given the pixels to draw.
    /// An owed content change survives while the store has not realized those exact bytes, which is what keeps an
    /// upload deferred by the frame budget from being reported as a frame that needed nothing.
    pub(crate) fn fold_resource_damage(
        &mut self,
        snapshot: &SceneSnapshot,
        change: &mut FrameChange,
    ) -> usize {
        let mut damaged = 0usize;
        if !self.content.is_empty() || !self.vanished.is_empty() {
            let owed: HashSet<ResourceId> = self
                .content
                .keys()
                .chain(self.vanished.iter())
                .copied()
                .collect();
            for node in snapshot.nodes() {
                let Paint::Image { resource } = &node.paint else {
                    continue;
                };
                if owed.contains(resource) && change.damage_external(node) {
                    damaged += 1;
                }
            }
            let mut retained = HashMap::new();
            for (id, mut pending) in self.content.drain() {
                let drawn =
                    self.resources.realized(ResourceHandle::unpack(id)) == Some(pending.want);
                if drawn && (pending.folded || pending.on_arrival) {
                    continue;
                }
                pending.folded = true;
                retained.insert(id, pending);
            }
            self.content = retained;
            self.vanished.clear();
        }
        if !self.moved_faces.is_empty() {
            let faces = std::mem::take(&mut self.moved_faces);
            for node in snapshot.nodes() {
                let font = match &node.paint {
                    Paint::Text { font, .. } | Paint::Button { font, .. } => *font,
                    _ => continue,
                };
                if faces.contains(&font) && change.damage_external(node) {
                    damaged += 1;
                }
            }
        }
        if self.stale_batches {
            self.stale_batches = false;
            // Only a batch this frame would *reuse* can draw the wrong object, and a batch is reused exactly when its
            // node sits at the same index with the same identity — the rule [`Renderer::sync_scene_batches`] applies,
            // checked here so the repair costs one node's box instead of the whole cache. A node that moved, changed
            // index or is new is rebuilt regardless, so it cannot be stale.
            for (i, node) in snapshot.nodes().iter().enumerate() {
                if self.batch_nodes.get(i) != Some(&node.id) {
                    continue;
                }
                let Paint::Image { resource } = &node.paint else {
                    continue;
                };
                // What the resource draws now, against what the cached batch would draw: a handle that has since been
                // destroyed is wrong, and so is a batch that recorded nothing for a resource the store has realized.
                let now = self.resources.image_of(*resource);
                let Some(batch) = self.node_batches.get(i) else {
                    continue;
                };
                let stale = match now {
                    Some(handle) => !batch.images.iter().any(|(got, _)| *got == handle),
                    None => !batch.images.is_empty(),
                };
                if stale && change.damage_external(node) {
                    damaged += 1;
                }
            }
        }
        damaged
    }

    // ---- Milestone 6: the device-loss boundary ----

    /// Whether the device behind every object this renderer holds is gone.
    ///
    /// wgpu reports a loss through a callback (a driver reset, a `Device::destroy`, an instance shutdown), which
    /// fires while the device is being polled — so [`Renderer::wait_gpu`] and the readback paths are what turn a
    /// silent reset into this flag. It is also set directly by [`Renderer::handle_device_loss`], for a caller that
    /// learns of a loss some other way.
    pub fn is_device_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// How many devices this renderer has had: 1 for the one it was built with, one more after each
    /// [`Renderer::recover_device`].
    ///
    /// A texture handle belongs to the generation that minted it. Handles are never reused across a rebuild, so a
    /// stale one cannot draw another device's pixels — it simply is not in the registry, and the shape is skipped.
    pub fn device_generation(&self) -> u64 {
        self.device_generation
    }

    /// The boundary's first half: give up every device object, keep every logical resource.
    ///
    /// This is the part that must happen *before* a dead device is touched again, and it never calls into one: the
    /// driver has already destroyed what these handles named, so the records are forgotten rather than freed, the
    /// engine is told that nothing is realized any more (its ids, versions and CPU bytes survive — see
    /// [`dvr_resource::ResourceHost::device_lost`]), and the planning caches that recorded texture coordinates into
    /// a dead atlas are dropped. The glyph cache is *not* dropped: its CPU mirror is the durable form of an atlas,
    /// which is why a recovery re-uploads shapes instead of rasterizing them again.
    ///
    /// Idempotent, so a frame loop may call it on every frame it notices a loss.
    pub fn handle_device_loss(&mut self, host: &mut ResourceHost) -> DeviceLossReport {
        self.lost.store(true, Ordering::Release);
        // Every texture lives in this map, whether the application uploaded it or the engine realized it.
        let textures = self.images_map.len();
        self.images_map.clear();
        let resources = host.device_lost();
        self.forget_resources();
        // §16 and §15 together: nothing this renderer accounted for survives the device that held it. Clearing the
        // version record means the first sync after a recovery reports every live resource as changed, which is what
        // carries the rebuilt textures onto the screen.
        self.versions.clear();
        let glyphs_retained = self.atlas.len();
        // Batches and the intermediate target both hold pixels or coordinates of the device that is gone.
        let batches = self.node_batches.len();
        self.reset_node_batches();
        DeviceLossReport {
            textures,
            resources,
            batches,
            glyphs_retained,
        }
    }

    /// The boundary's second half: put a working device under the renderer again.
    ///
    /// Runs [`Renderer::handle_device_loss`] first, so the caller cannot forget it, then requests a replacement
    /// device from the same instance and rebuilds the static objects, the atlas texture and the intermediate target
    /// from CPU state. The application keeps its `ResourceHandle`s and its `Scene`; what it must not keep is a
    /// texture handle — the next [`Renderer::sync_resources`] plus [`Renderer::resource_images`] produces the new
    /// mapping, and the version reset means M5 change detection treats every resource as changed.
    ///
    /// A failure is returned, not absorbed, and the renderer is left exactly as it was: lost, with the previous
    /// generation's records already given up. Nothing is half-rebuilt — a device is installed only once its
    /// surface can actually be configured against it. Recovery is *not* automatic: wgpu cannot promise that a lost
    /// device can be replaced while the window is alive, so the caller decides whether to retry, rebuild the
    /// window, or shut down.
    pub fn recover_device(&mut self, host: &mut ResourceHost) -> Result<DeviceLossReport> {
        let report = self.handle_device_loss(host);
        let (device, queue, adapter) = request_device(
            &self.instance,
            self.surface.as_ref(),
            "dvr.device.recovered",
            &self.lost,
        )?;
        // A surface that the new adapter cannot present would fail later, inside a frame; asking now is cheap and
        // keeps the rebuild all-or-nothing.
        if let Some(surface) = self.surface.as_ref() {
            let caps = surface.get_capabilities(&adapter);
            if !caps.formats.contains(&self.config.format) {
                return Err(Error::Device(format!(
                    "the replacement adapter cannot present {:?}; the window must be recreated",
                    self.config.format
                )));
            }
        }
        // Nothing above mutated the renderer, so the old objects are only given up once a working device exists.
        // They are given up in one scope, in which the previous device is bound *first* and therefore dropped last:
        // a resource torn down after its device has gone has nowhere left to report its teardown to.
        let _dead_device = std::mem::replace(&mut self.device, device);
        let _dead_queue = std::mem::replace(&mut self.queue, queue);
        let incremental = self.compositor.is_some();
        let _dead_target = self.compositor.take();
        let _dead_glyphs = self.atlas.rebuild(&self.device);
        self.device_generation += 1;
        self.lost.store(false, Ordering::Release);
        let shared = bootstrap(&self.device, self.config.format, &self.atlas);
        self.globals_buf = shared.globals_buf;
        self.globals_bind = shared.globals_bind;
        self.globals_bgl = shared.globals_bgl;
        self.quad_buf = shared.quad_buf;
        self.rect_pipe = shared.rect_pipe;
        self.rrect_pipe = shared.rrect_pipe;
        self.image_pipe = shared.image_pipe;
        self.text_pipe = shared.text_pipe;
        self.sampler = shared.sampler;
        self.image_bgl = shared.texture_bgl;
        self.atlas_bind = shared.atlas_bind;
        if let Some(surface) = self.surface.as_ref() {
            // Reconfigure against the device that is now installed, with the old one still alive to be dropped.
            surface.configure(&self.device, &self.config);
        }
        if incremental {
            self.ensure_compositor();
        }
        Ok(report)
    }

    /// The frame paths' common guard. Drawing on a dead device would produce an empty frame plus a wall of driver
    /// errors, which is a worse answer than an explicit one.
    fn ensure_live(&self) -> Result<()> {
        if self.is_device_lost() {
            return Err(Error::Device(
                "device lost; call Renderer::recover_device before drawing again".into(),
            ));
        }
        Ok(())
    }

    // ---- Display-list recording (logical pixel coordinates, top-left origin) ----

    /// Queue a sharp rectangle.
    pub fn rect(&mut self, rect: Rect, color: Color) {
        if !rect.is_empty() {
            self.rects.push(RectInstance::new(rect, color));
        }
    }

    /// Queue a rounded rectangle.
    pub fn rrect(&mut self, rect: Rect, color: Color, corners: Corners) {
        if !rect.is_empty() {
            self.rrects.push(RRectInstance::new(rect, color, corners));
        }
    }

    /// Queue a previously-uploaded image stretched to `rect`.
    pub fn image(&mut self, handle: ImageHandle, rect: Rect) {
        if !rect.is_empty() && self.images_map.contains_key(&handle.0) {
            self.images.push((handle, rect));
        }
    }

    /// Queue a run of text with its top-left corner at `(x, y)`.
    ///
    /// Milestone-1 layout is a single horizontal run: glyphs advance by `advance_width`. No kerning/shaping
    /// (see [`crate::text`]); the baseline is offset by the pixel size rather than true font ascent.
    ///
    /// An unknown `font` records nothing. A glyph the atlas cannot pack is skipped rather than dropping the run,
    /// and its missing room is what triggers the next [`Renderer::sync_scene_batches`] to re-pack the atlas.
    pub fn text(&mut self, font: u32, s: &str, x: f32, y: f32, px: f32, color: Color) {
        // The face identity (index + epoch) is part of every glyph key, so a replaced font is never drawn from its
        // predecessor's pixels even while both are still in the cache.
        let Some(face) = self.fonts.slot(font) else {
            return;
        };
        let Some(face_font) = self.fonts.get(font) else {
            return;
        };
        let mut pen_x = x;
        for ch in s.chars() {
            let g = match self.atlas.glyph(face_font, face, ch, px) {
                Some(g) => g,
                None => continue, // atlas full: skip this glyph rather than dropping the whole run
            };
            if g.w > 0.0 && g.h > 0.0 {
                let gx = pen_x + g.left;
                let gy = y + (px - g.top); // top is above baseline; baseline sits ~px below the box top
                self.texts.push(TextInstance {
                    rect: [gx, gy, g.w, g.h],
                    uv: g.uv,
                    color: [color.r, color.g, color.b, color.a],
                });
            }
            pen_x += g.advance;
        }
    }

    /// Encode the accumulated display list into one render pass, submit and present.
    ///
    /// Returns `Ok(true)` if a frame was drawn, `Ok(false)` if it was skipped (a transient swapchain error
    /// handled by reconfiguring). Any hard error is returned for the caller to decide on.
    ///
    /// This is the original whole-frame path and stays that way: it never consults damage or the cache, so an
    /// application that does not opt into incremental rendering behaves exactly as it did before Milestone 5.
    pub fn present(&mut self) -> Result<bool> {
        self.ensure_live()?;
        let output = match self.surface.as_ref().map(|s| s.get_current_texture()) {
            None => {
                return Err(Error::Surface(
                    "offscreen renderer has no surface to present to".into(),
                ));
            }
            Some(Ok(o)) => o,
            Some(Err(e)) => return self.handle_surface_error(&e).map(|()| false),
        };
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        self.upload_atlas_and_globals();

        // Upload instance data as owned buffers before opening the pass, so the pass borrows locals rather
        // than `&mut self` — wgpu buffers are immutable once created and a pass holds its buffer bindings.
        let batches = self.prepare_parts(&self.rects, &self.rrects, &self.texts, &self.images);

        let clear = to_wgpu_color(self.clear);
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("dvr.encoder"),
            });
        {
            let att = [Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })];
            let desc = wgpu::RenderPassDescriptor {
                label: Some("dvr.pass"),
                color_attachments: &att,
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            };
            let mut pass = encoder.begin_render_pass(&desc);
            self.encode(&mut pass, &batches);
        }

        self.queue.submit(Some(encoder.finish()));
        // wgpu 24's `present` is infallible; swapchain failures surface on the next `get_current_texture`,
        // which the frame loop already routes through `handle_surface_error`.
        output.present();
        // The whole frame was recorded from the mapping the caller has just been given, so no resource change can
        // be stale inside it: this path pays for a change by drawing it rather than by damaging it.
        self.clear_resource_damage();
        Ok(true)
    }

    /// Forget the previous frame's display list; call before recording the next.
    ///
    /// Only the unattributed (Milestone 1) lists are cleared — the node-attributed batches that
    /// [`Renderer::present_incremental`] replays are persistent state owned by [`Renderer::sync_scene_batches`].
    pub fn clear_frame(&mut self) {
        self.atlas_frame_boundary();
        self.rects.clear();
        self.rrects.clear();
        self.images.clear();
        self.texts.clear();
    }

    // ---- Incremental rendering (Milestone 5) ----

    /// The pixel size everything is measured against: the surface (or offscreen target) dimensions.
    pub fn target_size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// Allocate the persistent intermediate target, switching incremental rendering on (it is off by default,
    /// so [`Renderer::present`] is unaffected until this is called).
    pub fn set_incremental(&mut self, enabled: bool) {
        if enabled {
            self.ensure_compositor();
        } else {
            self.compositor = None;
            self.reset_node_batches();
        }
    }

    pub fn is_incremental(&self) -> bool {
        self.compositor.is_some()
    }

    /// Whether the target holds pixels a partial frame may patch. `false` after a resize, an invalidation or
    /// before the first paint — the scheduler turns that into a full redraw.
    pub fn target_valid(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.is_valid())
    }

    /// Forget the target's pixels: the next incremental frame repaints everything. The correct response to a
    /// window move, a debug overlay change, or any external write to the surface.
    pub fn invalidate_target(&mut self) {
        if let Some(comp) = self.compositor.as_mut() {
            comp.invalidate();
        }
    }

    /// Drop every cached node batch and the reusable target (scene swap, format change, tests).
    pub fn reset_node_batches(&mut self) {
        self.node_batches.clear();
        self.batch_nodes.clear();
        self.overlay = DrawBatch::default();
        self.invalidate_target();
        // With no cached batch and no cached pixel the next frame repaints everything, so a resource change still
        // owed a repaint is paid by that frame. Keeping its damage would only make the frame after it dirty as well.
        self.clear_resource_damage();
    }

    /// Rebuild the node-attributed batches for `snapshot`, given what [`crate::change::analyse`] found.
    ///
    /// A node the change report leaves untouched keeps the batch it already has — no command projection, no
    /// glyph lookup, no instance building. A node that must be rebuilt first asks `cache` for its command list
    /// (validated against the subtree fingerprint, so a descendant edit invalidates its ancestors too — never a
    /// hash-only hit). Returns `(rebuilt, kept)`.
    pub fn sync_scene_batches(
        &mut self,
        snapshot: &SceneSnapshot,
        change: &FrameChange,
        cache: &mut RenderCache,
        images: &HashMap<ResourceId, ImageHandle>,
    ) -> (usize, usize) {
        // The incremental frame's recording start: a re-pack here discards the batches about to be reused.
        self.atlas_frame_boundary();
        let (fingerprints, sizes) = subtree_fingerprints(snapshot);
        let changed: HashSet<NodeId> = change.changed.iter().copied().collect();
        for id in &change.removed {
            cache.invalidate(*id);
        }

        let mut old = std::mem::take(&mut self.node_batches);
        let old_ids = std::mem::take(&mut self.batch_nodes);
        let mut batches: Vec<DrawBatch> = Vec::with_capacity(snapshot.len());
        let mut ids: Vec<NodeId> = Vec::with_capacity(snapshot.len());
        let (mut rebuilt, mut kept) = (0usize, 0usize);

        for (i, node) in snapshot.nodes().iter().enumerate() {
            let unchanged = !changed.contains(&node.id);
            let same_node = old_ids.get(i).is_some_and(|&old| old == node.id);
            if unchanged && same_node && i < old.len() {
                batches.push(std::mem::take(&mut old[i]));
                ids.push(node.id);
                kept += 1;
                continue;
            }
            let cached = if cache.is_valid(node.id, node.version, fingerprints[i], sizes[i]) {
                cache.commands(node.id).map(|c| c.to_vec())
            } else {
                None
            };
            let commands = match cached {
                Some(cached) => cached,
                None => {
                    let built = node_commands(node);
                    let cost = RenderCache::estimate_cost(&built);
                    cache.insert(RenderCacheEntry {
                        id: node.id,
                        version: node.version,
                        fingerprint: fingerprints[i],
                        subtree_size: sizes[i],
                        bounds: node.world,
                        cost_bytes: cost,
                        commands: built.clone(),
                        last_used: 0,
                    });
                    built
                }
            };
            let mut batch = DrawBatch::default();
            self.record_into(&mut batch, &commands, images);
            batches.push(batch);
            ids.push(node.id);
            rebuilt += 1;
        }

        self.node_batches = batches;
        self.batch_nodes = ids;
        (rebuilt, kept)
    }

    /// Record debug geometry (damage outlines) drawn on top of the scene.
    ///
    /// Because the overlay lives outside the node attribution, changing it invalidates the target: the next
    /// frame is a full repaint, which is the honest cost of a visualisation mode.
    pub fn set_overlay(
        &mut self,
        commands: &[SceneCommand],
        images: &HashMap<ResourceId, ImageHandle>,
    ) {
        if commands == self.overlay_commands.as_slice() {
            return;
        }
        self.overlay_commands = commands.to_vec();
        let mut batch = DrawBatch::default();
        self.record_into(&mut batch, commands, images);
        self.overlay = batch;
        self.invalidate_target();
    }

    /// Paint the node batches according to `plan`, then blit the target to the surface.
    ///
    /// The report says what the GPU **actually** did: a [`PlanKind::Partial`] that finds no reusable pixels is
    /// reported as [`GpuWork::Full`] with [`IncrementalReport::fell_back`], never quietly skipped.
    pub fn present_incremental(&mut self, plan: &RenderPlan) -> Result<IncrementalReport> {
        self.ensure_live()?;
        self.ensure_compositor();
        let output = match self.surface.as_ref().map(|s| s.get_current_texture()) {
            None => None,
            Some(Ok(o)) => Some(o),
            Some(Err(e)) => {
                return self.handle_surface_error(&e).map(|()| IncrementalReport {
                    presented: false,
                    work: GpuWork::Skipped,
                    fell_back: false,
                });
            }
        };
        self.upload_atlas_and_globals();

        // A patch or a re-present needs pixels to patch; without them the frame is painted from scratch.
        let size = self.target_size();
        let kind = {
            let comp = self.compositor.as_mut().expect("compositor ensured above");
            comp.resize(&self.device, size);
            if comp.is_valid() {
                plan.kind
            } else {
                PlanKind::Full
            }
        };

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("dvr.encoder.incremental"),
            });
        let mut regions = 0usize;
        {
            let target = self
                .compositor
                .as_ref()
                .expect("compositor ensured above")
                .view();
            match kind {
                PlanKind::Full => {
                    let batches = self.prepare_subset(None);
                    let att = [Some(wgpu::RenderPassColorAttachment {
                        view: target,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(to_wgpu_color(self.clear)),
                            store: wgpu::StoreOp::Store,
                        },
                    })];
                    let desc = wgpu::RenderPassDescriptor {
                        label: Some("dvr.pass.full"),
                        color_attachments: &att,
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                    };
                    let mut pass = encoder.begin_render_pass(&desc);
                    self.encode(&mut pass, &batches);
                    regions = 1;
                }
                PlanKind::Partial => {
                    // Each damaged region is rebuilt from the ground up: every node that touches it, in draw
                    // order, with the previous pixels loaded so untouched regions survive untouched.
                    for (ri, region) in plan.regions.iter().enumerate() {
                        let (x, y, w, h) = region.scissor();
                        if w == 0 || h == 0 {
                            continue;
                        }
                        let nodes = plan.region_nodes.get(ri).map(|v| v.as_slice());
                        let batches = self.prepare_subset(nodes);
                        let att = [Some(wgpu::RenderPassColorAttachment {
                            view: target,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            },
                        })];
                        let desc = wgpu::RenderPassDescriptor {
                            label: Some("dvr.pass.region"),
                            color_attachments: &att,
                            depth_stencil_attachment: None,
                            timestamp_writes: None,
                            occlusion_query_set: None,
                        };
                        let mut pass = encoder.begin_render_pass(&desc);
                        pass.set_scissor_rect(x, y, w, h);
                        self.encode(&mut pass, &batches);
                        regions += 1;
                    }
                }
                PlanKind::NoOp => {}
            }
        }

        if let Some(out) = output.as_ref() {
            let view = out
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            if let Some(comp) = self.compositor.as_ref() {
                comp.blit(&mut encoder, &view, &self.globals_bind, &self.quad_buf);
            }
        }
        self.queue.submit(Some(encoder.finish()));

        let presented = output.is_some();
        if let Some(out) = output {
            out.present();
        }
        if kind != PlanKind::NoOp {
            self.compositor
                .as_mut()
                .expect("compositor ensured above")
                .mark_valid();
        }
        let work = match kind {
            PlanKind::Full => GpuWork::Full,
            PlanKind::Partial => GpuWork::Partial { regions },
            PlanKind::NoOp => GpuWork::NoOp,
        };
        Ok(IncrementalReport {
            presented,
            work,
            fell_back: plan.is_partial() && kind == PlanKind::Full,
        })
    }

    /// Read the intermediate target back as RGBA bytes. A validation path (offscreen correctness tests), not
    /// something a frame loop should call.
    pub fn read_target_pixels(&mut self) -> Result<Pixels> {
        self.ensure_live()?;
        self.ensure_compositor();
        let comp = self
            .compositor
            .as_ref()
            .ok_or_else(|| Error::Config("no intermediate target".into()))?;
        comp.read_back(&self.device, &self.queue)
            .map_err(Error::Device)
    }

    /// Block until the GPU has finished everything submitted so far.
    ///
    /// Submission is asynchronous, so a frame timed without this measures only the CPU side (plan, tessellate,
    /// encode, hand off). Benchmarks time both spans and report them separately — see
    /// `examples/incremental_bench.rs`. A normal frame loop should not call it: waiting here stalls the pipeline.
    pub fn wait_gpu(&self) {
        let _ = self.device.poll(wgpu::Maintain::Wait);
    }

    // ---- Internals ----

    fn ensure_compositor(&mut self) {
        let size = self.target_size();
        if let Some(comp) = self.compositor.as_mut() {
            comp.resize(&self.device, size);
            return;
        }
        self.compositor = Some(Compositor::new(
            &self.device,
            self.config.format,
            size,
            &self.globals_bgl,
            &self.image_bgl,
            &self.sampler,
        ));
    }

    fn upload_atlas_and_globals(&mut self) {
        // The frame is being drawn, so the next one is owed a glyph-atlas boundary.
        self.atlas_due = true;
        self.atlas.upload_if_dirty(&self.queue);
        let (w, h) = self.target_size();
        let globals = Globals::new(w, h);
        self.queue
            .write_buffer(&self.globals_buf, 0, bytemuck::bytes_of(&globals));
    }

    /// Tessellate `commands` into `batch`, reusing the shape and text recording paths verbatim so an
    /// attributed batch can never diverge from what [`Renderer::present`] would have drawn.
    fn record_into(
        &mut self,
        batch: &mut DrawBatch,
        commands: &[SceneCommand],
        images: &HashMap<ResourceId, ImageHandle>,
    ) {
        // The recording methods append to the frame's working lists; swap them out, record, and swap the
        // result into `batch` — one code path, two attributions.
        let mut scratch = DrawBatch::default();
        std::mem::swap(&mut scratch.rects, &mut self.rects);
        std::mem::swap(&mut scratch.rrects, &mut self.rrects);
        std::mem::swap(&mut scratch.images, &mut self.images);
        std::mem::swap(&mut scratch.texts, &mut self.texts);
        record_commands(self, commands, images);
        std::mem::swap(&mut scratch.rects, &mut self.rects);
        std::mem::swap(&mut scratch.rrects, &mut self.rrects);
        std::mem::swap(&mut scratch.images, &mut self.images);
        std::mem::swap(&mut scratch.texts, &mut self.texts);
        batch.rects.extend(scratch.rects);
        batch.rrects.extend(scratch.rrects);
        batch.images.extend(scratch.images);
        batch.texts.extend(scratch.texts);
    }

    /// Flatten the batches `nodes` selects (all of them when `None`) into one draw list, in draw order.
    fn merged(&self, nodes: Option<&[usize]>) -> DrawBatch {
        let mut out = DrawBatch::default();
        let mut order: Vec<usize> = match nodes {
            None => (0..self.node_batches.len()).collect(),
            Some(ix) => ix
                .iter()
                .copied()
                .filter(|i| *i < self.node_batches.len())
                .collect(),
        };
        // A region's node list is produced ascending, but never rely on that: z-order is draw order.
        order.sort_unstable();
        for i in order {
            let b = &self.node_batches[i];
            out.rects.extend(b.rects.iter().copied());
            out.rrects.extend(b.rrects.iter().copied());
            out.images.extend(b.images.iter().copied());
            out.texts.extend(b.texts.iter().copied());
        }
        out.rects.extend(self.overlay.rects.iter().copied());
        out.rrects.extend(self.overlay.rrects.iter().copied());
        out.images.extend(self.overlay.images.iter().copied());
        out.texts.extend(self.overlay.texts.iter().copied());
        out
    }

    fn prepare_subset(&self, nodes: Option<&[usize]>) -> Batches {
        let batch = self.merged(nodes);
        self.prepare_parts(&batch.rects, &batch.rrects, &batch.texts, &batch.images)
    }

    fn prepare_parts(
        &self,
        rects: &[RectInstance],
        rrects: &[RRectInstance],
        texts: &[TextInstance],
        images: &[(ImageHandle, Rect)],
    ) -> Batches {
        let image_insts: Vec<TexInstance> = images
            .iter()
            .map(|(_, r)| TexInstance::new(*r, [0.0, 0.0, 1.0, 1.0]))
            .collect();
        Batches {
            rect: self.upload_instances(rects),
            rect_n: rects.len() as u32,
            rrect: self.upload_instances(rrects),
            rrect_n: rrects.len() as u32,
            text: self.upload_instances(texts),
            text_n: texts.len() as u32,
            image: self.upload_instances(&image_insts),
            images: images.to_vec(),
        }
    }

    /// Issue the four batched draws (rect, rrect, text, then one draw per image) into an open pass.
    fn encode(&self, pass: &mut wgpu::RenderPass<'_>, b: &Batches) {
        if let Some(buf) = b.rect.as_ref() {
            pass.set_pipeline(&self.rect_pipe);
            pass.set_bind_group(0, &self.globals_bind, &[]);
            pass.set_vertex_buffer(0, self.quad_buf.slice(..));
            pass.set_vertex_buffer(1, buf.slice(..));
            pass.draw(0..4, 0..b.rect_n);
        }
        if let Some(buf) = b.rrect.as_ref() {
            pass.set_pipeline(&self.rrect_pipe);
            pass.set_bind_group(0, &self.globals_bind, &[]);
            pass.set_vertex_buffer(0, self.quad_buf.slice(..));
            pass.set_vertex_buffer(1, buf.slice(..));
            pass.draw(0..4, 0..b.rrect_n);
        }
        if let Some(buf) = b.text.as_ref() {
            pass.set_pipeline(&self.text_pipe);
            pass.set_bind_group(0, &self.globals_bind, &[]);
            pass.set_bind_group(1, &self.atlas_bind, &[]);
            pass.set_vertex_buffer(0, self.quad_buf.slice(..));
            pass.set_vertex_buffer(1, buf.slice(..));
            pass.draw(0..4, 0..b.text_n);
        }
        if let Some(buf) = b.image.as_ref() {
            pass.set_pipeline(&self.image_pipe);
            pass.set_bind_group(0, &self.globals_bind, &[]);
            pass.set_vertex_buffer(0, self.quad_buf.slice(..));
            let stride = std::mem::size_of::<TexInstance>() as u64;
            for (idx, (handle, _)) in b.images.iter().enumerate() {
                if let Some(tex) = self.images_map.get(&handle.0) {
                    pass.set_vertex_buffer(
                        1,
                        buf.slice(idx as u64 * stride..(idx as u64 + 1) * stride),
                    );
                    pass.set_bind_group(1, &tex.bind_group, &[]);
                    pass.draw(0..4, 0..1);
                }
            }
        }
    }

    fn upload_instances<T: bytemuck::Pod>(&self, data: &[T]) -> Option<wgpu::Buffer> {
        if data.is_empty() {
            return None;
        }
        Some(
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("dvr.instances"),
                    contents: bytemuck::cast_slice(data),
                    usage: wgpu::BufferUsages::VERTEX,
                }),
        )
    }

    fn handle_surface_error(&mut self, e: &wgpu::SurfaceError) -> Result<()> {
        match e {
            // Recoverable every frame: reconfigure and try again next tick.
            wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated => {
                if let Some(surface) = self.surface.as_ref() {
                    surface.configure(&self.device, &self.config);
                }
                Ok(())
            }
            // No frame budget consumed / presented imperfectly: not fatal.
            wgpu::SurfaceError::Timeout => Ok(()),
            wgpu::SurfaceError::OutOfMemory => Err(Error::OutOfMemory),
            // Any other variant (instance lost, validation): surface a recoverable rebuild the next frame.
            other => Err(Error::Surface(other.to_string())),
        }
    }
}

/// Build every device-bound object that does not depend on a window: the shared resolution uniform and unit
/// quad, the sampler, the four pipeline layouts and pipelines, and the binding that samples `atlas`.
///
/// Both constructors funnel through here — and so does [`Renderer::recover_device`], which is what lets a recovered
/// renderer draw byte-for-byte what the original one did. The atlas is passed in rather than made here because the
/// glyph cache has to survive the device that carried it (see [`GlyphAtlas::rebuild`]).
fn bootstrap(device: &wgpu::Device, format: wgpu::TextureFormat, atlas: &GlyphAtlas) -> Shared {
    // Static resources: the shared resolution uniform and the reusable unit quad.
    let globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("dvr.globals"),
        size: std::mem::size_of::<Globals>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let globals_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("dvr.globals.bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Globals>() as u64),
            },
            count: None,
        }],
    });
    let globals_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("dvr.globals.bind"),
        layout: &globals_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: globals_buf.as_entire_binding(),
        }],
    });
    let quad_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("dvr.quad"),
        contents: bytemuck::cast_slice(&UNIT_QUAD),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("dvr.sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });

    // Group-1 layouts. Images sample an RGBA texture; text samples the R8 atlas. Both are float-filterable.
    let texture_bgl = make_texture_bgl(device, Some("dvr.image.bgl"));
    let atlas_bgl = make_texture_bgl(device, Some("dvr.atlas.bgl"));

    // rect and rrect read only the globals uniform, so their layout declares just group 0 — a pipeline
    // whose layout lists group 1 would demand a bind group there even though the solid-fill shaders never
    // sample a texture. image and text each add their own group 1 (texture / atlas).
    let plain_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("dvr.layout.plain"),
        bind_group_layouts: &[&globals_bgl],
        push_constant_ranges: &[],
    });
    let image_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("dvr.layout.image"),
        bind_group_layouts: &[&globals_bgl, &texture_bgl],
        push_constant_ranges: &[],
    });
    let text_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("dvr.layout.text"),
        bind_group_layouts: &[&globals_bgl, &atlas_bgl],
        push_constant_ranges: &[],
    });

    let module = |label: &str, source: &str| {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        })
    };
    let rect_mod = module("dvr.rect", RECT_SHADER);
    let rrect_mod = module("dvr.rrect", RRECT_SHADER);
    let image_mod = module("dvr.image", IMAGE_SHADER);
    let text_mod = module("dvr.text", TEXT_SHADER);

    let targets = &[Some(wgpu::ColorTargetState {
        format,
        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        write_mask: wgpu::ColorWrites::ALL,
    })];
    let rect_pipe = build_pipeline(
        device,
        &plain_layout,
        &rect_mod,
        targets,
        &[quad_layout(), rect_instance_layout()],
    );
    let rrect_pipe = build_pipeline(
        device,
        &plain_layout,
        &rrect_mod,
        targets,
        &[quad_layout(), rrect_instance_layout()],
    );
    let image_pipe = build_pipeline(
        device,
        &image_layout,
        &image_mod,
        targets,
        &[quad_layout(), tex_instance_layout()],
    );
    let text_pipe = build_pipeline(
        device,
        &text_layout,
        &text_mod,
        targets,
        &[quad_layout(), text_instance_layout()],
    );

    let atlas_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("dvr.atlas.bind"),
        layout: &atlas_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(atlas.view()),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
        ],
    });

    Shared {
        globals_buf,
        globals_bind,
        globals_bgl,
        quad_buf,
        rect_pipe,
        rrect_pipe,
        image_pipe,
        text_pipe,
        sampler,
        texture_bgl,
        atlas_bind,
    }
}

/// Ask `instance` for the device a DVR renderer runs on, and arm the callback that reports its loss.
///
/// One path for the first device and for the one that replaces a lost device, so recovery cannot drift from what
/// the application started with. The lost flag is the only loss signal wgpu 24 gives a renderer that is not
/// polling: it fires on a driver reset, on `Device::destroy`, and on a device dropped by the instance.
fn request_device(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'static>>,
    label: &'static str,
    lost: &Arc<AtomicBool>,
) -> Result<(wgpu::Device, wgpu::Queue, wgpu::Adapter)> {
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        compatible_surface: surface,
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
    }))
    .ok_or(Error::NoAdapter)?;
    let (device, queue) = pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some(label),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
            ..Default::default()
        },
        None,
    ))
    .map_err(|e| Error::Device(e.to_string()))?;
    let flag = Arc::clone(lost);
    device.set_device_lost_callback(move |_reason, _message| {
        flag.store(true, Ordering::Release);
    });
    Ok((device, queue, adapter))
}

/// A bind group layout for one filterable float texture plus a filtering sampler (group 1).
fn make_texture_bgl(device: &wgpu::Device, label: Option<&str>) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label,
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
    })
}

fn build_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    targets: &[Option<wgpu::ColorTargetState>],
    buffers: &[wgpu::VertexBufferLayout],
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("dvr.pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers,
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets,
        }),
        multiview: None,
        cache: None,
    })
}

// ---- Vertex buffer layouts (must mirror the WGSL @location inputs and the Pod structs) ----

pub(crate) fn quad_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: 8, // vec2<f32>
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x2,
            offset: 0,
            shader_location: 0,
        }],
    }
}

fn rect_instance_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<RectInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &const {
            [
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 2,
                },
            ]
        },
    }
}

fn rrect_instance_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<RRectInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &const {
            [
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 2,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 32,
                    shader_location: 3,
                },
            ]
        },
    }
}

fn tex_instance_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<TexInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &const {
            [
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 2,
                },
            ]
        },
    }
}

fn text_instance_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<TextInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &const {
            [
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 2,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 32,
                    shader_location: 3,
                },
            ]
        },
    }
}

// ---- Format / present-mode / colour helpers ----

fn is_srgb(format: wgpu::TextureFormat) -> bool {
    matches!(
        format,
        wgpu::TextureFormat::Rgba8UnormSrgb | wgpu::TextureFormat::Bgra8UnormSrgb
    )
}

fn pick_present_mode(
    available: &[wgpu::PresentMode],
    want: dvr_core::PresentMode,
) -> wgpu::PresentMode {
    let pref = match want {
        dvr_core::PresentMode::Vsync => wgpu::PresentMode::Fifo,
        dvr_core::PresentMode::Immediate => wgpu::PresentMode::Immediate,
        dvr_core::PresentMode::Mailbox => wgpu::PresentMode::Mailbox,
    };
    if available.contains(&pref) {
        pref
    } else if available.contains(&wgpu::PresentMode::Fifo) {
        wgpu::PresentMode::Fifo
    } else {
        available
            .first()
            .copied()
            .unwrap_or(wgpu::PresentMode::Fifo)
    }
}

/// Convert a DVR colour (authored, 0..1) to wgpu's clear colour. For a non-sRGB surface the values reach the
/// framebuffer directly, matching what the shaders emit.
fn to_wgpu_color(c: Color) -> wgpu::Color {
    wgpu::Color {
        r: c.r as f64,
        g: c.g as f64,
        b: c.b as f64,
        a: c.a as f64,
    }
}
