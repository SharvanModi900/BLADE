//! # dvr-resource
//!
//! The **logical** half of DVR's resource and asset lifecycle engine (Milestone 6): what an asset *is*, where
//! its bytes live, how it gets loaded without stalling a frame, and when it may be thrown away.
//!
//! ## The rule this crate exists to enforce
//!
//! > Logical resource identity must not depend on GPU object identity.
//!
//! An image a scene node refers to must remain addressable after its texture is evicted, after the GPU device
//! is lost, and after a renderer is rebuilt. That guarantee is only worth trusting if the code that provides
//! it *cannot* name a device — so this crate depends on neither wgpu nor a windowing backend. It compiles and
//! runs its entire test suite headless, on a machine with no adapter. The device side of the story
//! (textures, views, bind groups, the upload queue, the glyph atlas pages, the recovery boundary) lives in
//! `dvr-render`, which depends on this crate and never the other way round.
//!
//! ## Shape of the engine
//!
//! ```text
//! Application → logical API (host) → registry (identity, state, version, accounting, references)
//!                                          │
//!                    ┌─────────────────────┼─────────────────────┐
//!                    ▼                     ▼                     ▼
//!              CPU asset store        dedup index           eviction policy
//!              (decoded pixels,       (content fingerprint)  (budgets, LRU,
//!               retained font bytes)                          ref-guarded)
//!                    ▲
//!                    │  decode + validate off the render thread
//!              asset loader (bounded queue, small worker pool, cancellation)
//! ```
//!
//! * [`id`] — generational [`ResourceHandle`](id::ResourceHandle)s, typed [`ImageId`](id::ImageId) /
//!   [`FontId`](id::FontId), and a lossless pack into the scene's existing `ResourceId` (`u64`) so identity
//!   needs no conversion table at paint time.
//! * [`state`] — one explicit [`ResourceState`](state::ResourceState) per resource with a validated transition
//!   table: no lifecycle boolean combinations, no unrepresentable "uploaded but loading" states.
//! * [`registry`] — the single arena of logical entries: kind, state, content `version`, CPU/GPU byte
//!   accounting, reference counts, last-use clock. Stale handles are detected, never followed.
//! * [`asset`] — bounded CPU-side retention: decoded RGBA pixels, reloadable font source bytes, byte accounting.
//! * [`validate`] — treats assets as untrusted input: dimensions and allocation sizes checked *before* decoding.
//! * [`load`] — the asynchronous pipeline: bounded queue, small configurable worker pool, cancellation tokens,
//!   deterministic shutdown, completions drained on the render thread (GPU work never happens on a worker).
//! * [`dedup`] — content-fingerprint sharing with a byte-equality verification step, so a hash collision cannot
//!   merge two different assets, and never filename-only.
//! * [`cache`] — budget enforcement and eviction *policy* kept separate from resource *identity*: it reads
//!   entries and proposes victims; it never owns or destroys them, and never proposes one that is referenced.
//! * [`host`] — the façade an application drives: register, request, poll, apply, reference, release, evict.
//! * [`stats`] — [`ResourceStats`](stats::ResourceStats): counts, bytes, hits, dedup, evictions, failures,
//!   pending uploads, stale references. Read-only by construction.
//!
//! ## What is deliberately not here
//!
//! No GPU object of any kind; no second change-tracking system (a resource version is consumed by
//! `dvr-render`'s Milestone-5 change detection and cache fingerprints, which stay authoritative); no async
//! runtime, task spawner or thread pool crate — standard-library threads and a bounded channel are enough and
//! keep the worker count knowable; no network or CDN sources (local files and in-memory bytes only); no
//! transcoding, streaming or hot-reload framework.

mod asset;
mod cache;
mod dedup;
mod error;
mod fingerprint;
mod host;
mod id;
mod load;
mod registry;
mod state;
mod stats;
mod validate;
mod version;

pub use asset::{
    Asset, AssetBudget, AssetCounters, AssetOrigin, CpuAssetStore, FontAsset, ImageAsset,
};
pub use cache::{
    Blocked, CacheStats, EvictReason, Eviction, EvictionCandidate, EvictionPlan, EvictionPolicy,
    Evictor, MemoryBudget, SkipCounts,
};
pub use dedup::{
    DedupCounters, DedupIndex, DedupStats, ShareCompat, ShareKey, ShareOutcome, cpu_key,
};
pub use error::{ResourceError, ResourceResult};
pub use fingerprint::ContentFingerprint;
pub use host::{ResourceHost, SubmitOutcome, UploadTicket};
pub use id::{FontId, ImageId, ResourceHandle, TypedResource};
pub use load::{
    AssetLoader, AssetSource, LoadOutcome, LoadQueue, LoadRequest, LoadedAsset, LoaderConfig,
    encode_png, load_one,
};
pub use registry::{RegistryCounters, ResourceEntry, ResourceRegistry, StateCounts};
pub use state::{ResourceKind, ResourceState};
pub use stats::{DeviceStats, HostCounters, ResourceStats};
pub use validate::{
    AssetLimits, DecodedImage, ImageFormat, check_dimensions, check_encoded, check_font,
    decode_image, kind_of,
};
pub use version::ResourceVersions;
