//! The façade an application drives: identity, loading, retention and eviction in one lifecycle-correct object.
//!
//! Every other module in this crate is a mechanism — an arena, a store, an index, a policy, a worker pool. A
//! mechanism can be used *incorrectly*: a `Decoded` entry whose bytes were never stored, a dedup group whose
//! canonical was evicted from under it, a completion applied to a handle that has already been recycled. The host
//! is where those orderings are made impossible, so an application has one thing to hold and one thing to test.
//!
//! ```text
//! submit ──▶ Loading ──▶ poll ──▶ Decoded ──▶ begin_upload ──▶ UploadPending ──▶ finish_upload ──▶ Ready
//!                                    │  (shared content: no second allocation)
//!                                    ▼
//!                        evict_to_fit / invalidate ──▶ bytes dropped, device released, identity kept
//!                                    │
//!                                    ▼
//!                              Unregistered ──▶ reconcile ──▶ re-read from the recorded origin
//! ```
//!
//! Three properties the rest of the engine depends on:
//! * **One owner of each mechanism.** The host owns the registry, the CPU store, the dedup index, the evictor, the
//!   version record and the loader, and exposes them only by shared reference. Nothing outside this module can put
//!   the parts in disagreement.
//! * **The render thread does the applying.** [`ResourceHost::submit`] only queues; [`ResourceHost::poll`] drains
//!   completions. Both are cheap and neither touches a device, so the frame loop stays responsive and GPU work
//!   stays where it belongs. No lock is held across a decode: the registry is not reachable from a worker.
//! * **Content survives every drop.** A resource's bytes are released only when they can be recovered (an origin
//!   that can be re-read, or another resource already retaining identical content), and a device object is
//!   released only when the content outlives it. See [`crate::cache`] for the guards and
//!   [`ResourceHost::apply_plan`] for the rule the host adds on top.

use std::collections::{HashMap, HashSet};

use crate::asset::{Asset, AssetBudget, AssetOrigin, CpuAssetStore, FontAsset, ImageAsset};
use crate::cache::{EvictionPlan, EvictionPolicy, Evictor, MemoryBudget};
use crate::dedup::{DedupIndex, ShareKey, ShareOutcome};
use crate::error::{ResourceError, ResourceResult};
use crate::fingerprint::ContentFingerprint;
use crate::id::{FontId, ImageId, ResourceHandle, TypedResource};
use crate::load::{AssetLoader, AssetSource, LoadOutcome, LoadRequest, LoadedAsset, LoaderConfig};
use crate::registry::{ResourceEntry, ResourceRegistry};
use crate::state::{ResourceKind, ResourceState};
use crate::stats::{DeviceStats, HostCounters, ResourceStats};
use crate::validate::{AssetLimits, DecodedImage};
use crate::version::ResourceVersions;

/// How a request was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// A decode was scheduled on a worker.
    Scheduled,
    /// Byte-identical content was already retained, so this resource joined it without a decode.
    Retained {
        /// The resource holding the bytes.
        canonical: ResourceHandle,
    },
    /// An identical encoded source is already decoding; this resource resolves when it completes.
    Waiting {
        /// The resource whose decode is being shared.
        canonical: ResourceHandle,
    },
}

impl SubmitOutcome {
    /// Whether a worker has outstanding work for this request.
    pub fn is_pending(&self) -> bool {
        matches!(
            self,
            SubmitOutcome::Scheduled | SubmitOutcome::Waiting { .. }
        )
    }

    /// The resource whose content answers this request, if it is already known.
    pub fn canonical(&self) -> Option<ResourceHandle> {
        match *self {
            SubmitOutcome::Scheduled => None,
            SubmitOutcome::Retained { canonical } | SubmitOutcome::Waiting { canonical } => {
                Some(canonical)
            }
        }
    }
}

/// What the renderer needs in order to realize one resource on the device.
///
/// Deliberately free of pixel data: the renderer calls [`ResourceHost::image`] for that, so a queued upload cannot
/// outlive the bytes it describes by holding a second copy of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadTicket {
    pub id: ResourceHandle,
    pub kind: ResourceKind,
    /// The content version the ticket was raised for. The renderer stores it next to the texture it creates and
    /// compares it before reusing that texture, which is the whole of Milestone 5's image-change detection.
    pub version: u64,
    /// Descriptor-derived estimate, not a measurement (see [`crate::validate::DecodedImage::gpu_bytes`]).
    pub estimated_gpu_bytes: u64,
    /// Another resource already realizes this identical content: reuse its object instead of uploading.
    pub shares: Option<ResourceHandle>,
}

/// The resource engine, assembled.
#[derive(Debug)]
pub struct ResourceHost {
    registry: ResourceRegistry,
    assets: CpuAssetStore,
    dedup: DedupIndex,
    evictor: Evictor,
    versions: ResourceVersions,
    limits: AssetLimits,
    loader_config: LoaderConfig,
    /// Created on the first request that needs one, so an application that only registers resources (a test, a
    /// headless benchmark of the registry) never pays for threads.
    loader: Option<AssetLoader>,
    counters: HostCounters,
    /// Encoded-source fingerprint → a resource retaining its decoded content. The pre-decode sharing hint.
    ///
    /// Only a hint: every hit is re-checked (the resource must still be live, still retain bytes, still be in a
    /// dedup group) before it is used, so a stale entry costs a redundant decode rather than wrong pixels.
    by_source: HashMap<ContentFingerprint, ResourceHandle>,
    /// Encoded-source fingerprint → the resource currently decoding it.
    decoding: HashMap<ContentFingerprint, ResourceHandle>,
    /// Resource → the encoded-source fingerprint its outstanding request was keyed by.
    source_of: HashMap<ResourceHandle, ContentFingerprint>,
    /// Resource → the canonical whose in-flight load it is waiting for.
    waiting: HashMap<ResourceHandle, ResourceHandle>,
    /// Resources whose *content replacement* is in flight. They keep drawing their old content meanwhile, and the
    /// version bumps only when the new bytes arrive.
    updating: HashSet<ResourceHandle>,
    /// Last known origin per resource, so a re-read is still possible after the asset (which carried the origin)
    /// has been released.
    origins: HashMap<ResourceHandle, AssetOrigin>,
    /// Device objects the renderer must destroy, with the bytes they were accounted for.
    releases: Vec<(ResourceHandle, u64)>,
    /// Errors produced by loads and uploads, drained by the application.
    failures: Vec<(ResourceHandle, ResourceError)>,
}

impl Default for ResourceHost {
    fn default() -> Self {
        ResourceHost {
            registry: ResourceRegistry::new(),
            assets: CpuAssetStore::new(AssetBudget::default()),
            dedup: DedupIndex::new(),
            evictor: Evictor::new(MemoryBudget::default(), EvictionPolicy::LeastRecentlyUsed),
            versions: ResourceVersions::new(),
            limits: AssetLimits::default(),
            loader_config: LoaderConfig::default(),
            loader: None,
            counters: HostCounters::default(),
            by_source: HashMap::new(),
            decoding: HashMap::new(),
            source_of: HashMap::new(),
            waiting: HashMap::new(),
            updating: HashSet::new(),
            origins: HashMap::new(),
            releases: Vec::new(),
            failures: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Construction and configuration
// ---------------------------------------------------------------------------
impl ResourceHost {
    /// Default budgets, default limits, two decode workers, no threads until the first request.
    pub fn new() -> Self {
        Self::default()
    }

    /// Explicit budgets and policy. This is the constructor the memory-pressure tests and the benchmarks use —
    /// a tiny CPU budget is how an eviction is provoked without waiting for an OOM.
    pub fn with_memory(budget: MemoryBudget, assets: AssetBudget, policy: EvictionPolicy) -> Self {
        let mut host = ResourceHost::new();
        host.evictor = Evictor::new(budget, policy);
        host.assets = CpuAssetStore::new(assets);
        host
    }

    /// Unbounded retention and validation ceilings: for a tool that must never refuse an asset. Diagnostics still
    /// report real byte counts, so a runaway process stays visible even though nothing is rejected.
    pub fn unlimited() -> Self {
        let mut host = ResourceHost::new();
        host.evictor.set_budget(MemoryBudget::UNBOUNDED);
        host.assets.set_budget(AssetBudget::UNBOUNDED);
        host.limits = AssetLimits::UNLIMITED;
        host.loader_config.limits = AssetLimits::UNLIMITED;
        host
    }

    /// Start the worker pool now instead of on the first request.
    pub fn with_loader(mut self, cfg: LoaderConfig) -> Self {
        self.limits = cfg.limits;
        self.loader_config = cfg;
        self.ensure_loader();
        self
    }

    /// Worker count and queue capacity. If a pool is already running, the new configuration applies to the *next*
    /// one — call [`ResourceHost::shutdown`] first rather than silently orphaning threads.
    pub fn set_loader_config(&mut self, cfg: LoaderConfig) {
        self.limits = cfg.limits;
        self.loader_config = cfg;
    }

    pub fn loader_config(&self) -> &LoaderConfig {
        &self.loader_config
    }

    /// The decode ceilings applied to every request.
    pub fn limits(&self) -> AssetLimits {
        self.limits
    }

    /// Validate `bytes` against the encoded-source ceiling *before* hashing or queueing them, so an oversized blob
    /// is refused synchronously instead of occupying a queue slot.
    ///
    /// Only an image or a font has an encoded source: [`ResourceKind::Texture`], [`ResourceKind::Buffer`] and
    /// [`ResourceKind::Sampler`] are realized by `dvr-render` from data the application already has.
    pub fn check_source(&self, kind: ResourceKind, bytes: &[u8]) -> Result<(), ResourceError> {
        let max = match kind {
            ResourceKind::Image => self.limits.max_encoded_bytes,
            ResourceKind::Font => self.limits.max_font_bytes,
            other => {
                return Err(ResourceError::Invalid(format!(
                    "{} resources have no encoded source",
                    other.name()
                )));
            }
        };
        if bytes.len() > max {
            return Err(ResourceError::TooLarge {
                what: "encoded asset",
                value: bytes.len() as u64,
                max: max as u64,
            });
        }
        Ok(())
    }

    /// The pool, created if necessary.
    pub fn ensure_loader(&mut self) -> &AssetLoader {
        let cfg = self.loader_config.clone();
        self.loader
            .get_or_insert_with(move || AssetLoader::new(cfg))
    }

    /// The pool, if one has been started.
    pub fn loader(&self) -> Option<&AssetLoader> {
        self.loader.as_ref()
    }

    pub fn budget(&self) -> MemoryBudget {
        self.evictor.budget()
    }
    pub fn set_budget(&mut self, budget: MemoryBudget) {
        self.evictor.set_budget(budget);
    }
    pub fn policy(&self) -> EvictionPolicy {
        self.evictor.policy()
    }
    pub fn set_policy(&mut self, policy: EvictionPolicy) {
        self.evictor.set_policy(policy);
    }
    pub fn asset_budget(&self) -> AssetBudget {
        self.assets.budget()
    }
    pub fn set_asset_budget(&mut self, budget: AssetBudget) {
        self.assets.set_budget(budget);
    }

    /// Close the worker pool. Idempotent; a later request starts a fresh pool with the current configuration.
    pub fn shutdown(&mut self) {
        // Completions still in the channel are dropped with the pool, and their resources stay in `Loading`.
        // Retire them here so a shutdown cannot leave a resource claiming work that will never arrive.
        if let Some(loader) = self.loader.as_ref() {
            for id in self.registry.handles_in(ResourceState::Loading) {
                loader.cancel(id);
            }
        }
        for id in self.registry.handles_in(ResourceState::Loading) {
            let _ = self.registry.set_state(id, ResourceState::Failed);
            self.forget_request(id);
        }
        if let Some(mut loader) = self.loader.take() {
            loader.shutdown();
        }
    }
}

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------
impl ResourceHost {
    /// Mint a logical resource. Costs one arena slot and nothing else: no bytes, no device object, no thread.
    pub fn register(&mut self, kind: ResourceKind) -> ResourceHandle {
        self.registry.register(kind)
    }

    pub fn register_image(&mut self) -> ImageId {
        ImageId::from_handle(self.register(ResourceKind::Image))
    }

    pub fn register_font(&mut self) -> FontId {
        FontId::from_handle(self.register(ResourceKind::Font))
    }

    /// Retire a resource. The application's decision, so references are not a precondition; whatever it was
    /// holding is released, and a dedup group it led is inherited by a follower.
    ///
    /// Returns the entry as it was, so a caller can see how many references it cut short.
    pub fn unregister(&mut self, id: ResourceHandle) -> ResourceResult<ResourceEntry> {
        // Detach while the bytes are still there: the promoted follower inherits a group whose content a later
        // `register_with` can still verify against the store.
        self.dedup.detach(id);
        self.assets.remove(id);
        let gpu = self.registry.entry(id).map(|e| e.gpu_bytes).unwrap_or(0);
        self.forget_all(id);
        self.versions.forget(id.pack());
        let entry = self.registry.remove(id)?;
        if gpu > 0 {
            self.releases.push((id, gpu));
            self.counters.gpu_releases_queued += 1;
        }
        Ok(entry)
    }

    pub fn is_live(&self, id: ResourceHandle) -> bool {
        self.registry.is_live(id)
    }
    pub fn state(&self, id: ResourceHandle) -> Option<ResourceState> {
        self.registry.state(id)
    }
    pub fn version(&self, id: ResourceHandle) -> Option<u64> {
        self.registry.version(id)
    }
    pub fn kind(&self, id: ResourceHandle) -> Option<ResourceKind> {
        self.registry.kind(id)
    }
    pub fn scene_id(&self, id: ResourceHandle) -> Option<u64> {
        self.registry.scene_id(id)
    }
    pub fn entry(&self, id: ResourceHandle) -> ResourceResult<&ResourceEntry> {
        self.registry.entry(id)
    }
    pub fn references(&self, id: ResourceHandle) -> Option<u32> {
        self.registry.references(id)
    }
    /// Live handles, arena order, so a caller's iteration is reproducible.
    pub fn handles(&self) -> Vec<ResourceHandle> {
        self.registry.iter().map(|e| e.id).collect()
    }
    pub fn handles_in(&self, state: ResourceState) -> Vec<ResourceHandle> {
        self.registry.handles_in(state)
    }
    pub fn len(&self) -> usize {
        self.registry.len()
    }
    pub fn is_empty(&self) -> bool {
        self.registry.is_empty()
    }
}

// ---------------------------------------------------------------------------
// References and use tracking
// ---------------------------------------------------------------------------
impl ResourceHost {
    /// A scene node, component or in-flight draw began using the resource.
    pub fn reference(&mut self, id: ResourceHandle) -> ResourceResult<u32> {
        let count = self.registry.reference(id)?;
        self.counters.references_taken += 1;
        Ok(count)
    }

    pub fn release(&mut self, id: ResourceHandle) -> ResourceResult<u32> {
        let count = self.registry.release(id)?;
        self.counters.references_released += 1;
        Ok(count)
    }

    /// Record that the resource was used at the current clock tick — the signal LRU ranks on.
    pub fn touch(&mut self, id: ResourceHandle) -> ResourceResult<()> {
        self.registry.touch(id)
    }

    /// Advance the use clock. Call once per frame.
    pub fn tick(&mut self) {
        self.registry.tick();
    }

    pub fn clock(&self) -> u64 {
        self.registry.clock()
    }
}

// ---------------------------------------------------------------------------
// Content
// ---------------------------------------------------------------------------
impl ResourceHost {
    /// Retain a decoded image synchronously: the path for embedded assets, for procedurally generated pixels and
    /// for tests that must not depend on a worker. Identical content already retained elsewhere is *not*
    /// allocated twice — the resource joins the existing group and holds no bytes of its own.
    pub fn store_image(
        &mut self,
        id: ResourceHandle,
        decoded: DecodedImage,
        origin: Option<AssetOrigin>,
        encoded_bytes: u64,
    ) -> ResourceResult<ShareOutcome> {
        if decoded.byte_len() > self.limits.max_decoded_bytes {
            return Err(ResourceError::TooLarge {
                what: "decoded image",
                value: decoded.byte_len(),
                max: self.limits.max_decoded_bytes,
            });
        }
        self.store_asset(
            id,
            Asset::Image(ImageAsset {
                decoded,
                origin,
                encoded_bytes,
            }),
        )
    }

    /// Retain font source bytes. Validated against the font ceiling; shaping and rasterization live in
    /// `dvr-render`, which reads them through [`ResourceHost::font`].
    pub fn store_font(
        &mut self,
        id: ResourceHandle,
        bytes: Vec<u8>,
        origin: Option<AssetOrigin>,
    ) -> ResourceResult<ShareOutcome> {
        if bytes.len() > self.limits.max_font_bytes {
            return Err(ResourceError::TooLarge {
                what: "font",
                value: bytes.len() as u64,
                max: self.limits.max_font_bytes as u64,
            });
        }
        self.store_asset(id, Asset::Font(FontAsset { bytes, origin }))
    }

    /// The pixels a resource draws, following content sharing. `None` means the resource holds nothing and has no
    /// shared source — a `Loading`, `Unregistered` or `Failed` resource, never a silently wrong image.
    pub fn image(&self, id: ResourceHandle) -> Option<&DecodedImage> {
        self.assets.image(self.content_holder(id)?)
    }

    /// The font bytes a resource draws, following content sharing.
    pub fn font(&self, id: ResourceHandle) -> Option<&[u8]> {
        self.assets.font(self.content_holder(id)?)
    }

    /// The asset actually backing `id` — its own, or the canonical it shares.
    pub fn asset_of(&self, id: ResourceHandle) -> Option<&Asset> {
        self.content_holder(id)
            .and_then(|holder| self.assets.get(holder))
    }

    /// Which resource's bytes `id` draws: itself, or the canonical it was deduplicated into.
    pub fn content_holder(&self, id: ResourceHandle) -> Option<ResourceHandle> {
        if self.assets.contains(id) {
            return Some(id);
        }
        let canonical = self.dedup.canonical(id)?;
        self.assets.contains(canonical).then_some(canonical)
    }

    /// Whether the resource can be realized right now, by itself or through sharing.
    pub fn has_content(&self, id: ResourceHandle) -> bool {
        self.content_holder(id).is_some()
    }

    /// The canonical of the sharing group `id` belongs to, if the index still places it.
    pub fn canonical(&self, id: ResourceHandle) -> Option<ResourceHandle> {
        self.dedup.canonical(id)
    }

    /// Every resource drawing the same content as `id`, `id` included, in join order.
    pub fn members(&self, id: ResourceHandle) -> Vec<ResourceHandle> {
        self.dedup.members(id)
    }

    /// The decoded-content fingerprint recorded for a resource.
    pub fn content(&self, id: ResourceHandle) -> Option<ContentFingerprint> {
        self.registry.entry(id).ok()?.content
    }

    /// Where a resource's bytes came from, if a path did. Retained after eviction so a reload is possible.
    pub fn origin_of(&self, id: ResourceHandle) -> Option<&AssetOrigin> {
        self.origins.get(&id)
    }

    /// The number of resources that would be freed by holding no more than the budgets allow.
    pub fn needs_eviction(&self) -> bool {
        self.evictor.needs_eviction(&self.registry)
    }
}

// ---------------------------------------------------------------------------
// Requesting content
// ---------------------------------------------------------------------------
impl ResourceHost {
    /// Ask for a resource's content. Returns immediately: a worker decodes, [`ResourceHost::poll`] applies.
    ///
    /// Legal from `Unregistered` and `Failed` (a retry), and from a `Decoded` resource whose content has been
    /// released — which is normalized back to `Unregistered` here so the pipeline has exactly one entry edge.
    /// A resource that is drawable is *realized*, not unloaded: replacing its bytes is
    /// [`ResourceHost::update`], and reading pixels is [`ResourceHost::image`].
    pub fn submit(
        &mut self,
        id: ResourceHandle,
        source: AssetSource,
    ) -> ResourceResult<SubmitOutcome> {
        self.schedule(id, source, false)
    }

    pub fn submit_memory(
        &mut self,
        id: ResourceHandle,
        bytes: Vec<u8>,
    ) -> ResourceResult<SubmitOutcome> {
        self.schedule(id, AssetSource::Memory(bytes), false)
    }

    pub fn submit_file(
        &mut self,
        id: ResourceHandle,
        path: impl Into<String>,
    ) -> ResourceResult<SubmitOutcome> {
        self.schedule(id, AssetSource::File(path.into()), false)
    }

    /// Replace a resource's content while it keeps drawing the old one.
    ///
    /// The version is bumped and the stale realization released only when the new bytes arrive, so a frame between
    /// the two calls still shows complete, correct pixels — and if the load *fails*, the old content and its
    /// version survive untouched.
    pub fn update(
        &mut self,
        id: ResourceHandle,
        source: AssetSource,
    ) -> ResourceResult<SubmitOutcome> {
        self.schedule(id, source, true)
    }

    pub fn update_memory(
        &mut self,
        id: ResourceHandle,
        bytes: Vec<u8>,
    ) -> ResourceResult<SubmitOutcome> {
        self.schedule(id, AssetSource::Memory(bytes), true)
    }

    pub fn update_file(
        &mut self,
        id: ResourceHandle,
        path: impl Into<String>,
    ) -> ResourceResult<SubmitOutcome> {
        self.schedule(id, AssetSource::File(path.into()), true)
    }

    /// Withdraw an outstanding request. The worker that is decoding it discards the result; the resource becomes
    /// `Failed`, which is the state that permits a retry.
    pub fn cancel(&mut self, id: ResourceHandle) -> bool {
        let withdrew = match self.loader.as_ref() {
            Some(loader) => loader.cancel(id),
            None => false,
        };
        self.forget_request(id);
        if withdrew || self.registry.state(id) == Some(ResourceState::Loading) {
            let _ = self.registry.set_state(id, ResourceState::Failed);
        }
        withdrew
    }

    /// The shared body of `submit` and `update`.
    fn schedule(
        &mut self,
        id: ResourceHandle,
        source: AssetSource,
        update: bool,
    ) -> ResourceResult<SubmitOutcome> {
        // No `match`: the registry already counted the stale lookup, and reporting it again here would double it
        // in the snapshot.
        let entry = self.registry.entry(id)?;
        let (kind, state) = (entry.kind, entry.state);
        if !matches!(kind, ResourceKind::Image | ResourceKind::Font) {
            return Err(ResourceError::Invalid(format!(
                "{} resources are realized by the renderer, not loaded from an asset",
                kind.name()
            )));
        }
        // A file's bytes cannot be identified before they are read, so pre-decode sharing is a memory-source
        // property only; duplicate file requests still converge, one decode later, in the dedup index.
        let source_fp = match &source {
            AssetSource::Memory(bytes) if !update => {
                self.check_source(kind, bytes)?;
                Some(ContentFingerprint::of_bytes(bytes))
            }
            _ => None,
        };
        let normalized = if !update && state == ResourceState::Decoded && !self.has_content(id) {
            self.registry.set_state(id, ResourceState::Unregistered)?;
            ResourceState::Unregistered
        } else {
            state
        };
        let may_load = match normalized {
            ResourceState::Unregistered | ResourceState::Failed => true,
            ResourceState::Decoded
            | ResourceState::Ready
            | ResourceState::UploadPending
            | ResourceState::EvictionPending => update,
            ResourceState::Loading | ResourceState::Released => false,
        };
        if !may_load {
            return Err(ResourceError::InvalidState {
                id,
                from: normalized,
                wanted: if update {
                    "not already loading"
                } else {
                    "unloaded (use update to replace content)"
                },
            });
        }
        if let Some(fp) = source_fp {
            // 1. The identical encoded source already produced retained content: join that group, no decode.
            if let Some(existing) = self.by_source.get(&fp).copied() {
                let reusable = existing != id
                    && self.registry.kind(existing) == Some(kind)
                    && self.has_content(existing);
                if reusable {
                    // A lookup, not a re-hash. The answer has to be cheap: hashing the canonical's pixels here
                    // would make a reuse cost the whole decoded image, which is the opposite of avoiding work.
                    let placed = (
                        self.dedup.key_of(existing),
                        self.content_holder(existing)
                            .and_then(|holder| self.assets.fingerprint(holder)),
                    );
                    if let (Some(key), Some(content)) = placed {
                        if self.adopt(id, existing, key, content) {
                            self.counters.retention_hits += 1;
                            return Ok(SubmitOutcome::Retained {
                                canonical: existing,
                            });
                        }
                    }
                    // The hint was stale (the group is gone, or its content was verified away): fall through and
                    // decode, which is always correct.
                    self.by_source.remove(&fp);
                    self.counters.stale_requests += 1;
                }
            }
            // 2. The identical source is already decoding: wait for it instead of decoding it twice.
            if let Some(existing) = self.decoding.get(&fp).copied() {
                let in_flight = existing != id
                    && self.registry.kind(existing) == Some(kind)
                    && self.registry.state(existing) == Some(ResourceState::Loading);
                if in_flight {
                    self.waiting.insert(id, existing);
                    self.source_of.insert(id, fp);
                    self.registry.set_state(id, ResourceState::Loading)?;
                    self.counters.deferred_decodes += 1;
                    return Ok(SubmitOutcome::Waiting {
                        canonical: existing,
                    });
                }
                self.decoding.remove(&fp);
                self.counters.stale_requests += 1;
            }
        }
        let origin = source.origin();
        // Queue first: a full queue is retryable, and the caller must be able to retry from the state it started
        // in, so nothing may have moved yet.
        self.ensure_loader();
        let queued = self
            .loader
            .as_ref()
            .expect("loader just created")
            .request(LoadRequest { id, kind, source });
        if let Err(err) = queued {
            if normalized == ResourceState::Unregistered && state == ResourceState::Decoded {
                // Undo the normalization so a retry sees the resource exactly as it was.
                let _ = self.registry.set_state(id, ResourceState::Decoded);
            }
            return Err(err);
        }
        if let Some(fp) = source_fp {
            self.decoding.insert(fp, id);
            self.source_of.insert(id, fp);
        }
        if let Some(origin) = origin {
            self.origins.insert(id, origin);
        }
        self.counters.loads_submitted += 1;
        if update {
            // Keep the current realization drawing until the replacement arrives.
            self.updating.insert(id);
        } else {
            self.registry.set_state(id, ResourceState::Loading)?;
        }
        Ok(SubmitOutcome::Scheduled)
    }

    /// Place `id` in the canonical's sharing group without a decode of its own.
    ///
    /// Only ever called for content the canonical verifiably holds, and the join goes through
    /// [`DedupIndex::join`], which refuses to invent a group. The follower records the shared fingerprint as its own
    /// content, so change detection sees one asset, not two.
    fn adopt(
        &mut self,
        id: ResourceHandle,
        canonical: ResourceHandle,
        key: ShareKey,
        content: ContentFingerprint,
    ) -> bool {
        if id == canonical {
            return false;
        }
        let reachable = matches!(
            self.registry.state(id),
            Some(ResourceState::Unregistered)
                | Some(ResourceState::Loading)
                | Some(ResourceState::Failed)
                | Some(ResourceState::Decoded)
        );
        if !reachable {
            return false;
        }
        // A follower whose canonical was emptied and then reloaded is *already* placed in the right group, and
        // `DedupIndex::join` refuses an already-placed member rather than listing it twice. Recognising the
        // existing placement is what lets `reconcile` repair such a group instead of decoding the asset again.
        let placed = self.dedup.canonical(id) == Some(canonical);
        if !placed && !self.dedup.join(id, canonical, key) {
            return false;
        }
        if self.registry.state(id) != Some(ResourceState::Decoded)
            && self.registry.set_state(id, ResourceState::Decoded).is_err()
        {
            self.dedup.detach(id);
            return false;
        }
        let _ = self.registry.set_cpu_bytes(id, 0);
        let _ = self.registry.set_content(id, content);
        let _ = self.registry.touch(id);
        self.forget_request(id);
        true
    }

    /// Drain every completion the workers have produced and apply it. Returns how many loads landed.
    ///
    /// Called once per frame, on the render thread. Nothing here uploads: uploads are the renderer's decision,
    /// taken from [`ResourceHost::upload_requests`].
    pub fn poll(&mut self) -> usize {
        let completions = match self.loader.as_ref() {
            Some(loader) => loader.take_completions(),
            None => Vec::new(),
        };
        let mut applied = 0;
        for outcome in completions {
            match outcome {
                LoadOutcome::Loaded(asset) => {
                    if self.apply_loaded(asset) {
                        applied += 1;
                    }
                }
                LoadOutcome::Failed { id, error } => self.apply_failed(id, error),
            }
        }
        applied
    }

    fn apply_loaded(&mut self, loaded: LoadedAsset) -> bool {
        let id = loaded.id();
        if !self.registry.is_live(id) {
            // Released or cancelled while the worker was busy: the bytes are discarded, and the handle was never
            // followed, so nothing else needs unwinding.
            self.counters.dropped_completions += 1;
            self.forget_all(id);
            return false;
        }
        let asset = match loaded {
            LoadedAsset::Image {
                id: _,
                image,
                origin,
                encoded_bytes,
            } => Asset::Image(ImageAsset {
                decoded: image,
                origin,
                encoded_bytes,
            }),
            LoadedAsset::Font {
                id: _,
                bytes,
                origin,
            } => Asset::Font(FontAsset { bytes, origin }),
        };
        let fp = self.source_of.get(&id).copied();
        self.updating.remove(&id);
        match self.store_asset(id, asset) {
            Ok(_) => {
                self.counters.loads_applied += 1;
                // Remember the source only while the content is actually held here: a follower has none to give.
                if let (Some(fp), true) = (fp, self.assets.contains(id)) {
                    self.by_source.insert(fp, id);
                    self.decoding.remove(&fp);
                } else if let Some(fp) = fp {
                    self.by_source.remove(&fp);
                }
                self.resolve_waiters(id);
                true
            }
            Err(_) => {
                // The bytes arrived but were refused (budget, or an illegal move). `store_asset` recorded the
                // failure; what is left is to stop the resource waiting for work that is already over.
                self.counters.loads_failed += 1;
                if let Some(fp) = fp {
                    self.decoding.remove(&fp);
                }
                let _ = self.registry.try_set_state(
                    id,
                    &[ResourceState::Loading],
                    ResourceState::Failed,
                );
                self.resolve_waiters(id);
                false
            }
        }
    }

    fn apply_failed(&mut self, id: ResourceHandle, error: ResourceError) {
        self.counters.loads_failed += 1;
        if let Some(fp) = self.source_of.get(&id).copied() {
            if self.decoding.get(&fp) == Some(&id) {
                self.decoding.remove(&fp);
            }
        }
        self.updating.remove(&id);
        if !self.registry.is_live(id) {
            self.counters.dropped_completions += 1;
            self.forget_request(id);
            return;
        }
        // Only a resource that is not already showing something can fail: a failed *update* leaves the last good
        // content intact, which is the behaviour an application wants from a hot reload.
        let _ = self.registry.try_set_state(
            id,
            &[
                ResourceState::Unregistered,
                ResourceState::Loading,
                ResourceState::Decoded,
            ],
            ResourceState::Failed,
        );
        self.failures.push((id, error.clone()));
        // Waiters shared this source, so they have this outcome too. Failing them explicitly, rather than leaving
        // them `Loading` forever, is what makes the retry story complete.
        let waiters: Vec<ResourceHandle> = self
            .waiting
            .iter()
            .filter(|(_, canonical)| **canonical == id)
            .map(|(waiter, _)| *waiter)
            .collect();
        for waiter in waiters {
            self.waiting.remove(&waiter);
            self.source_of.remove(&waiter);
            if self
                .registry
                .try_set_state(waiter, &[ResourceState::Loading], ResourceState::Failed)
                .unwrap_or(false)
            {
                self.failures.push((waiter, error.clone()));
            }
        }
    }

    /// Hand every resource waiting on `id` the content it just acquired.
    fn resolve_waiters(&mut self, id: ResourceHandle) {
        let Some(key) = self.dedup.key_of(id) else {
            return;
        };
        let Some(content) = self.assets.fingerprint(id) else {
            // `id` became a follower itself, so its waiters must point at the group's canonical.
            let Some(canonical) = self.dedup.canonical(id) else {
                return;
            };
            let Some(key) = self.dedup.key_of(canonical) else {
                return;
            };
            let Some(content) = self.assets.fingerprint(canonical) else {
                return;
            };
            self.adopt_waiters(id, canonical, key, content);
            return;
        };
        self.adopt_waiters(id, id, key, content);
    }

    fn adopt_waiters(
        &mut self,
        leader: ResourceHandle,
        canonical: ResourceHandle,
        key: ShareKey,
        content: ContentFingerprint,
    ) {
        let waiters: Vec<ResourceHandle> = self
            .waiting
            .iter()
            .filter(|(_, target)| **target == leader)
            .map(|(waiter, _)| *waiter)
            .collect();
        for waiter in waiters {
            // No `retention_hits`: the sharing was already counted when the waiter was deferred, and a resource
            // must not be able to raise the same reuse event twice.
            if !self.adopt(waiter, canonical, key, content) {
                // The join was refused: the waiter stays in flight and will be retried by `reconcile`, rather than
                // being failed for a bookkeeping wrinkle.
                self.waiting.remove(&waiter);
            }
        }
    }

    /// Retain `asset` under `id`, share it if identical content already exists, and account for the difference.
    fn store_asset(&mut self, id: ResourceHandle, asset: Asset) -> ResourceResult<ShareOutcome> {
        let kind = asset.kind();
        self.registry.entry_of_kind(id, kind)?;
        let fp = asset.fingerprint();
        let previous = self.registry.entry(id).ok().and_then(|e| e.content);
        if previous == Some(fp) && self.has_content(id) {
            // Same bytes, same handle: nothing moved. No allocation, no version bump, no re-upload.
            self.counters.retention_hits += 1;
            let _ = self.registry.touch(id);
            return Ok(self.dedup.register(id, &self.assets));
        }
        let drawable = self
            .registry
            .state(id)
            .is_some_and(|state| state.may_hold_gpu());
        let stale_device = self.registry.entry(id).map(|e| e.gpu_bytes).unwrap_or(0);
        if let Some(origin) = asset.origin() {
            self.origins.insert(id, origin.clone());
        }
        let size = asset.alloc_bytes();
        // Insert before the lifecycle move: a refusal must leave the resource exactly as it was, including its
        // state, so the caller can retry after raising a budget.
        if let Err(err) = self.assets.insert_with(id, asset, fp) {
            self.counters.retention_refusals += 1;
            self.failures.push((id, err.clone()));
            return Err(err);
        }
        if let Err(err) = self.move_to_decoded(id) {
            // Unreachable for a live resource — every live state can hold content — but an orphan is worse than an
            // error, so the bytes are handed back rather than left retained under a stale state.
            self.assets.remove(id);
            return Err(err);
        }
        let outcome = self.dedup.register(id, &self.assets);
        if matches!(outcome, ShareOutcome::Shared { .. }) {
            // Identical content is already held: this resource keeps the membership and gives up its allocation.
            self.assets.remove(id);
            self.forget_content(id);
            let _ = self.registry.set_cpu_bytes(id, 0);
        } else {
            let _ = self.registry.set_cpu_bytes(id, size);
        }
        let _ = self.registry.set_content(id, fp);
        let _ = self.registry.touch(id);
        if drawable && stale_device > 0 {
            self.queue_release(id, stale_device);
        }
        if previous.is_some_and(|old| old != fp) {
            // Content replaced under a live handle: the version is what tells the render cache and the damage
            // tracker that the pixels showing the old content are stale.
            let _ = self.registry.bump_version(id);
            self.counters.updates += 1;
        }
        Ok(outcome)
    }

    /// Move a resource into `Decoded` from any state that may hold content, so the caller never has to enumerate
    /// the legal moves itself.
    fn move_to_decoded(&mut self, id: ResourceHandle) -> ResourceResult<()> {
        let from = self.registry.state(id).ok_or(ResourceError::Stale(id))?;
        if from == ResourceState::Decoded {
            // Replacing bytes in place is not a lifecycle move.
            return Ok(());
        }
        if from == ResourceState::EvictionPending {
            // New content cancels a pending eviction: the resource is realized again, then replaced.
            self.registry.set_state(id, ResourceState::Ready)?;
        }
        self.registry.set_state(id, ResourceState::Decoded)
    }

    fn queue_release(&mut self, id: ResourceHandle, bytes: u64) {
        let _ = self.registry.set_gpu_bytes(id, 0);
        if bytes > 0 {
            self.releases.push((id, bytes));
            self.counters.gpu_releases_queued += 1;
        }
    }

    /// Retire the in-flight records for `id`: its source hint, anything it was waiting for, its update flag.
    fn forget_request(&mut self, id: ResourceHandle) {
        if let Some(fp) = self.source_of.remove(&id) {
            if self.decoding.get(&fp) == Some(&id) {
                self.decoding.remove(&fp);
            }
        }
        self.waiting.remove(&id);
        self.updating.remove(&id);
    }

    /// Retire the record that `id`'s encoded source produced content *here*, which stops a later identical
    /// request from being pointed at a resource that no longer holds anything.
    fn forget_content(&mut self, id: ResourceHandle) {
        if let Some(fp) = self.source_of.get(&id).copied() {
            if self.by_source.get(&fp) == Some(&id) {
                self.by_source.remove(&fp);
            }
        }
    }

    /// Every host-side record naming `id`, plus its origin — used when the resource itself is gone.
    fn forget_all(&mut self, id: ResourceHandle) {
        self.forget_request(id);
        self.forget_content(id);
        self.origins.remove(&id);
    }
}

// ---------------------------------------------------------------------------
// Device coordination (the `dvr-render` side of the boundary)
// ---------------------------------------------------------------------------
impl ResourceHost {
    /// Every resource whose content is ready to be uploaded, in arena order.
    ///
    /// The renderer drains this once per frame, calls [`ResourceHost::begin_upload`] before it creates a device
    /// object and [`ResourceHost::finish_upload`] after. A ticket whose `shares` is set names content another
    /// resource already realizes, which is the whole deduplication win: one texture, many draw calls.
    pub fn upload_requests(&self) -> Vec<UploadTicket> {
        let mut out = Vec::new();
        for entry in self.registry.iter() {
            if entry.state != ResourceState::Decoded {
                continue;
            }
            let holder = match self.content_holder(entry.id) {
                Some(holder) => holder,
                None => continue,
            };
            let asset = match self.assets.get(holder) {
                Some(asset) => asset,
                None => continue,
            };
            let estimated_gpu_bytes = match asset {
                Asset::Image(image) => image.decoded.gpu_bytes(),
                // A font's retained source is not itself a device object; the glyph atlas that consumes it is
                // accounted by `dvr-render`. This is the cost of moving the bytes, nothing more.
                Asset::Font(font) => font.bytes.capacity() as u64,
            };
            out.push(UploadTicket {
                id: entry.id,
                kind: entry.kind,
                version: entry.version,
                estimated_gpu_bytes,
                shares: (holder != entry.id).then_some(holder),
            });
        }
        out.sort_by_key(|ticket| (ticket.id.slot(), ticket.id.generation()));
        out
    }

    /// Claim a ticket: `Decoded → UploadPending`. `Ok(false)` means the content moved on (an update landed) and the
    /// renderer should skip the upload.
    pub fn begin_upload(&mut self, id: ResourceHandle) -> ResourceResult<bool> {
        let applied = self.registry.try_set_state(
            id,
            &[ResourceState::Decoded],
            ResourceState::UploadPending,
        )?;
        if applied {
            let _ = self.registry.touch(id);
        }
        Ok(applied)
    }

    /// Record that the device realization exists: `UploadPending → Ready`, plus its estimated bytes.
    ///
    /// `Ok(false)` means the resource no longer waits for this upload — its content was replaced meanwhile, so the
    /// object just created describes stale bytes and must be released by the caller.
    pub fn finish_upload(
        &mut self,
        id: ResourceHandle,
        estimated_gpu_bytes: u64,
    ) -> ResourceResult<bool> {
        let applied = self.registry.try_set_state(
            id,
            &[ResourceState::UploadPending],
            ResourceState::Ready,
        )?;
        if applied {
            let _ = self.registry.set_gpu_bytes(id, estimated_gpu_bytes);
            let _ = self.registry.touch(id);
        }
        Ok(applied)
    }

    /// The upload did not happen: back to `Failed`, and the reason is recorded for the application.
    pub fn fail_upload(&mut self, id: ResourceHandle, error: ResourceError) {
        let _ = self.registry.try_set_state(
            id,
            &[ResourceState::UploadPending, ResourceState::Decoded],
            ResourceState::Failed,
        );
        self.failures.push((id, error));
    }

    /// Take the device objects the engine has decided must be destroyed. Owned by the renderer from here.
    pub fn take_releases(&mut self) -> Vec<(ResourceHandle, u64)> {
        std::mem::take(&mut self.releases)
    }

    /// Move a device object's charge onto `to`, which keeps drawing it after the resource that carried the charge
    /// gave it up.
    ///
    /// Identical content is one texture shared by every member of a dedup group, and the registry charges that
    /// texture to exactly one of them — whoever created it. When the eviction policy releases *that* resource, the
    /// renderer may legitimately keep the object alive for its group mates, and the registry would then under-report
    /// real device memory. Handing the charge over keeps the total honest, and it is only ever accepted for a live,
    /// `Ready` resource that currently carries nothing, so a charge can never be duplicated or invented.
    /// `bytes` is the estimate the releasing ticket reported.
    pub fn reassign_device(&mut self, to: ResourceHandle, bytes: u64) -> bool {
        if bytes == 0 {
            return false;
        }
        let Ok(entry) = self.registry.entry(to) else {
            // The registry counted the stale lookup; counting it again here would double it in the snapshot.
            return false;
        };
        if entry.state != ResourceState::Ready || entry.gpu_bytes != 0 {
            return false;
        }
        let _ = self.registry.set_gpu_bytes(to, bytes);
        let _ = self.registry.touch(to);
        self.counters.device_charges_moved += 1;
        true
    }

    /// How many releases are waiting for the renderer.
    pub fn releases_queued(&self) -> usize {
        self.releases.len()
    }
}

// ---------------------------------------------------------------------------
// Retention: budgets, eviction, reload
// ---------------------------------------------------------------------------
impl ResourceHost {
    /// Ask the policy what it would do, without doing it. Exposed for diagnostics and tests: a plan is a proposal,
    /// and only this module's `apply_plan` turns one into a change.
    pub fn plan(&mut self) -> EvictionPlan {
        self.evictor.plan(&self.registry, &self.assets)
    }

    /// Bring the engine back inside its budgets. Returns how many CPU copies were released.
    pub fn evict_to_fit(&mut self) -> usize {
        if !self.needs_eviction() {
            return 0;
        }
        let plan = self.evictor.plan(&self.registry, &self.assets);
        self.apply_plan(&plan)
    }

    /// Explicit invalidation of one resource, budget or no budget. Referenced and in-flight resources are still
    /// protected — the plan's skip counts report the refusal.
    pub fn invalidate(&mut self, id: ResourceHandle) -> usize {
        let candidates = Evictor::gather(&self.registry, &self.assets);
        let now = self.registry.clock();
        let plan = self.evictor.plan_targeted(&candidates, &[id], now);
        self.apply_plan(&plan)
    }

    /// Apply an eviction plan.
    ///
    /// One rule is added on top of the policy's guards: **the CPU copy of content that cannot be re-read is never
    /// dropped.** The evictor may propose it (a drawable resource keeps a device object, so the copy is not
    /// *currently* sole) and the device object would then become the only durable form of the asset — which
    /// outlives nothing, because a device loss or a later GPU-side refusal would erase the content entirely. The
    /// host declines, counts the declination in [`HostCounters::retention_refusals`], and lets the budget shortfall
    /// be reported honestly in [`ResourceStats::unmet_budgets`].
    fn apply_plan(&mut self, plan: &EvictionPlan) -> usize {
        let mut released = 0;
        for victim in &plan.victims {
            let id = victim.id;
            let Some(state) = self.registry.state(id) else {
                self.counters.stale_requests += 1;
                continue;
            };
            if victim.release_gpu {
                if state.may_hold_gpu() {
                    // Identity and content survive the object: `Ready → Decoded` says exactly "no realization".
                    if self.move_to_decoded(id).is_err() {
                        continue;
                    }
                }
                self.queue_release(id, victim.gpu_bytes);
                self.counters.evicted_gpu_bytes += victim.gpu_bytes;
            }
            if victim.cpu_bytes > 0 {
                if !victim.reloadable {
                    self.counters.retention_refusals += 1;
                    continue;
                }
                // Captured before the removal: the sharing group loses its content with its canonical, because a
                // follower draws the canonical's bytes and nothing else. Leaving those followers in `Decoded`
                // would report pixels that no longer exist.
                let group = self.dedup.members(id);
                self.assets.remove(id);
                let _ = self.registry.set_cpu_bytes(id, 0);
                self.forget_content(id);
                self.counters.evictions += 1;
                self.counters.evicted_cpu_bytes += victim.cpu_bytes;
                released += 1;
                for member in group {
                    self.empty_if_contentless(member);
                }
                continue;
            }
            self.empty_if_contentless(id);
        }
        released
    }

    /// Move a resource that holds nothing anywhere back to its initial state: the identity survives, the bytes do
    /// not, and it is now exactly what a freshly registered resource is. Quiet when the move does not apply, so a
    /// resource that kept its content through an eviction is left alone.
    fn empty_if_contentless(&mut self, id: ResourceHandle) {
        if self.has_content(id) {
            return;
        }
        let _ =
            self.registry
                .try_set_state(id, &[ResourceState::Decoded], ResourceState::Unregistered);
    }

    /// Put right what eviction can legitimately leave behind: resources that hold nothing but still claim to, and
    /// followers whose canonical has gone.
    ///
    /// Four decisions per emptied resource, cheapest first. **Adopt** when another member of its sharing group still
    /// holds the bytes. **Repair** when the store still holds this resource's own asset and only the lifecycle state
    /// is behind. **Wait** when the group's canonical is live and able to produce the content again — reloading it
    /// once serves every follower, while scheduling each follower separately would read and decode one file N times.
    /// Otherwise **reload** from a recorded origin, counted in [`HostCounters::reloads`]. Content with nothing to
    /// re-read is marked `Failed` and counted in [`HostCounters::orphaned_followers`] — reported, not hidden.
    ///
    /// Idempotent, and converges across calls: a reload scheduled here is picked up by [`ResourceHost::poll`], and
    /// the followers that waited for it are adopted by the next call. Returns the reloads started.
    pub fn reconcile(&mut self) -> usize {
        // Hints naming a recycled handle must not be mistaken for content, so they are retired before anything is
        // decided from them.
        self.sweep_records();
        let mut reloads = 0usize;
        // Only the two states that *may* be wrong are examined: `Unregistered` may be holding content through its
        // group, and `Decoded` may have lost the content it claims. A healthy resource is left untouched — re-writing
        // its last-use stamp here would lie to the eviction ranking.
        let suspects: Vec<(ResourceHandle, ResourceState, bool)> = self
            .registry
            .iter()
            .filter(|e| {
                matches!(
                    e.state,
                    ResourceState::Unregistered | ResourceState::Decoded
                )
            })
            .map(|e| (e.id, e.state, e.content.is_some()))
            .collect();
        for (id, state, was_loaded) in suspects {
            let provider = self.dedup.canonical(id).unwrap_or(id);
            match self.content_holder(id) {
                Some(holder) if holder == id => {
                    // The store holds *this* resource's bytes, so only the state is stale.
                    let _ = self.registry.try_set_state(
                        id,
                        &[ResourceState::Unregistered],
                        ResourceState::Decoded,
                    );
                }
                // A member of the group kept the content: place `id` back under it, which costs nothing.
                Some(holder) => {
                    let disagrees = !state.holds_cpu()
                        || self.dedup.canonical(id) != Some(holder)
                        || self.content(id) != self.assets.fingerprint(holder);
                    if disagrees {
                        let placed = (self.dedup.key_of(holder), self.assets.fingerprint(holder));
                        let adopted = placed.0.is_some()
                            && placed.1.is_some()
                            && self.adopt(id, holder, placed.0.unwrap(), placed.1.unwrap());
                        if adopted {
                            self.counters.retention_hits += 1;
                        } else {
                            // The index and the store disagree about this group, so the sharing hint is worthless
                            // and the resource is treated as an ordinary empty.
                            reloads += self.reload_or_orphan(id, provider) as usize;
                        }
                    }
                }
                None => {
                    // `Unregistered` with nothing ever recorded is a resource awaiting its first request, not a
                    // leftover: only something that once held content (or still claims to) may be reloaded here.
                    if was_loaded || state == ResourceState::Decoded {
                        reloads += self.reload_or_orphan(id, provider) as usize;
                    }
                }
            }
        }
        reloads
    }

    /// Reload `id` from a re-readable origin — its own, or its canonical's when the canonical can no longer serve
    /// the group — or report it as content with no way back. Returns whether work was actually queued, so a full
    /// queue leaves the resource retryable instead of half-moved.
    fn reload_or_orphan(&mut self, id: ResourceHandle, provider: ResourceHandle) -> bool {
        // An emptied resource must be back at its initial state before the pipeline can take it again:
        // `Unregistered → Loading` is the only load entry edge.
        self.empty_if_contentless(id);
        if provider != id && self.can_serve(provider) {
            return false;
        }
        let origin = self
            .origins
            .get(&id)
            .cloned()
            .or_else(|| self.origins.get(&provider).cloned());
        match origin {
            Some(origin) => {
                if self
                    .schedule(id, AssetSource::File(origin.0.clone()), false)
                    .is_ok()
                {
                    self.counters.reloads += 1;
                    return true;
                }
                false
            }
            None => {
                self.counters.orphaned_followers += 1;
                let _ = self.registry.set_state(id, ResourceState::Failed);
                self.forget_content(id);
                false
            }
        }
    }

    /// Whether `provider` can still produce the content its group shares, so waiting for it beats decoding the same
    /// asset a second time. A `Failed` provider is excluded: retrying a source the application knows to be broken
    /// is the application's call, so a follower must not wait for a reload nobody will schedule.
    fn can_serve(&self, provider: ResourceHandle) -> bool {
        if !self.registry.is_live(provider) {
            return false;
        }
        match self.registry.state(provider) {
            Some(ResourceState::Loading) => true,
            Some(ResourceState::Unregistered) | Some(ResourceState::Decoded) => {
                self.assets.contains(provider) || self.origins.contains_key(&provider)
            }
            _ => false,
        }
    }

    /// The logical half of the device-loss boundary: every realization is gone, nothing else is.
    ///
    /// Retained CPU content is untouched (it never lived on the device), versions are *not* bumped — the content
    /// did not change — and the version *record* is cleared, so the next [`ResourceHost::sync_versions`] reports
    /// every live resource as changed and the renderer rebuilds its caches instead of trusting stale ones.
    /// Returns how many resources were moved out of a realized state.
    pub fn device_lost(&mut self) -> usize {
        let realized = self
            .registry
            .iter()
            .filter(|e| e.state.may_hold_gpu() || e.state == ResourceState::UploadPending)
            .map(|e| e.id)
            .collect::<Vec<_>>();
        let mut moved = 0;
        for id in realized {
            // The objects died with the device, so no release is queued: only the accounting is stale.
            let _ = self.registry.set_gpu_bytes(id, 0);
            if self.move_to_decoded(id).is_ok() {
                moved += 1;
            }
            // A resource whose content is nowhere to be found cannot be re-realized; `reconcile` decides whether it
            // can be re-read or is orphaned.
            self.empty_if_contentless(id);
        }
        self.versions.clear();
        self.updating.clear();
        moved
    }
}

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------
impl ResourceHost {
    pub fn registry(&self) -> &ResourceRegistry {
        &self.registry
    }
    pub fn assets(&self) -> &CpuAssetStore {
        &self.assets
    }
    pub fn dedup(&self) -> &DedupIndex {
        &self.dedup
    }
    pub fn evictor(&self) -> &Evictor {
        &self.evictor
    }
    pub fn versions(&self) -> &ResourceVersions {
        &self.versions
    }
    pub fn counters(&self) -> HostCounters {
        self.counters
    }

    /// Everything outstanding, from the engine's point of view: a decode in flight, a replacement being applied, a
    /// release waiting for the renderer, an error nobody has read.
    pub fn outstanding(&self) -> usize {
        self.registry.counts().loading
            + self.updating.len()
            + self.releases.len()
            + self.failures.len()
    }

    /// Resources whose content replacement is in flight.
    pub fn updating(&self) -> usize {
        self.updating.len()
    }

    /// Errors the host produced, in order. Drained so an application can log each exactly once.
    pub fn take_failures(&mut self) -> Vec<(ResourceHandle, ResourceError)> {
        std::mem::take(&mut self.failures)
    }

    pub fn failures(&self) -> &[(ResourceHandle, ResourceError)] {
        &self.failures
    }

    /// Report which resource versions have moved since the renderer last accounted for them — the input to
    /// Milestone 5's damage step, and the only way a version reaches the frame loop.
    pub fn sync_versions(&mut self) -> Vec<u64> {
        self.versions.sync(&self.registry)
    }

    /// The read-only aggregate. `device` is what the renderer knows and this crate cannot; pass
    /// [`DeviceStats::default`] when there is no renderer (headless tests), which the report shows as zeros.
    pub fn stats(&self, device: DeviceStats) -> ResourceStats {
        ResourceStats::snapshot(
            &self.registry,
            &self.assets,
            &self.dedup,
            &self.evictor,
            &self.counters,
            device,
        )
    }

    /// The report as text, for an overlay or a benchmark footer.
    pub fn report(&self, device: DeviceStats) -> String {
        self.stats(device).summary()
    }

    /// Forget every host-side record naming a handle the registry no longer holds. Cheap, and run by the paths
    /// that can notice: it is what keeps a stale hint from being mistaken for live content.
    fn sweep_records(&mut self) -> usize {
        let dead: Vec<ResourceHandle> = self
            .origins
            .keys()
            .copied()
            .chain(self.source_of.keys().copied())
            .chain(self.waiting.keys().copied())
            .chain(self.updating.iter().copied())
            .filter(|id| !self.registry.is_live(*id))
            .collect();
        let mut swept = 0;
        for id in dead {
            if self.registry.is_live(id) {
                continue;
            }
            self.forget_all(id);
            swept += 1;
        }
        self.counters.stale_requests += swept as u64;
        let sources = self.by_source.len();
        self.by_source.retain(|_, id| self.registry.is_live(*id));
        self.decoding.retain(|_, id| self.registry.is_live(*id));
        self.counters.stale_requests += (sources - self.by_source.len()) as u64;
        swept
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::encode_png;
    use std::time::Duration;

    fn png(width: u32, height: u32, fill: u8) -> Vec<u8> {
        encode_png(width, height, vec![fill; (width * height * 4) as usize]).unwrap()
    }

    fn pixels(width: u32, height: u32, fill: u8) -> DecodedImage {
        DecodedImage::new(width, height, vec![fill; (width * height * 4) as usize]).unwrap()
    }

    /// A pool with one worker, so a test's notion of "the decode" is a single event.
    fn threaded() -> ResourceHost {
        ResourceHost::new().with_loader(LoaderConfig {
            workers: 1,
            queue_capacity: 32,
            limits: AssetLimits::default(),
        })
    }

    /// Poll until `id` reaches `want`. Bounded, and panics through the caller's assertion rather than hanging.
    fn wait_state(host: &mut ResourceHost, id: ResourceHandle, want: ResourceState) -> bool {
        for _ in 0..4000 {
            host.poll();
            if host.state(id) == Some(want) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        host.poll();
        host.state(id) == Some(want)
    }

    fn temp_png(tag: &str, width: u32, height: u32, fill: u8) -> String {
        let path = std::env::temp_dir().join(format!(
            "dvr-resource-host-{}-{tag}.png",
            std::process::id()
        ));
        std::fs::write(&path, png(width, height, fill)).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn registering_an_identity_costs_only_a_slot() {
        let mut host = ResourceHost::new();
        let image = host.register_image();
        let font = host.register_font();
        let extra = host.register(ResourceKind::Image);
        assert_eq!(ImageId::KIND, ResourceKind::Image);
        assert_eq!(font.handle().slot(), 1);
        assert_eq!(host.kind(extra), Some(ResourceKind::Image));
        assert_eq!(host.scene_id(image.handle()), Some(image.pack()));
        let stats = host.stats(DeviceStats::default());
        assert_eq!(stats.logical_resources, 3);
        assert_eq!(stats.unregistered_resources, 3);
        assert_eq!(stats.cpu_bytes, 0, "an identity holds no memory");
        assert_eq!(stats.estimated_gpu_bytes, 0);
        assert!(stats.is_quiet());
        assert!(host.loader().is_none(), "no threads without a request");

        let packed = image.pack();
        host.unregister(image.handle()).unwrap();
        let after = host.stats(DeviceStats::default());
        assert_eq!(after.logical_resources, 2);
        assert_eq!(after.arena_slots, 3, "the slot is recycled, not shrunk");
        assert_eq!(
            host.scene_id(image.handle()),
            None,
            "the handle is now stale"
        );
        assert_eq!(host.scene_id(extra), Some(extra.pack()));
        assert_eq!(packed, image.handle().pack());
    }

    #[test]
    fn a_stored_image_is_addressable_and_offered_for_upload() {
        let mut host = ResourceHost::new();
        let id = host.register(ResourceKind::Image);
        let outcome = host.store_image(id, pixels(4, 4, 9), None, 64).unwrap();
        assert_eq!(outcome, ShareOutcome::Unique);
        assert_eq!(host.state(id), Some(ResourceState::Decoded));
        assert_eq!(host.image(id).unwrap().pixels, vec![9; 64]);
        assert_eq!(host.content(id), Some(pixels(4, 4, 9).fingerprint()));
        let stats = host.stats(DeviceStats::default());
        assert_eq!(stats.cpu_bytes, 64);
        assert_eq!(stats.retained_asset_bytes, 64);
        assert!(stats.within_budget());
        let tickets = host.upload_requests();
        assert_eq!(tickets.len(), 1);
        assert_eq!(tickets[0].id, id);
        assert_eq!(tickets[0].version, 1);
        assert_eq!(tickets[0].shares, None);
        assert!(tickets[0].estimated_gpu_bytes >= 64);
        // A font asks for its source bytes instead, and never for pixels.
        let font = host.register(ResourceKind::Font);
        assert!(host.image(font).is_none());
        assert!(host.font(font).is_none(), "nothing stored yet");
    }

    #[test]
    fn identical_content_is_allocated_once() {
        let mut host = ResourceHost::new();
        let first = host.register(ResourceKind::Image);
        let second = host.register(ResourceKind::Image);
        host.store_image(first, pixels(4, 4, 9), None, 64).unwrap();
        let outcome = host.store_image(second, pixels(4, 4, 9), None, 64).unwrap();
        assert_eq!(
            outcome,
            ShareOutcome::Shared {
                canonical: first,
                bytes: 64
            }
        );
        assert_eq!(host.assets().len(), 1, "one allocation for two resources");
        assert_eq!(host.stats(DeviceStats::default()).cpu_bytes, 64);
        assert_eq!(host.canonical(second), Some(first));
        assert_eq!(host.content_holder(second), Some(first));
        assert_eq!(host.image(second).unwrap().pixels, vec![9; 64]);
        assert_eq!(host.members(second).len(), 2);
        // Different extent, same pixel bytes: another asset, because row stride is part of the content.
        let third = host.register(ResourceKind::Image);
        host.store_image(third, pixels(2, 8, 9), None, 64).unwrap();
        assert_eq!(host.assets().len(), 2);
        assert!(!host.dedup().shares(second, third));
        let stats = host.stats(DeviceStats::default());
        assert_eq!(stats.deduplication_hits, 1);
        assert_eq!(stats.deduplication_saved_bytes, 64);
    }

    #[test]
    fn duplicate_requests_decode_once() {
        let mut host = threaded();
        let first = host.register(ResourceKind::Image);
        let second = host.register(ResourceKind::Image);
        let bytes = png(2, 2, 3);
        assert_eq!(
            host.submit_memory(first, bytes.clone()).unwrap(),
            SubmitOutcome::Scheduled
        );
        assert_eq!(
            host.submit_memory(second, bytes.clone()).unwrap(),
            SubmitOutcome::Waiting { canonical: first },
            "the same source is never decoded twice"
        );
        assert_eq!(host.state(second), Some(ResourceState::Loading));
        assert!(wait_state(&mut host, first, ResourceState::Decoded));
        // One completion, two resources that can draw.
        assert_eq!(host.state(second), Some(ResourceState::Decoded));
        assert_eq!(host.image(second).unwrap().pixels, vec![3; 16]);
        assert_eq!(host.assets().len(), 1);
        let counters = host.counters();
        assert_eq!(counters.loads_submitted, 1);
        assert_eq!(counters.deferred_decodes, 1);
        assert_eq!(counters.loads_applied, 1);
        let stats = host.stats(DeviceStats::default());
        assert_eq!(stats.cache_hits, 1, "the shared decode counts as reuse");
        assert_eq!(stats.loading_resources, 0);
    }

    #[test]
    fn retained_content_answers_a_request_without_a_decode() {
        let mut host = threaded();
        let id = host.register(ResourceKind::Image);
        let bytes = png(3, 3, 7);
        host.submit_memory(id, bytes.clone()).unwrap();
        assert!(wait_state(&mut host, id, ResourceState::Decoded));
        let later = host.register(ResourceKind::Image);
        assert_eq!(
            host.submit_memory(later, bytes.clone()).unwrap(),
            SubmitOutcome::Retained { canonical: id }
        );
        assert_eq!(host.state(later), Some(ResourceState::Decoded));
        assert_eq!(host.canonical(later), Some(id));
        assert_eq!(host.assets().len(), 1);
        assert_eq!(host.counters().retention_hits, 1);
        assert_eq!(host.counters().loads_submitted, 1, "no second decode");
        assert!(host.image(later).is_some());
    }

    #[test]
    fn a_source_of_the_wrong_kind_fails_loudly() {
        let mut host = threaded();
        let font = host.register(ResourceKind::Font);
        host.submit_memory(font, png(1, 1, 1)).unwrap();
        assert!(wait_state(&mut host, font, ResourceState::Failed));
        let failures = host.take_failures();
        assert_eq!(failures.len(), 1);
        assert!(
            matches!(failures[0].1, ResourceError::Malformed { .. }),
            "{:?}",
            failures[0].1
        );
        assert!(host.failures().is_empty(), "drained exactly once");
        assert_eq!(host.stats(DeviceStats::default()).failed_loads, 1);
        // A device-only kind has no source at all, and says so instead of queueing work.
        let texture = host.register(ResourceKind::Texture);
        assert!(
            matches!(
                host.submit_memory(texture, png(1, 1, 1)),
                Err(ResourceError::Invalid(_))
            ),
            "a texture is realized by the renderer"
        );
    }

    #[test]
    fn an_oversized_source_is_refused_before_a_worker_sees_it() {
        let mut host = ResourceHost::new().with_loader(LoaderConfig {
            workers: 1,
            queue_capacity: 4,
            limits: AssetLimits {
                max_encoded_bytes: 16,
                ..AssetLimits::default()
            },
        });
        let id = host.register(ResourceKind::Image);
        let err = host.submit_memory(id, png(16, 16, 1)).unwrap_err();
        assert!(matches!(err, ResourceError::TooLarge { .. }), "{err:?}");
        assert_eq!(host.state(id), Some(ResourceState::Unregistered));
        assert_eq!(host.counters().loads_submitted, 0);
        assert_eq!(host.loader().unwrap().pending(), 0);
    }

    #[test]
    fn a_cpu_budget_refuses_instead_of_growing() {
        let mut host = ResourceHost::with_memory(
            MemoryBudget::UNBOUNDED,
            AssetBudget {
                max_total_bytes: 32,
                max_asset_bytes: 32,
            },
            EvictionPolicy::LeastRecentlyUsed,
        );
        let id = host.register(ResourceKind::Image);
        let err = host
            .store_image(id, pixels(8, 8, 5), None, 256)
            .unwrap_err();
        assert!(matches!(err, ResourceError::OverBudget { .. }), "{err:?}");
        assert_eq!(host.counters().retention_refusals, 1);
        assert_eq!(host.failures().len(), 1);
        assert_eq!(
            host.state(id),
            Some(ResourceState::Unregistered),
            "a refusal changes nothing"
        );
        assert_eq!(host.assets().len(), 0);
        assert_eq!(host.stats(DeviceStats::default()).cpu_bytes, 0);
    }

    #[test]
    fn the_upload_handshake_tracks_the_device() {
        let mut host = ResourceHost::new();
        let id = host.register(ResourceKind::Image);
        host.store_image(id, pixels(4, 4, 1), None, 64).unwrap();
        let estimate = host.upload_requests()[0].estimated_gpu_bytes;
        assert!(host.begin_upload(id).unwrap());
        assert_eq!(host.state(id), Some(ResourceState::UploadPending));
        assert!(host.upload_requests().is_empty(), "claimed, not pending");
        assert!(host.finish_upload(id, estimate).unwrap());
        assert_eq!(host.state(id), Some(ResourceState::Ready));
        assert_eq!(
            host.stats(DeviceStats::default()).estimated_gpu_bytes,
            estimate
        );
        assert!(!host.begin_upload(id).unwrap(), "already realized");
        assert!(!host.finish_upload(id, estimate).unwrap());
        // Reading pixels is still possible, and the evictor may not touch a referenced resource.
        host.reference(id).unwrap();
        assert_eq!(host.references(id), Some(1));
        let err = host.release(ResourceHandle::new(700, 0)).unwrap_err();
        assert!(err.is_stale());
    }

    #[test]
    fn an_update_keeps_the_old_content_drawing_until_the_new_one_arrives() {
        let mut host = ResourceHost::new();
        let id = host.register(ResourceKind::Image);
        host.store_image(id, pixels(2, 2, 1), None, 16).unwrap();
        host.begin_upload(id).unwrap();
        host.finish_upload(id, 1024).unwrap();
        assert_eq!(host.state(id), Some(ResourceState::Ready));
        let before = host.image(id).unwrap().pixels.clone();
        assert_eq!(host.version(id), Some(1));

        host.update_memory(id, png(2, 2, 2)).unwrap();
        assert_eq!(host.state(id), Some(ResourceState::Ready), "still drawing");
        assert_eq!(host.image(id).unwrap().pixels, before);
        assert_eq!(host.version(id), Some(1), "nothing has changed yet");
        assert_eq!(host.updating(), 1);
        assert_eq!(host.outstanding(), 1);

        assert!(wait_state(&mut host, id, ResourceState::Decoded));
        assert_eq!(host.image(id).unwrap().pixels, vec![2; 16]);
        assert_eq!(
            host.version(id),
            Some(2),
            "the version is the damage signal"
        );
        assert_eq!(host.stats(DeviceStats::default()).version_bumps, 1);
        assert_eq!(host.counters().updates, 1);
        assert_eq!(host.releases_queued(), 1, "the stale texture must go");
        assert_eq!(host.take_releases(), vec![(id, 1024)]);
        assert_eq!(host.stats(DeviceStats::default()).estimated_gpu_bytes, 0);
        assert_eq!(host.updating(), 0);
    }

    #[test]
    fn updating_to_identical_content_costs_nothing() {
        let mut host = threaded();
        let id = host.register(ResourceKind::Image);
        let bytes = png(2, 2, 6);
        host.submit_memory(id, bytes.clone()).unwrap();
        assert!(wait_state(&mut host, id, ResourceState::Decoded));
        host.begin_upload(id).unwrap();
        host.finish_upload(id, 1024).unwrap();
        let fingerprint = host.content(id);
        host.update_memory(id, bytes.clone()).unwrap();
        for _ in 0..4000 {
            host.poll();
            // The first load already counted, so the update is the second one applied.
            if host.updating() == 0 && host.counters().loads_applied == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(host.state(id), Some(ResourceState::Ready), "still valid");
        assert_eq!(host.version(id), Some(1), "the content did not change");
        assert_eq!(host.content(id), fingerprint);
        assert_eq!(host.releases_queued(), 0);
        assert_eq!(host.counters().updates, 0);
        assert!(host.counters().retention_hits >= 1);
    }

    #[test]
    fn a_failed_update_leaves_the_last_good_content_intact() {
        let mut host = threaded();
        let id = host.register(ResourceKind::Image);
        host.store_image(id, pixels(2, 2, 4), None, 16).unwrap();
        host.begin_upload(id).unwrap();
        host.finish_upload(id, 1024).unwrap();
        host.update_memory(id, b"not an image at all".to_vec())
            .unwrap();
        for _ in 0..4000 {
            host.poll();
            if !host.failures().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(host.state(id), Some(ResourceState::Ready));
        assert_eq!(host.version(id), Some(1));
        assert_eq!(host.image(id).unwrap().pixels, vec![4; 16]);
        assert_eq!(host.counters().loads_failed, 1);
        assert_eq!(host.failures().len(), 1);
        assert_eq!(host.updating(), 0);
        assert_eq!(host.stats(DeviceStats::default()).estimated_gpu_bytes, 1024);
    }

    #[test]
    fn eviction_drops_a_reloadable_copy_and_keeps_the_identity() {
        let path = temp_png("reload", 2, 2, 4);
        let mut host = ResourceHost::with_memory(
            MemoryBudget {
                max_cpu_bytes: 0,
                ..MemoryBudget::UNBOUNDED
            },
            AssetBudget::UNBOUNDED,
            EvictionPolicy::LeastRecentlyUsed,
        );
        host.set_loader_config(LoaderConfig {
            workers: 1,
            queue_capacity: 8,
            limits: AssetLimits::default(),
        });
        let id = host.register(ResourceKind::Image);
        let packed = id.pack();
        host.submit_file(id, path.clone()).unwrap();
        assert!(wait_state(&mut host, id, ResourceState::Decoded));
        assert!(host.origin_of(id).is_some(), "the path is remembered");

        assert_eq!(host.evict_to_fit(), 1);
        assert_eq!(host.state(id), Some(ResourceState::Unregistered));
        assert_eq!(
            host.scene_id(id),
            Some(packed),
            "identity survives eviction"
        );
        assert!(!host.has_content(id));
        assert_eq!(host.assets().len(), 0);
        assert_eq!(host.counters().evictions, 1);
        assert_eq!(host.stats(DeviceStats::default()).evicted_cpu_bytes, 16);

        assert_eq!(host.reconcile(), 1, "the origin is re-read");
        assert_eq!(host.state(id), Some(ResourceState::Loading));
        assert_eq!(host.counters().reloads, 1);
        assert!(wait_state(&mut host, id, ResourceState::Decoded));
        assert_eq!(host.image(id).unwrap().pixels, vec![4; 16]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_cpu_copy_of_an_asset_with_no_origin_is_never_dropped() {
        let mut host = ResourceHost::with_memory(
            MemoryBudget {
                max_cpu_bytes: 0,
                max_gpu_bytes: 0,
                ..MemoryBudget::UNBOUNDED
            },
            AssetBudget::UNBOUNDED,
            EvictionPolicy::LeastRecentlyUsed,
        );
        let id = host.register(ResourceKind::Image);
        host.store_image(id, pixels(4, 4, 7), None, 64).unwrap();
        host.begin_upload(id).unwrap();
        host.finish_upload(id, 1024).unwrap();
        assert_eq!(
            host.evict_to_fit(),
            0,
            "declined: it could never be recovered"
        );
        assert_eq!(
            host.state(id),
            Some(ResourceState::Decoded),
            "the texture went"
        );
        assert_eq!(host.stats(DeviceStats::default()).estimated_gpu_bytes, 0);
        assert_eq!(host.releases_queued(), 1);
        assert_eq!(host.counters().retention_refusals, 1);
        assert_eq!(host.assets().len(), 1, "the bytes stayed");
        assert!(host.has_content(id));
        assert!(host.needs_eviction(), "the shortfall is real, and reported");
        // The first plan looked satisfiable — it proposed the CPU drop the host then declined — so the shortfall is
        // only provable once the copy has become a genuine sole copy. One plan cannot report a shortfall it did not
        // have, and the host does not loop to invent one.
        assert_eq!(host.stats(DeviceStats::default()).unmet_budgets, 0);
        assert_eq!(host.evict_to_fit(), 0);
        let stats = host.stats(DeviceStats::default());
        assert_eq!(
            stats.unmet_budgets, 1,
            "the shortfall is reported, not hidden"
        );
        assert_eq!(host.evictor().stats().skipped_sole_copy, 1);
        assert_eq!(
            host.counters().retention_refusals,
            1,
            "the declination counted once"
        );
        assert_eq!(host.counters().evictions, 0);
    }

    #[test]
    fn a_referenced_resource_is_never_a_victim() {
        let mut host = ResourceHost::with_memory(
            MemoryBudget {
                max_cpu_bytes: 0,
                ..MemoryBudget::UNBOUNDED
            },
            AssetBudget::UNBOUNDED,
            EvictionPolicy::LeastRecentlyUsed,
        );
        let id = host.register(ResourceKind::Image);
        host.store_image(
            id,
            pixels(4, 4, 7),
            Some(AssetOrigin::path("sprite.png")),
            64,
        )
        .unwrap();
        host.reference(id).unwrap();
        assert_eq!(host.evict_to_fit(), 0);
        assert!(host.has_content(id));
        let stats = host.stats(DeviceStats::default());
        assert_eq!(stats.evictions, 0);
        assert_eq!(stats.unreferenced_resources, 0);
        assert!(
            stats.unmet_budgets >= 1,
            "an unsatisfiable budget is reported"
        );
        assert_eq!(host.evictor().stats().skipped_referenced, 1);
        host.release(id).unwrap();
        assert_eq!(host.evict_to_fit(), 1, "the same victim, once unreferenced");
        assert_eq!(host.state(id), Some(ResourceState::Unregistered));
    }

    #[test]
    fn explicit_invalidation_does_not_wait_for_a_budget() {
        let mut host = ResourceHost::new();
        let keep = host.register(ResourceKind::Image);
        let drop = host.register(ResourceKind::Image);
        // Different content: two identical assets would be one allocation, and the follower has nothing to drop.
        for (id, fill) in [(keep, 1u8), (drop, 2)] {
            host.store_image(id, pixels(2, 2, fill), Some(AssetOrigin::path("x.png")), 16)
                .unwrap();
        }
        assert_eq!(host.invalidate(drop), 1);
        assert!(
            host.has_content(keep),
            "only the named resource was touched"
        );
        assert!(!host.has_content(drop));
        assert_eq!(host.assets().len(), 1);
        assert_eq!(host.canonical(keep), Some(keep), "its own group survives");
        // A referenced resource refuses even an explicit request.
        host.reference(keep).unwrap();
        assert_eq!(host.invalidate(keep), 0);
        assert_eq!(host.evictor().stats().skipped_referenced, 1);
    }

    #[test]
    fn reconcile_re_adopts_followers_after_their_canonical_is_reloaded() {
        let mut host = ResourceHost::with_memory(
            MemoryBudget {
                max_cpu_bytes: 0,
                ..MemoryBudget::UNBOUNDED
            },
            AssetBudget::UNBOUNDED,
            EvictionPolicy::LeastRecentlyUsed,
        );
        host.set_loader_config(LoaderConfig {
            workers: 1,
            queue_capacity: 8,
            limits: AssetLimits::default(),
        });
        let path = temp_png("followers", 2, 2, 8);
        let canonical = host.register(ResourceKind::Image);
        let follower = host.register(ResourceKind::Image);
        host.submit_file(canonical, path.clone()).unwrap();
        assert!(wait_state(&mut host, canonical, ResourceState::Decoded));
        host.submit_memory(follower, png(2, 2, 8)).unwrap();
        // The follower's own decode lands and converges on the canonical's bytes in the dedup index.
        assert!(wait_state(&mut host, follower, ResourceState::Decoded));
        assert_eq!(host.canonical(follower), Some(canonical));
        assert_eq!(host.assets().len(), 1, "one allocation for one asset");

        // Evicting the canonical leaves the follower pointing at nothing.
        host.set_budget(MemoryBudget {
            max_cpu_bytes: 0,
            ..MemoryBudget::UNBOUNDED
        });
        assert_eq!(host.evict_to_fit(), 1);
        assert!(!host.has_content(canonical));
        assert_eq!(host.state(follower), Some(ResourceState::Unregistered));
        assert_eq!(host.reconcile(), 1, "the canonical is re-read");
        assert!(wait_state(&mut host, canonical, ResourceState::Decoded));
        host.reconcile();
        assert_eq!(
            host.state(follower),
            Some(ResourceState::Decoded),
            "and the follower adopts it instead of decoding again"
        );
        assert_eq!(host.image(follower).unwrap().pixels, vec![8; 16]);
        assert_eq!(host.assets().len(), 1, "still one copy of the content");
        let _ = std::fs::remove_file(&path);
    }

    /// A registration that was never requested is exactly what `Unregistered` means. Reconcile must not fail or
    /// reload it, or an application that registers ahead of use would be punished every time it reconciles.
    #[test]
    fn reconcile_leaves_a_resource_that_was_never_requested_alone() {
        let path = temp_png("idle", 2, 2, 5);
        let mut host = ResourceHost::with_memory(
            MemoryBudget {
                max_cpu_bytes: 0,
                ..MemoryBudget::UNBOUNDED
            },
            AssetBudget::UNBOUNDED,
            EvictionPolicy::LeastRecentlyUsed,
        );
        host.set_loader_config(LoaderConfig {
            workers: 1,
            queue_capacity: 8,
            limits: AssetLimits::default(),
        });
        let fresh = host.register_image();
        let loaded = host.register(ResourceKind::Image);
        host.store_image(
            loaded,
            pixels(2, 2, 5),
            Some(AssetOrigin::path(path.clone())),
            16,
        )
        .unwrap();
        assert_eq!(
            host.reconcile(),
            0,
            "the loaded one still holds its bytes, the other never had any"
        );
        assert_eq!(
            host.state(fresh.handle()),
            Some(ResourceState::Unregistered)
        );
        assert_eq!(host.counters().orphaned_followers, 0);

        assert_eq!(host.evict_to_fit(), 1);
        assert_eq!(host.reconcile(), 1, "only the emptied one is re-read");
        assert_eq!(
            host.state(fresh.handle()),
            Some(ResourceState::Unregistered)
        );
        assert!(wait_state(&mut host, loaded, ResourceState::Decoded));
        assert_eq!(host.image(loaded).unwrap().pixels, vec![5; 16]);
        assert_eq!(host.counters().orphaned_followers, 0);
        let _ = std::fs::remove_file(&path);
    }

    /// A shared device object is charged to the resource that created it. If eviction releases that resource, the
    /// renderer may legitimately keep the object for its group mates — and must hand the charge over, or the report
    /// would claim the device holds nothing while pixels are still being sampled from it.
    #[test]
    fn a_device_charge_follows_the_object_that_keeps_drawing() {
        let mut host = ResourceHost::with_memory(
            MemoryBudget {
                max_gpu_bytes: 0,
                ..MemoryBudget::UNBOUNDED
            },
            AssetBudget::UNBOUNDED,
            EvictionPolicy::LeastRecentlyUsed,
        );
        let owner = host.register(ResourceKind::Image);
        let mate = host.register(ResourceKind::Image);
        let origin = Some(AssetOrigin::path("shared.png"));
        host.store_image(owner, pixels(4, 4, 1), origin.clone(), 64)
            .unwrap();
        host.store_image(mate, pixels(4, 4, 1), origin, 64).unwrap();
        assert_eq!(host.canonical(mate), Some(owner));
        host.begin_upload(owner).unwrap();
        host.finish_upload(owner, 1024).unwrap();
        host.begin_upload(mate).unwrap();
        // The reuse cost the renderer nothing, so it charges the mate nothing: one texture, one charge.
        host.finish_upload(mate, 0).unwrap();
        assert_eq!(host.stats(DeviceStats::default()).estimated_gpu_bytes, 1024);

        // Only the device side of the group's canonical is over budget, so that is all the plan takes.
        assert_eq!(host.evict_to_fit(), 0, "no CPU copy was released");
        assert_eq!(host.state(owner), Some(ResourceState::Decoded));
        assert_eq!(
            host.state(mate),
            Some(ResourceState::Ready),
            "still drawing"
        );
        assert_eq!(host.take_releases(), vec![(owner, 1024)]);
        assert_eq!(host.stats(DeviceStats::default()).estimated_gpu_bytes, 0);

        assert!(
            !host.reassign_device(mate, 0),
            "a zero charge is not a fact worth recording"
        );
        assert!(host.reassign_device(mate, 1024), "the mate carries it now");
        assert_eq!(host.stats(DeviceStats::default()).estimated_gpu_bytes, 1024);
        assert!(
            !host.reassign_device(mate, 512),
            "one resource cannot carry two charges for one object"
        );
        assert!(
            !host.reassign_device(ResourceHandle::new(9, 9), 1024),
            "a stale handle is refused, not adopted"
        );
        let stats = host.stats(DeviceStats::default());
        assert_eq!(stats.device_charges_moved, 1);
        assert_eq!(
            stats.stale_references, 1,
            "the refused handle counted once, in the registry"
        );
    }

    #[test]
    fn device_loss_invalidates_realizations_but_keeps_content() {
        let mut host = ResourceHost::new();
        let ready = host.register(ResourceKind::Image);
        let decoded = host.register(ResourceKind::Image);
        for id in [ready, decoded] {
            host.store_image(id, pixels(2, 2, 3), None, 16).unwrap();
        }
        host.begin_upload(ready).unwrap();
        host.finish_upload(ready, 1024).unwrap();
        assert_eq!(host.sync_versions().len(), 2, "both recorded as fresh");
        assert!(host.sync_versions().is_empty(), "nothing has moved since");

        assert_eq!(host.device_lost(), 1);
        let stats = host.stats(DeviceStats::default());
        assert_eq!(stats.estimated_gpu_bytes, 0);
        assert_eq!(host.state(ready), Some(ResourceState::Decoded));
        assert_eq!(host.state(decoded), Some(ResourceState::Decoded));
        assert!(host.has_content(ready), "CPU bytes survive the device");
        assert_eq!(host.version(ready), Some(1), "the content did not change");
        assert_eq!(
            host.sync_versions().len(),
            2,
            "every cached realization is suspect"
        );
        // And the renderer can realize them again through the ordinary handshake.
        host.begin_upload(ready).unwrap();
        assert!(host.finish_upload(ready, 1024).unwrap());
        assert_eq!(host.state(ready), Some(ResourceState::Ready));
    }

    #[test]
    fn shutdown_retires_work_that_will_never_arrive() {
        let mut host = threaded();
        let ids: Vec<ResourceHandle> = (0..3)
            .map(|_| {
                let id = host.register(ResourceKind::Image);
                host.submit_memory(id, png(2, 2, 1)).unwrap();
                id
            })
            .collect();
        host.shutdown();
        for id in ids {
            assert_eq!(host.state(id), Some(ResourceState::Failed), "{id:?}");
        }
        assert!(host.loader().is_none());
        assert_eq!(host.outstanding(), 0);
        assert_eq!(host.stats(DeviceStats::default()).loading_resources, 0);
    }

    #[test]
    fn a_stale_handle_is_refused_once_per_call() {
        let mut host = ResourceHost::new();
        let id = host.register(ResourceKind::Image);
        // Recycle the slot first: a live neighbour would take a different one and there would be nothing stale.
        host.unregister(id).unwrap();
        let replacement = host.register_image();
        let reused = replacement.handle();
        assert_eq!(id.slot(), reused.slot(), "the slot came back");
        assert_ne!(id, reused, "the generation did not");

        assert!(host.submit_memory(id, png(2, 2, 1)).is_err());
        assert!(host.store_image(id, pixels(2, 2, 1), None, 16).is_err());
        assert!(host.reference(id).is_err());
        assert!(host.image(id).is_none());
        let stats = host.stats(DeviceStats::default());
        assert_eq!(
            stats.stale_references, 3,
            "three refused calls, counted once each: the host does not double-count the registry"
        );
        assert_eq!(host.canonical(id), None, "no hint survives a removal");
        assert_eq!(host.state(reused), Some(ResourceState::Unregistered));
    }

    #[test]
    fn the_report_describes_the_host_without_changing_it() {
        let mut host = ResourceHost::new();
        let a = host.register(ResourceKind::Image);
        let b = host.register(ResourceKind::Image);
        host.store_image(a, pixels(4, 4, 1), None, 64).unwrap();
        host.store_image(b, pixels(4, 4, 1), None, 64).unwrap();
        host.begin_upload(a).unwrap();
        host.finish_upload(a, 1024).unwrap();
        host.tick();
        let device = DeviceStats {
            gpu_resources: 1,
            pending_uploads: 0,
            uploads: 1,
            releases: 0,
        };
        let first = host.stats(device);
        let second = host.stats(device);
        assert_eq!(first, second, "diagnostics are read-only");
        assert_eq!(first.logical_resources, 2);
        assert_eq!(first.ready_resources, 1);
        assert_eq!(first.decoded_resources, 1);
        assert_eq!(first.cpu_bytes, 64);
        assert_eq!(first.retained_asset_bytes, 64);
        assert_eq!(first.estimated_gpu_bytes, 1024);
        assert_eq!(first.deduplication_hits, 1);
        assert_eq!(first.gpu_resource_count, 1);
        assert_eq!(first.loads_submitted, 0);
        assert!(
            first.is_quiet(),
            "nothing is in flight: no load, no upload, no eviction"
        );
        let text = host.report(device);
        assert_eq!(text.lines().count(), 7);
        assert!(text.contains("resources: 2 live"));
        assert!(text.contains("dedup: 1 groups") || text.contains("dedup: 2 groups"));
    }
}
