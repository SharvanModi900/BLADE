//! Off-thread asset loading: bounded queue, small worker pool, cancellation, deterministic shutdown.
//!
//! The render thread must never wait on a disk read or a decode. This module moves both to a fixed pool of
//! background workers and hands results back through a completion queue the *render thread drains*, which is
//! also what keeps the GPU single-owner: **a worker never touches a device, a queue or a bind group** — it
//! produces validated [`LoadedAsset`]s and nothing else. Uploading is a separate step, driven from
//! `dvr-render`, because wgpu objects belong to the thread that owns submission.
//!
//! ## Ownership and shutdown, stated exactly
//!
//! * The **render thread** owns the [`AssetLoader`]. It submits with [`AssetLoader::request`] and collects with
//!   [`AssetLoader::take_completions`]. The registry is never reachable from a worker, so no lock is held — or
//!   even exists — across a decode: that is the deadlock class a shared-mutable-registry design invites.
//! * Each **worker thread** owns only the request it popped: the source blob and the configured
//!   [`AssetLimits`], shared immutably.
//! * Results travel back on a channel whose depth is bounded by the number of outstanding requests (queued +
//!   in flight, both capped), so the return path cannot grow without limit either.
//! * [`AssetLoader::shutdown`] closes the queue, wakes every worker and joins them. A worker *mid-decode* is
//!   allowed to finish first: unwinding a decode from outside is not possible without unsafe machinery, so the
//!   [`AssetLimits`] size ceiling is what bounds the join. A real limit, documented rather than hidden behind an
//!   instant-shutdown claim.
//! * Dropping the loader shuts it down; no worker thread outlives the loader that spawned it.
//!
//! ## Where lifecycle state lives
//!
//! The loader never mutates resource state. A completion says "these bytes are ready for handle X", and
//! [`crate::host`] applies it through `ResourceRegistry::try_set_state` from `Loading` only. A result for a
//! handle that was cancelled, evicted or removed meanwhile is therefore dropped at the host, and a stale handle
//! cannot resurrect a released resource — see the `load` tests and `host` tests together.

use std::collections::VecDeque;
use std::fs;
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use crate::asset::AssetOrigin;
use crate::error::{ResourceError, ResourceResult};
use crate::fingerprint::ContentFingerprint;
use crate::id::ResourceHandle;
use crate::state::ResourceKind;
use crate::validate::{AssetLimits, DecodedImage, check_font, decode_image};

/// Where a resource's bytes should come from.
///
/// Two variants only, on purpose: Milestone 6 loads local files and accepts in-memory blobs. No URLs, no
/// archives, no streaming — each of those would need its own cancellation and budget story.
#[derive(Clone, Debug)]
pub enum AssetSource {
    /// Bytes the application already has (an embedded asset, a hot-swapped icon).
    Memory(Vec<u8>),
    /// A local path, read by a worker so the read itself stays off the render thread.
    File(String),
}

impl AssetSource {
    /// The origin recorded alongside the decoded asset, so a later drop can be re-read from disk.
    pub fn origin(&self) -> Option<AssetOrigin> {
        match self {
            AssetSource::File(p) => Some(AssetOrigin::path(p.clone())),
            AssetSource::Memory(_) => None,
        }
    }

    /// A short label for diagnostics; never includes file *contents*.
    pub fn describe(&self) -> String {
        match self {
            AssetSource::File(p) => p.clone(),
            AssetSource::Memory(b) => format!("{} in-memory bytes", b.len()),
        }
    }
}

/// One asset that finished loading and validating on a worker.
#[derive(Clone, Debug)]
pub enum LoadedAsset {
    Image {
        id: ResourceHandle,
        image: DecodedImage,
        origin: Option<AssetOrigin>,
        encoded_bytes: u64,
    },
    Font {
        id: ResourceHandle,
        bytes: Vec<u8>,
        origin: Option<AssetOrigin>,
    },
}

impl LoadedAsset {
    pub fn id(&self) -> ResourceHandle {
        match self {
            LoadedAsset::Image { id, .. } | LoadedAsset::Font { id, .. } => *id,
        }
    }

    pub fn kind(&self) -> ResourceKind {
        match self {
            LoadedAsset::Image { .. } => ResourceKind::Image,
            LoadedAsset::Font { .. } => ResourceKind::Font,
        }
    }

    pub fn origin(&self) -> Option<&AssetOrigin> {
        match self {
            LoadedAsset::Image { origin, .. } | LoadedAsset::Font { origin, .. } => origin.as_ref(),
        }
    }

    /// Bytes the CPU store will be charged for.
    pub fn alloc_bytes(&self) -> u64 {
        match self {
            LoadedAsset::Image { image, .. } => image.alloc_bytes(),
            LoadedAsset::Font { bytes, .. } => bytes.capacity() as u64,
        }
    }

    /// Content identity, so the host can index deduplication without re-hashing the asset.
    pub fn fingerprint(&self) -> ContentFingerprint {
        match self {
            LoadedAsset::Image { image, .. } => image.fingerprint(),
            LoadedAsset::Font { bytes, .. } => ContentFingerprint::of_bytes(bytes),
        }
    }
}

/// What a worker decided about one request.
#[derive(Clone, Debug)]
pub enum LoadOutcome {
    Loaded(LoadedAsset),
    Failed {
        id: ResourceHandle,
        error: ResourceError,
    },
}

impl LoadOutcome {
    pub fn id(&self) -> ResourceHandle {
        match self {
            LoadOutcome::Loaded(a) => a.id(),
            LoadOutcome::Failed { id, .. } => *id,
        }
    }
}

/// One queued load.
#[derive(Clone, Debug)]
pub struct LoadRequest {
    pub id: ResourceHandle,
    pub kind: ResourceKind,
    pub source: AssetSource,
}

impl LoadRequest {
    pub fn memory(id: ResourceHandle, kind: ResourceKind, bytes: Vec<u8>) -> Self {
        LoadRequest {
            id,
            kind,
            source: AssetSource::Memory(bytes),
        }
    }

    pub fn file(id: ResourceHandle, kind: ResourceKind, path: impl Into<String>) -> Self {
        LoadRequest {
            id,
            kind,
            source: AssetSource::File(path.into()),
        }
    }
}

/// Tunables for one loader.
#[derive(Clone, Debug)]
pub struct LoaderConfig {
    /// Background decode threads, clamped to `1..=8` by [`AssetLoader::new`]: more trades a bounded pool for
    /// scheduler contention without helping a mostly-I/O-bound pipeline.
    pub workers: usize,
    /// Maximum *queued* (not yet started) requests. In-flight work adds at most `workers` more, so total
    /// outstanding is bounded by `queue_capacity + workers`.
    pub queue_capacity: usize,
    /// Ceilings applied to every asset this loader produces.
    pub limits: AssetLimits,
}

impl Default for LoaderConfig {
    fn default() -> Self {
        LoaderConfig {
            workers: 2,
            queue_capacity: 64,
            limits: AssetLimits::default(),
        }
    }
}

/// Queue state. `inflight` is what makes cancellation honest: a request being decoded is still known, so a
/// cancel can mark it and a worker will discard the result instead of delivering work nobody wants.
#[derive(Debug)]
struct QueueInner {
    pending: VecDeque<LoadRequest>,
    inflight: Vec<ResourceHandle>,
    cancelled: Vec<ResourceHandle>,
    closed: bool,
}

/// A bounded FIFO of load requests with cancellation and a close flag.
///
/// Separate from [`AssetLoader`] because every property worth trusting — it refuses instead of growing, it
/// wakes blocked workers on close, it skips cancelled entries — is testable with no threads, and those tests
/// must not depend on scheduling.
#[derive(Debug)]
pub struct LoadQueue {
    inner: Mutex<QueueInner>,
    not_empty: Condvar,
    capacity: usize,
}

impl LoadQueue {
    fn new(capacity: usize) -> Self {
        LoadQueue {
            inner: Mutex::new(QueueInner {
                pending: VecDeque::new(),
                inflight: Vec::new(),
                cancelled: Vec::new(),
                closed: false,
            }),
            not_empty: Condvar::new(),
            capacity: capacity.max(1),
        }
    }

    /// Enqueue `req`, refusing when the queue is full or closed.
    fn push(&self, req: LoadRequest) -> ResourceResult<()> {
        let mut q = self.inner.lock().expect("load queue lock poisoned");
        if q.closed {
            return Err(ResourceError::Closed);
        }
        if q.pending.len() >= self.capacity {
            return Err(ResourceError::QueueFull {
                capacity: self.capacity,
            });
        }
        q.pending.push_back(req);
        drop(q);
        self.not_empty.notify_one();
        Ok(())
    }

    /// Take the next request, waiting while the queue is empty; `None` means "closed and drained", the only way
    /// a worker leaves its loop. Cancelled entries are skipped and their tokens consumed.
    fn pop(&self) -> Option<LoadRequest> {
        let mut q = self.inner.lock().expect("load queue lock poisoned");
        loop {
            while let Some(req) = q.pending.pop_front() {
                if q.cancelled.contains(&req.id) {
                    q.cancelled.retain(|c| *c != req.id);
                    continue;
                }
                q.inflight.push(req.id);
                return Some(req);
            }
            if q.closed {
                return None;
            }
            q = self.not_empty.wait(q).expect("load queue lock poisoned");
        }
    }

    /// Withdraw a request, queued or in flight. Returns whether anything was outstanding for that handle.
    fn cancel(&self, id: ResourceHandle) -> bool {
        let mut q = self.inner.lock().expect("load queue lock poisoned");
        let queued = match q.pending.iter().position(|r| r.id == id) {
            Some(at) => q.pending.remove(at).is_some(),
            None => false,
        };
        let flying = q.inflight.contains(&id);
        if flying && !q.cancelled.contains(&id) {
            q.cancelled.push(id);
        }
        queued || flying
    }

    /// Report the worker's result and return whether it was cancelled (and must be discarded).
    fn finish(&self, id: ResourceHandle) -> bool {
        let mut q = self.inner.lock().expect("load queue lock poisoned");
        q.inflight.retain(|h| *h != id);
        if q.cancelled.contains(&id) {
            q.cancelled.retain(|c| *c != id);
            return true;
        }
        false
    }

    fn queued(&self) -> usize {
        self.inner
            .lock()
            .expect("load queue lock poisoned")
            .pending
            .len()
    }

    #[allow(dead_code)]
    fn inflight(&self) -> usize {
        self.inner
            .lock()
            .expect("load queue lock poisoned")
            .inflight
            .len()
    }

    fn capacity(&self) -> usize {
        self.capacity
    }

    fn outstanding(&self) -> usize {
        let q = self.inner.lock().expect("load queue lock poisoned");
        q.pending.len() + q.inflight.len()
    }

    /// Close the queue and wake every waiting worker. Queued work is dropped (it will never be decoded); an
    /// in-flight decode still finishes, which is what [`AssetLoader::shutdown`] joins on.
    fn close(&self) {
        let mut q = self.inner.lock().expect("load queue lock poisoned");
        q.closed = true;
        q.pending.clear();
        q.cancelled.clear();
        drop(q);
        self.not_empty.notify_all();
    }
}

/// The worker pool.
#[derive(Debug)]
pub struct AssetLoader {
    queue: Arc<LoadQueue>,
    rx: Mutex<std::sync::mpsc::Receiver<LoadOutcome>>,
    /// Completions produced by workers and not yet taken by the host. Counted rather than queried, because
    /// `Receiver::len` is unstable and a `Mutex` around the receiver would anyway not expose a queue length.
    undelivered: Arc<AtomicUsize>,
    limits: AssetLimits,
    workers: Mutex<Vec<JoinHandle<()>>>,
    worker_count: usize,
    closed: bool,
}

impl AssetLoader {
    /// Start `cfg.workers` background threads. They idle on the queue until a request arrives.
    pub fn new(cfg: LoaderConfig) -> Self {
        let workers = cfg.workers.clamp(1, 8);
        let queue = Arc::new(LoadQueue::new(cfg.queue_capacity));
        let (tx, rx) = std::sync::mpsc::channel();
        let undelivered = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::with_capacity(workers);
        for index in 0..workers {
            let queue = Arc::clone(&queue);
            let tx = tx.clone();
            let counting = CountedSender {
                tx,
                undelivered: Arc::clone(&undelivered),
            };
            let limits = cfg.limits;
            handles.push(
                std::thread::Builder::new()
                    .name(format!("dvr-load-{index}"))
                    .spawn(move || worker(queue, counting, limits))
                    .expect("spawn asset worker"),
            );
        }
        // The pool holds its own clones; dropping this one means "no sender for the loader itself", which is
        // exactly right — only workers produce, only the host consumes.
        drop(tx);
        AssetLoader {
            queue,
            rx: Mutex::new(rx),
            undelivered,
            limits: cfg.limits,
            workers: Mutex::new(handles),
            worker_count: workers,
            closed: false,
        }
    }

    /// Queue one load. Fails with [`ResourceError::QueueFull`] rather than growing, and with
    /// [`ResourceError::Closed`] after shutdown.
    pub fn request(&self, req: LoadRequest) -> ResourceResult<()> {
        self.queue.push(req)
    }

    /// Queue a memory source.
    pub fn request_memory(
        &self,
        id: ResourceHandle,
        kind: ResourceKind,
        bytes: Vec<u8>,
    ) -> ResourceResult<()> {
        self.request(LoadRequest::memory(id, kind, bytes))
    }

    /// Queue a local file.
    pub fn request_file(
        &self,
        id: ResourceHandle,
        kind: ResourceKind,
        path: impl Into<String>,
    ) -> ResourceResult<()> {
        self.request(LoadRequest::file(id, kind, path))
    }

    /// Withdraw an outstanding request. A worker that is already decoding it discards the result.
    pub fn cancel(&self, id: ResourceHandle) -> bool {
        self.queue.cancel(id)
    }

    /// Take every completion available *right now*, without blocking the caller.
    ///
    /// Drained once per frame by the host: that is what makes "loading never stalls the render loop" true
    /// rather than aspirational.
    pub fn take_completions(&self) -> Vec<LoadOutcome> {
        let rx = self.rx.lock().expect("completion receiver lock poisoned");
        let mut out = Vec::new();
        while let Ok(o) = rx.try_recv() {
            out.push(o);
        }
        drop(rx);
        self.undelivered.fetch_sub(out.len(), Ordering::AcqRel);
        out
    }

    /// Requests queued or in flight.
    pub fn pending(&self) -> usize {
        self.queue.outstanding()
    }

    /// Requests not yet picked up by a worker.
    pub fn queued(&self) -> usize {
        self.queue.queued()
    }

    /// Worker count the loader actually runs (after clamping).
    pub fn workers(&self) -> usize {
        self.worker_count
    }

    /// Completions produced but not yet drained.
    pub fn ready(&self) -> usize {
        self.undelivered.load(Ordering::Acquire)
    }

    pub fn limits(&self) -> &AssetLimits {
        &self.limits
    }

    pub fn queue_capacity(&self) -> usize {
        self.queue.capacity()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Close the queue and join the workers. Idempotent.
    pub fn shutdown(&mut self) {
        self.closed = true;
        self.queue.close();
        let handles = match self.workers.lock() {
            Ok(mut w) => std::mem::take(&mut *w),
            Err(_) => Vec::new(),
        };
        for h in handles {
            // `close` emptied the queue and woke every waiter, so a waiting worker exits immediately; a busy
            // one finishes its (size-bounded) decode first. Joining here cannot deadlock.
            let _ = h.join();
        }
    }
}

impl Drop for AssetLoader {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// A worker's send handle, which keeps [`AssetLoader::ready`] honest without relying on an unstable
/// `Receiver::len`. The count is incremented before the value becomes visible to the host and decremented as
/// completions are taken, so it is a *lower* bound only in the instant between the two — never an overstatement
/// of work the host has not yet seen.
struct CountedSender {
    tx: std::sync::mpsc::Sender<LoadOutcome>,
    undelivered: Arc<AtomicUsize>,
}

impl CountedSender {
    fn send(&self, outcome: LoadOutcome) -> Result<(), LoadOutcome> {
        self.undelivered.fetch_add(1, Ordering::Release);
        match self.tx.send(outcome) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.undelivered.fetch_sub(1, Ordering::AcqRel);
                Err(e.0)
            }
        }
    }
}

/// The worker body: pop, decode, deliver — unless the request was cancelled in the meantime.
fn worker(queue: Arc<LoadQueue>, tx: CountedSender, limits: AssetLimits) {
    while let Some(req) = queue.pop() {
        let outcome = load_one(&req, &limits);
        if queue.finish(req.id) {
            // Cancelled while decoding: the result is nobody's, so it is dropped and the request counted as
            // returned rather than delivered.
            continue;
        }
        if tx.send(outcome).is_err() {
            // Nobody is receiving any more: the loader is gone. Exiting is correct.
            return;
        }
    }
}

/// Read, validate and decode one request. Pure: no shared state, no device, no registry.
pub fn load_one(req: &LoadRequest, limits: &AssetLimits) -> LoadOutcome {
    let bytes = match read_bytes(&req.source, limits) {
        Ok(b) => b,
        Err(error) => return LoadOutcome::Failed { id: req.id, error },
    };
    match req.kind {
        ResourceKind::Image => match decode_image(&bytes, limits) {
            Ok(image) => LoadOutcome::Loaded(LoadedAsset::Image {
                id: req.id,
                image,
                origin: req.source.origin(),
                encoded_bytes: bytes.len() as u64,
            }),
            Err(error) => LoadOutcome::Failed { id: req.id, error },
        },
        ResourceKind::Font => match check_font(&bytes, limits) {
            Ok(()) => LoadOutcome::Loaded(LoadedAsset::Font {
                id: req.id,
                bytes,
                origin: req.source.origin(),
            }),
            Err(error) => LoadOutcome::Failed { id: req.id, error },
        },
        // Textures, buffers and samplers are device objects produced by `dvr-render`, not assets to be read
        // from disk; asking the loader for one is a caller error, reported rather than guessed at.
        other => LoadOutcome::Failed {
            id: req.id,
            error: ResourceError::Invalid(format!(
                "{} resources are device objects, not loadable assets",
                other.name()
            )),
        },
    }
}

/// Fetch the blob, refusing an oversized file before it is read into memory.
fn read_bytes(source: &AssetSource, limits: &AssetLimits) -> ResourceResult<Vec<u8>> {
    match source {
        AssetSource::Memory(b) => {
            if b.len() > limits.max_encoded_bytes {
                return Err(ResourceError::TooLarge {
                    what: "encoded asset",
                    value: b.len() as u64,
                    max: limits.max_encoded_bytes as u64,
                });
            }
            Ok(b.clone())
        }
        AssetSource::File(path) => {
            let meta = fs::metadata(path).map_err(|_| ResourceError::Source(path.clone()))?;
            if !meta.is_file() {
                return Err(ResourceError::Invalid(format!("{path} is not a file")));
            }
            if meta.len() > limits.max_encoded_bytes as u64 {
                return Err(ResourceError::TooLarge {
                    what: "encoded asset",
                    value: meta.len(),
                    max: limits.max_encoded_bytes as u64,
                });
            }
            fs::read(path).map_err(|_| ResourceError::Source(path.clone()))
        }
    }
}

/// Encode an in-memory image as PNG — for examples and tests that need a genuinely decodable asset rather than
/// a fixture checked into the repository.
pub fn encode_png(width: u32, height: u32, rgba: Vec<u8>) -> ResourceResult<Vec<u8>> {
    let img = image::ImageBuffer::<image::Rgba<u8>, Vec<u8>>::from_raw(width, height, rgba)
        .ok_or_else(|| ResourceError::Invalid("buffer does not match extent".into()))?;
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| ResourceError::Invalid(format!("png encode: {e}")))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::DynamicImage::new_rgba8(w, h);
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn id(slot: u32) -> ResourceHandle {
        ResourceHandle::new(slot, 0)
    }

    fn req(slot: u32) -> LoadRequest {
        LoadRequest::memory(id(slot), ResourceKind::Image, vec![1])
    }

    #[test]
    fn queue_refuses_rather_than_grows() {
        let q = LoadQueue::new(2);
        assert_eq!(q.outstanding(), 0);
        q.push(req(0)).unwrap();
        q.push(req(1)).unwrap();
        assert!(matches!(
            q.push(req(2)),
            Err(ResourceError::QueueFull { capacity: 2 })
        ));
        assert_eq!(q.outstanding(), 2);
        // Popping makes room again, in submission order.
        assert_eq!(q.pop().unwrap().id, id(0));
        assert_eq!(q.pop().unwrap().id, id(1));
        q.push(req(3)).unwrap();
        assert_eq!(q.queued(), 1);
    }

    #[test]
    fn a_closed_queue_wakes_waiters_and_refuses_work() {
        let q = Arc::new(LoadQueue::new(4));
        let waiter_q = Arc::clone(&q);
        let waiter = std::thread::spawn(move || waiter_q.pop());
        std::thread::yield_now();
        q.close();
        assert!(
            waiter.join().unwrap().is_none(),
            "a blocked worker exits when the queue closes"
        );
        assert!(matches!(q.push(req(9)), Err(ResourceError::Closed)));
    }

    #[test]
    fn cancellation_removes_queued_work_once() {
        let q = LoadQueue::new(4);
        for slot in 0..3 {
            q.push(req(slot)).unwrap();
        }
        assert!(q.cancel(id(1)));
        assert_eq!(q.outstanding(), 2);
        assert!(
            !q.cancel(id(1)),
            "a second cancel finds nothing outstanding"
        );
        assert_eq!(q.pop().unwrap().id, id(0));
        assert_eq!(
            q.pop().unwrap().id,
            id(2),
            "the cancelled entry was skipped"
        );
        assert_eq!(q.outstanding(), 2, "the two popped requests are in flight");
        assert!(!q.finish(id(0)));
        assert!(!q.finish(id(2)));
        assert_eq!(q.outstanding(), 0);
    }

    #[test]
    fn cancelling_in_flight_drops_the_result() {
        let q = LoadQueue::new(4);
        q.push(req(5)).unwrap();
        assert_eq!(q.pop().unwrap().id, id(5));
        assert!(q.cancel(id(5)), "still known, because it is in flight");
        assert!(q.finish(id(5)), "the worker is told to discard");
        assert_eq!(q.outstanding(), 0);
        assert!(!q.finish(id(5)), "the token was consumed");
    }

    #[test]
    fn valid_memory_assets_load() {
        let mut loader = AssetLoader::new(LoaderConfig::default());
        loader
            .request_memory(id(0), ResourceKind::Image, png(6, 4))
            .unwrap();
        let sfnt = vec![0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];
        let sfnt_hash = sfnt.clone();
        loader
            .request_memory(id(1), ResourceKind::Font, sfnt)
            .unwrap();
        let done = drain(&mut loader, 2);
        assert_eq!(done.len(), 2, "both assets came back: {done:?}");
        let loaded: Vec<_> = done
            .iter()
            .filter_map(|o| match o {
                LoadOutcome::Loaded(a) => Some(a.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(loaded.len(), 2, "neither request failed: {done:?}");
        // Completions arrive in worker order, so each assertion is made against the asset it describes.
        let image = loaded
            .iter()
            .find(|a| a.kind() == ResourceKind::Image)
            .expect("the image");
        let font = loaded
            .iter()
            .find(|a| a.kind() == ResourceKind::Font)
            .expect("the font");
        match image {
            LoadedAsset::Image {
                image, id: handle, ..
            } => {
                assert_eq!(*handle, id(0));
                assert_eq!((image.width, image.height, image.pixels.len()), (6, 4, 96));
            }
            other => panic!("expected the image back, got {other:?}"),
        }
        assert_eq!(
            image.fingerprint(),
            ContentFingerprint::of_pixels(6, 4, &[0u8; 6 * 4 * 4]),
            "an image is identified by its pixels and extent, which is what dedup keys on"
        );
        assert_eq!(font.id(), id(1));
        assert_eq!(font.fingerprint(), ContentFingerprint::of_bytes(&sfnt_hash));
        assert_eq!(font.alloc_bytes(), 12);
        assert_eq!(
            image.origin(),
            None,
            "in-memory bytes have no path to re-read"
        );
        assert_eq!(loader.pending(), 0);
    }

    #[test]
    fn corrupt_and_invalid_assets_fail_without_killing_the_pool() {
        let mut loader = AssetLoader::new(LoaderConfig::default());
        let mut truncated = png(8, 8);
        truncated.truncate(10);
        loader
            .request_memory(id(0), ResourceKind::Image, truncated)
            .unwrap();
        loader
            .request_memory(id(1), ResourceKind::Image, b"nonsense".to_vec())
            .unwrap();
        loader
            .request_memory(id(2), ResourceKind::Image, png(4, 4))
            .unwrap();
        let done = drain(&mut loader, 3);
        let failures: Vec<_> = done
            .iter()
            .filter_map(|o| match o {
                LoadOutcome::Failed { id, error } => Some((*id, error.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(failures.len(), 2, "{failures:?}");
        assert!(
            failures.iter().all(|(_, e)| matches!(
                e,
                ResourceError::Malformed { .. } | ResourceError::TooLarge { .. }
            )),
            "{failures:?}"
        );
        // The pool survived: the healthy request in the same batch still completed.
        assert!(done.iter().any(|o| o.id() == id(2)));
    }

    #[test]
    fn oversized_assets_report_the_ceiling_that_bit() {
        let mut cfg = LoaderConfig::default();
        cfg.limits.max_dimension = 4;
        let mut loader = AssetLoader::new(cfg);
        loader
            .request_memory(id(0), ResourceKind::Image, png(40, 40))
            .unwrap();
        let done = drain(&mut loader, 1);
        assert!(
            matches!(
                &done[0],
                LoadOutcome::Failed { id: failed, error: ResourceError::TooLarge { what, .. } }
                    if *failed == id(0) && *what == "image dimension"
            ),
            "{:?}",
            done[0]
        );
    }

    #[test]
    fn file_sources_load_and_record_their_origin() {
        let path = temp_path("ok");
        fs::write(&path, png(5, 3)).unwrap();
        let mut loader = AssetLoader::new(LoaderConfig::default());
        let file = path.clone();
        loader
            .request_file(id(0), ResourceKind::Image, &file)
            .unwrap();
        let done = drain(&mut loader, 1);
        let _ = fs::remove_file(&path);
        match &done[0] {
            LoadOutcome::Loaded(LoadedAsset::Image { image, origin, .. }) => {
                assert_eq!((image.width, image.height), (5, 3));
                assert_eq!(origin.as_ref().map(|o| o.0.as_str()), Some(file.as_str()));
            }
            other => panic!("expected a loaded image, got {other:?}"),
        }
    }

    #[test]
    fn a_missing_file_fails_as_a_source_error() {
        let mut loader = AssetLoader::new(LoaderConfig::default());
        let path = temp_path("absent");
        loader
            .request_file(id(0), ResourceKind::Image, &path)
            .unwrap();
        let done = drain(&mut loader, 1);
        assert!(
            matches!(
                &done[0],
                LoadOutcome::Failed {
                    error: ResourceError::Source(_),
                    ..
                }
            ),
            "{:?}",
            done[0]
        );
    }

    #[test]
    fn an_oversized_file_is_refused_before_it_is_read() {
        let path = temp_path("big");
        fs::write(&path, vec![7u8; 4096]).unwrap();
        let mut cfg = LoaderConfig::default();
        cfg.limits.max_encoded_bytes = 128;
        let mut loader = AssetLoader::new(cfg);
        loader
            .request_file(id(0), ResourceKind::Image, &path)
            .unwrap();
        let done = drain(&mut loader, 1);
        let _ = fs::remove_file(&path);
        assert!(
            matches!(
                &done[0],
                LoadOutcome::Failed { error: ResourceError::TooLarge { what, value: 4096, max: 128 }, .. }
                    if *what == "encoded asset"
            ),
            "{:?}",
            done[0]
        );
    }

    #[test]
    fn a_cancelled_request_is_never_delivered() {
        let loader = AssetLoader::new(LoaderConfig::default());
        // Big enough that the decode outlasts the cancel by a wide margin, making the assertion about
        // behaviour rather than about timing luck.
        loader
            .request_memory(id(0), ResourceKind::Image, png(512, 512))
            .unwrap();
        assert!(loader.cancel(id(0)));
        // Bounded by the clock rather than a spin count: what is being waited for is a real 512×512 decode, so a
        // spin budget would measure how loaded this machine happens to be instead of whether cancellation works.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while loader.pending() > 0 && std::time::Instant::now() < deadline {
            loader.take_completions();
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        assert_eq!(loader.pending(), 0, "the worker finished and discarded");
        assert!(
            loader.take_completions().is_empty(),
            "a cancelled load delivers no completion"
        );
    }

    #[test]
    fn shutdown_joins_workers_and_refuses_new_work() {
        let mut loader = AssetLoader::new(LoaderConfig::default());
        for slot in 0..16 {
            let _ = loader.request_memory(id(slot), ResourceKind::Image, png(2, 2));
        }
        loader.shutdown();
        assert!(loader.is_closed());
        assert_eq!(loader.pending(), 0, "queued work was dropped on close");
        assert!(matches!(
            loader.request_memory(id(99), ResourceKind::Image, png(2, 2)),
            Err(ResourceError::Closed)
        ));
        loader.shutdown(); // idempotent: joining twice must not panic
    }

    #[test]
    fn a_full_queue_reports_itself_and_loses_nothing() {
        // Capacity 1 with a slow decode in flight, so the second request is measurably refused rather than
        // racing past. The queued request is still decodable after the first completes.
        let mut loader = AssetLoader::new(LoaderConfig {
            workers: 1,
            queue_capacity: 1,
            ..LoaderConfig::default()
        });
        loader
            .request_memory(id(0), ResourceKind::Image, png(256, 256))
            .unwrap();
        let mut accepted = 1usize; // the request above, which the queue took unconditionally
        let mut next_slot = 1u32;
        let mut refused = false;
        for _ in 0..100_000 {
            match loader.request_memory(id(next_slot), ResourceKind::Image, png(4, 4)) {
                Ok(()) => {
                    accepted += 1;
                    next_slot += 1;
                    std::thread::yield_now();
                }
                Err(ResourceError::QueueFull { capacity }) => {
                    assert_eq!(capacity, 1);
                    refused = true;
                }
                Err(other) => panic!("unexpected refusal: {other}"),
            }
        }
        assert!(refused, "the bounded queue refused instead of growing");
        // `accepted` is what the engine actually took, so the count below is a fact about the queue rather than a
        // guess about how fast this machine decodes: everything admitted must come back, and nothing else can.
        let done = drain(&mut loader, accepted);
        assert!(
            done.iter().all(|o| matches!(o, LoadOutcome::Loaded(_))),
            "everything that was accepted still decoded"
        );
        assert_eq!(done.len(), accepted, "{accepted} request(s) were accepted");
    }

    #[test]
    fn a_device_kind_is_not_loadable() {
        let mut loader = AssetLoader::new(LoaderConfig::default());
        loader
            .request_memory(id(0), ResourceKind::Sampler, vec![1, 2, 3])
            .unwrap();
        let done = drain(&mut loader, 1);
        assert!(matches!(
            &done[0],
            LoadOutcome::Failed {
                error: ResourceError::Invalid(_),
                ..
            }
        ));
    }

    #[test]
    fn duplicate_requests_are_both_processed_at_the_loader() {
        // Deduplication of *requests* is the host's job (it knows what is outstanding); the loader is the
        // transport and reports what it was asked for, twice.
        let mut loader = AssetLoader::new(LoaderConfig::default());
        loader
            .request_memory(id(0), ResourceKind::Image, png(2, 2))
            .unwrap();
        loader
            .request_memory(id(0), ResourceKind::Image, png(2, 2))
            .unwrap();
        let done = drain(&mut loader, 2);
        assert_eq!(done.len(), 2);
        assert!(done.iter().all(|o| o.id() == id(0)));
    }

    #[test]
    fn encoding_helper_produces_decodable_png() {
        let bytes = encode_png(2, 2, vec![3u8; 16]).unwrap();
        let back = decode_image(&bytes, &AssetLimits::default()).unwrap();
        assert_eq!((back.width, back.height), (2, 2));
        assert_eq!(back.pixels[0], 3);
        assert!(encode_png(2, 2, vec![3u8; 15]).is_err());
    }

    #[test]
    fn loaded_assets_report_size_and_fingerprint() {
        let asset = LoadedAsset::Image {
            id: id(4),
            image: DecodedImage::new(2, 2, vec![9u8; 16]).unwrap(),
            origin: Some(AssetOrigin::path("a.png")),
            encoded_bytes: 40,
        };
        assert_eq!(asset.alloc_bytes(), 16);
        assert_eq!(asset.kind(), ResourceKind::Image);
        assert_eq!(
            asset.fingerprint(),
            ContentFingerprint::of_pixels(2, 2, &[9u8; 16])
        );
        assert!(asset.origin().is_some());
    }

    fn temp_path(tag: &str) -> String {
        std::env::temp_dir()
            .join(format!(
                "dvr_resource_load_{}_{}.png",
                tag,
                std::process::id()
            ))
            .to_string_lossy()
            .to_string()
    }

    /// Drain until `want` completions have arrived, keeping the tests free of arbitrary sleeps.
    ///
    /// The wait is bounded by the clock rather than a spin count: what is being waited for is a real decode, so a
    /// spin budget measures how loaded this machine happens to be instead of whether the pool is working. A
    /// regression that never completes still fails — it simply costs the deadline.
    fn drain(loader: &mut AssetLoader, want: usize) -> Vec<LoadOutcome> {
        let mut got = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while got.len() < want && std::time::Instant::now() < deadline {
            got.extend(loader.take_completions());
            if got.len() < want {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        }
        got
    }
}
