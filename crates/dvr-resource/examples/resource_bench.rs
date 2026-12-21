//! `resource_bench` — the CPU half of Milestone 6, measured where it is designed to run: no device, no window.
//!
//! ```text
//!   cargo run --release -p dvr-resource --example resource_bench
//! ```
//!
//! Every number below is a real measurement from this machine, printed as it was taken. The point of the run is
//! not "fast" but *knowable*: a resource engine that costs an unmeasurable amount for an idle frame and a
//! measurable amount for a busy one is the difference between a runtime that can hold ten thousand images and
//! one that cannot.
//!
//! What is measured, in the order the milestone asks for it:
//!
//! 1. registration at 100 / 1 000 / 10 000 resources;
//! 2. synchronous retention (`store_image`) and the byte accounting that comes with it;
//! 3. duplicate requests — the deduplication ratio, and what a shared group saves, plus the same content asked
//!    for again through the loader, which is where the cache hit rate is measured;
//! 4. lookup, hot and stale (a stale handle must be *refused*, which is a cost worth knowing);
//! 5. reference acquisition and release;
//! 6. asynchronous loading of real PNG files through a bounded queue and a worker pool, against the same work
//!    decoded synchronously on the calling thread — plus a cancellation and a shutdown under load;
//! 7. the upload-queue bookkeeping (`Decoded → UploadPending → Ready`), which is what the renderer drives once
//!    per frame. The device work itself is measured by `dvr-render`'s `resource_gpu_bench`;
//! 8. eviction under a CPU budget, for all three policies, including the ones a reference protects;
//! 9. version invalidation — the per-frame cost of asking "did any resource change", steady state included;
//! 10. the final accounting snapshot, with the totals cross-checked against the store.
//!
//! Timings are the best of several repetitions of a whole batch, reported per operation. `best` rather than mean
//! because a batch measurement on a desktop machine is dominated by whoever else woke up, and the floor is the
//! property that reproduces.

use std::time::{Duration, Instant};

use dvr_resource::{
    AssetBudget, AssetLimits, AssetOrigin, AssetSource, ContentFingerprint, DecodedImage,
    DeviceStats, EvictionPolicy, LoadOutcome, LoadRequest, LoaderConfig, MemoryBudget,
    ResourceHandle, ResourceHost, ResourceKind, ResourceState, ResourceVersions, ShareOutcome,
    SubmitOutcome, encode_png, load_one,
};

const MIB: u64 = 1 << 20;

/// One fill value, so a benchmark that wants *the same* content twice gets it: everything in a group is byte
/// equal, which is what the deduplication measurements are about.
fn image(size: u32, fill: u8) -> DecodedImage {
    DecodedImage::new(size, size, vec![fill; (size * size * 4) as usize]).expect("extent matches")
}

/// One of a batch of distinct images: the body is colored by `i` and the first pixel carries all 24 bits of it.
/// Filling a whole image from `i as u8` looks distinct and is not — past 256 assets it silently re-uses content,
/// so a run meant to measure allocation ends up measuring deduplication instead.
fn pixels(size: u32, i: usize) -> Vec<u8> {
    let mut pixels = vec![(i >> 8) as u8; (size * size * 4) as usize];
    let marker = [i as u8, (i >> 8) as u8, (i >> 16) as u8, 0xff];
    pixels[..4].copy_from_slice(&marker);
    pixels
}

fn image_at(size: u32, i: usize) -> DecodedImage {
    DecodedImage::new(size, size, pixels(size, i)).expect("extent matches")
}

/// A PNG whose content no other file in the batch has, so a load benchmark loads `n` assets and not 256.
fn png_at(size: u32, i: usize) -> Vec<u8> {
    encode_png(size, size, pixels(size, i)).expect("encodable")
}

/// Best of `reps` runs of one whole batch. The closure returns its own duration so a caller can size the batch
/// it wants and still report per-operation numbers.
fn best(reps: usize, mut run: impl FnMut() -> Duration) -> Duration {
    let mut out = Duration::MAX;
    for _ in 0..reps {
        out = out.min(run());
    }
    out
}

/// `best` for a batch that also has to report the state it measured: the fastest run wins, and its value comes
/// with it, so an accounting assertion is always about the sample that produced the number.
fn best_with<T>(reps: usize, mut run: impl FnMut() -> (Duration, T)) -> (Duration, T) {
    let mut out: Option<(Duration, T)> = None;
    for _ in 0..reps {
        let (d, value) = run();
        if out.as_ref().is_none_or(|(best, _)| d < *best) {
            out = Some((d, value));
        }
    }
    out.expect("at least one repetition")
}

fn per(total: Duration, ops: u64) -> f64 {
    if ops == 0 {
        0.0
    } else {
        total.as_secs_f64() * 1e9 / ops as f64
    }
}

fn kib(bytes: u64) -> f64 {
    bytes as f64 / 1024.0
}

fn line(what: &str, ns: f64, unit: &str, note: impl Into<String>) {
    println!("  {:<34} {:>8.1} ns {unit:<7} {}", what, ns, note.into());
}

// ---- 1 / 2. identity and retention ----

fn registration() {
    println!("--- registration (identity only: a slot, a kind, a state) ---");
    for n in [100usize, 1_000, 10_000] {
        let d = best(5, || {
            let mut host = ResourceHost::new();
            let t = Instant::now();
            for _ in 0..n {
                host.register(ResourceKind::Image);
            }
            let d = t.elapsed();
            assert_eq!(host.stats(DeviceStats::default()).logical_resources, n);
            d
        });
        line(
            &format!("{n} resources"),
            per(d, n as u64),
            "/register",
            format!(
                "batch {:.1} µs; an identity allocates no bytes",
                d.as_secs_f64() * 1e6
            ),
        );
    }
    println!();
}

fn retention() {
    println!("--- retention (decoded pixels held on the CPU, accounted as they arrive) ---");
    for (n, size) in [(1_000usize, 16u32), (1_000, 64), (10_000, 16)] {
        let expected = n as u64 * u64::from(size) * u64::from(size) * 4;
        let (d, stats) = best_with(3, || {
            let mut host = ResourceHost::with_memory(
                MemoryBudget::UNBOUNDED,
                AssetBudget::UNBOUNDED,
                EvictionPolicy::LeastRecentlyUsed,
            );
            let ids: Vec<_> = (0..n).map(|_| host.register(ResourceKind::Image)).collect();
            let t = Instant::now();
            for (i, id) in ids.iter().enumerate() {
                host.store_image(
                    *id,
                    image_at(size, i),
                    Some(AssetOrigin(format!("bench://{i}"))),
                    1_024,
                )
                .expect("retained");
            }
            let d = t.elapsed();
            (d, host.stats(DeviceStats::default()))
        });
        line(
            &format!("{n} x {size}x{size} stored"),
            per(d, n as u64),
            "/store",
            format!(
                "cpu {:.0} KiB accounted ({} bytes expected), assets retained {}",
                kib(stats.cpu_bytes),
                expected,
                stats.logical_resources,
            ),
        );
        assert_eq!(
            stats.cpu_bytes, expected,
            "accounting must equal the sum of what was handed over"
        );
    }
    println!();
}

// ---- 3. deduplication ----

fn deduplication() {
    println!("--- deduplication (identical content is allocated once, whatever asked for it) ---");
    let n = 4_000usize;
    let size = 32u32;
    let bytes = u64::from(size) * u64::from(size) * 4;

    let (shared, stats, hits) = {
        let mut host = ResourceHost::with_memory(
            MemoryBudget::UNBOUNDED,
            AssetBudget::UNBOUNDED,
            EvictionPolicy::LeastRecentlyUsed,
        );
        let ids: Vec<_> = (0..n).map(|_| host.register(ResourceKind::Image)).collect();
        let t = Instant::now();
        let mut hits = 0usize;
        for id in &ids {
            if matches!(
                host.store_image(*id, image(size, 200), None, 1_024)
                    .expect("stored"),
                ShareOutcome::Shared { .. }
            ) {
                hits += 1;
            }
        }
        (t.elapsed(), host.stats(DeviceStats::default()), hits)
    };
    let (unique, ustats) = {
        let mut host = ResourceHost::with_memory(
            MemoryBudget::UNBOUNDED,
            AssetBudget::UNBOUNDED,
            EvictionPolicy::LeastRecentlyUsed,
        );
        let ids: Vec<_> = (0..n).map(|_| host.register(ResourceKind::Image)).collect();
        let t = Instant::now();
        for (i, id) in ids.iter().enumerate() {
            host.store_image(*id, image_at(size, i), None, 1_024)
                .expect("stored");
        }
        (t.elapsed(), host.stats(DeviceStats::default()))
    };
    println!(
        "  {:<34} {:>8.1} ns /store   {} of {} joined a group, {} allocation(s) held, {:.1} MiB saved",
        format!("{n} x {size}x{size} identical"),
        per(shared, n as u64),
        hits,
        n,
        stats.retained_asset_bytes / bytes.max(1),
        stats.deduplication_saved_bytes as f64 / MIB as f64,
    );
    println!(
        "  {:<34} {:>8.1} ns /store   {} allocation(s) held, {} groups, {} collisions",
        format!("{n} x {size}x{size} distinct"),
        per(unique, n as u64),
        ustats.retained_asset_bytes / bytes.max(1),
        ustats.deduplication_groups,
        ustats.hash_collisions,
    );
    println!(
        "  deduplication ratio        {:>8.1} x      {} allocations avoided by {} joins; the group is verified byte-for-byte, not trusted on the hash",
        ustats.retained_asset_bytes as f64 / stats.retained_asset_bytes.max(1) as f64,
        n - 1,
        hits,
    );
    assert_eq!(stats.retained_asset_bytes, bytes, "one copy of the content");
    assert_eq!(ustats.retained_asset_bytes, n as u64 * bytes);
    println!();
}

// ---- 3b. repeated requests, answered before any decode ----

/// §20's "repeated image requests" and "duplicate asset requests", measured where they are *asked* rather than
/// where they are stored. An identical encoded source is recognised before a worker is given it, so the second and
/// every later ask costs a fingerprint lookup instead of a read, a decode and an allocation. This is also the only
/// place the run can state a cache hit rate as a measured number instead of a claim.
fn repeated_requests() {
    println!("--- repeated requests (the same encoded source, asked for again) ---");
    let bytes = png_at(64, 11);
    let cfg = LoaderConfig {
        workers: 2,
        queue_capacity: 64,
        limits: AssetLimits::default(),
    };
    let n = 1_000usize;

    // Cold: the first ask has to do all the work. Timed to the *completion*, because the submission is not what an
    // application waits for.
    let (cold, polls) = best_with(1, || {
        let mut host = ResourceHost::new().with_loader(cfg.clone());
        let leader = host.register(ResourceKind::Image);
        let start = Instant::now();
        assert!(
            matches!(
                host.submit_memory(leader, bytes.clone())
                    .expect("scheduled"),
                SubmitOutcome::Scheduled
            ),
            "nothing holds this content yet"
        );
        let mut polls = 0usize;
        while host.poll() == 0 {
            std::thread::sleep(Duration::from_micros(200));
            polls += 1;
        }
        (start.elapsed(), polls)
    });
    println!(
        "  {:<34} {:>8.1} µs /ask      read + decode + allocate: applied after {polls} poll(s)",
        "first ask (cold)",
        cold.as_secs_f64() * 1e6,
    );

    // Warm: a store that already holds the content, asked for it again by a thousand fresh resources. Each
    // repetition builds its own host, so the batch is repeatable and only the asks fall inside the window.
    let (warm, (joined, stats)) = best_with(3, || {
        let mut host = ResourceHost::new().with_loader(cfg.clone());
        let leader = host.register(ResourceKind::Image);
        let _ = host.submit_memory(leader, bytes.clone());
        while host.poll() == 0 {
            std::thread::sleep(Duration::from_micros(200));
        }
        let ids: Vec<_> = (0..n).map(|_| host.register(ResourceKind::Image)).collect();
        let start = Instant::now();
        let mut joined = 0usize;
        for id in &ids {
            if matches!(
                host.submit_memory(*id, bytes.clone()).expect("asked"),
                SubmitOutcome::Retained { .. }
            ) {
                joined += 1;
            }
        }
        let elapsed = start.elapsed();
        host.poll();
        let stats = host.stats(DeviceStats::default());
        (elapsed, (joined, stats))
    });
    assert_eq!(
        joined, n,
        "every identical source joined the group it matches"
    );
    assert_eq!(
        stats.loads_submitted, 1,
        "one decode served the whole batch"
    );
    assert_eq!(
        stats.cache_hits as usize, n,
        "the other asks were answered without a decode"
    );
    assert_eq!(stats.logical_resources, n + 1);
    line(
        &format!("{n} identical asks (warm)"),
        per(warm, n as u64),
        "/ask",
        format!(
            "{joined} joined the group, {} decode for {} resources",
            stats.loads_submitted, stats.logical_resources,
        ),
    );
    // What the reuse answer is made of, so the warm figure above can be read rather than admired: an identical
    // ask hashes the *encoded source* it was handed and joins the group. It must not hash the asset it is
    // avoiding — that is the whole point of answering without a decode.
    let hashed = best(3, || {
        let t = Instant::now();
        for _ in 0..200 {
            std::hint::black_box(ContentFingerprint::of_bytes(&bytes));
        }
        t.elapsed()
    });
    line(
        "its fingerprint alone",
        per(hashed, 200),
        "/hash",
        format!(
            "{} encoded bytes hashed per ask; the join itself is bookkeeping",
            bytes.len(),
        ),
    );
    // The load-bearing property, measured rather than asserted: a reuse costs the *source*, not the decoded image.
    // An answer that re-hashed the canonical's pixels would pay ~64× more for the 512×512 asset than the 64×64 one.
    for size in [64u32, 512] {
        let src = png_at(size, 11);
        let (batch, (joined, held)) = best_with(3, || {
            let mut host = ResourceHost::new().with_loader(cfg.clone());
            let leader = host.register(ResourceKind::Image);
            let _ = host.submit_memory(leader, src.clone());
            while host.poll() == 0 {
                std::thread::sleep(Duration::from_micros(200));
            }
            let ids: Vec<_> = (0..n).map(|_| host.register(ResourceKind::Image)).collect();
            let start = Instant::now();
            let mut joined = 0usize;
            for id in &ids {
                if matches!(
                    host.submit_memory(*id, src.clone()).expect("asked"),
                    SubmitOutcome::Retained { .. }
                ) {
                    joined += 1;
                }
            }
            let elapsed = start.elapsed();
            host.poll();
            (elapsed, (joined, host.assets().used_bytes()))
        });
        assert_eq!(
            joined, n,
            "{size}×{size} content was shared, not re-decoded"
        );
        line(
            &format!("warm ask, {size}×{size} image"),
            per(batch, n as u64),
            "/ask",
            format!(
                "{:.0} KiB decoded, held once; {} encoded bytes hashed per ask",
                kib(held),
                src.len(),
            ),
        );
    }
    println!(
        "  {:<34} {:>8.1} x        a cold ask costs {:.1} µs of pool round trip and one decode; a warm one costs {:.1} µs and no decode",
        "reuse ratio",
        (cold.as_secs_f64() * n as f64) / warm.as_secs_f64(),
        cold.as_secs_f64() * 1e6,
        per(warm, n as u64) / 1e3,
    );
    println!(
        "  {:<34} {:>8.1} %        {} request(s) answered without decoding, {} that needed one",
        "cache hit rate",
        100.0 * stats.cache_hits as f64 / (stats.cache_hits + stats.cache_misses).max(1) as f64,
        stats.cache_hits,
        stats.cache_misses,
    );
    println!();
}

// ---- 4 / 5. lookup, references ----

fn lookup() {
    println!("--- lookup and reference counting ---");
    let n = 10_000usize;
    let mut host = ResourceHost::with_memory(
        MemoryBudget::UNBOUNDED,
        AssetBudget::UNBOUNDED,
        EvictionPolicy::LeastRecentlyUsed,
    );
    let ids: Vec<_> = (0..n).map(|_| host.register(ResourceKind::Image)).collect();
    for (i, id) in ids.iter().enumerate() {
        host.store_image(*id, image_at(8, i), None, 512)
            .expect("stored");
    }

    let passes = 4;
    let d = best(3, || {
        let t = Instant::now();
        let mut sum = 0u64;
        for _ in 0..passes {
            for id in &ids {
                // The read a frame actually performs: pixels, through the sharing indirection.
                sum += id.slot() as u64;
                std::hint::black_box(host.image(*id).map(|i| i.width).unwrap_or(0));
            }
        }
        assert_ne!(sum, 0);
        t.elapsed()
    });
    line(
        "image read",
        per(d, (n * passes) as u64),
        "/lookup",
        "one hash, no lock",
    );

    let stale = ids[0];
    host.unregister(stale).expect("retired");
    let d = best(3, || {
        let t = Instant::now();
        for _ in 0..(n * passes) as u64 {
            std::hint::black_box(host.state(stale));
        }
        t.elapsed()
    });
    line(
        "stale handle refused",
        per(d, (n * passes) as u64),
        "/lookup",
        format!(
            "counted as {} stale reference(s) in the snapshot",
            host.stats(DeviceStats::default()).stale_references,
        ),
    );

    let live: Vec<_> = host.handles();
    let d = best(3, || {
        let t = Instant::now();
        for id in &live {
            host.reference(*id).expect("live");
        }
        for id in &live {
            host.release(*id).expect("balanced");
        }
        t.elapsed()
    });
    line(
        "reference + release",
        per(d, (live.len() * 2) as u64),
        "/pair",
        format!(
            "{} resources, all back to zero: {}",
            live.len(),
            host.stats(DeviceStats::default()).unreferenced_resources == live.len(),
        ),
    );
    println!();
}

// ---- 6. asynchronous loading ----

/// Write `count` PNGs of `size` pixels to a private temp directory, returning their paths.
fn temp_assets(tag: &str, count: usize, size: u32) -> (std::path::PathBuf, Vec<String>) {
    let dir = std::env::temp_dir().join(format!("dvr-resource-bench-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let mut paths = Vec::with_capacity(count);
    for i in 0..count {
        let path = dir.join(format!("tile-{i:05}.png"));
        std::fs::write(&path, png_at(size, i)).expect("written");
        paths.push(path.to_string_lossy().into_owned());
    }
    (dir, paths)
}

fn async_loading() {
    println!(
        "--- asynchronous loading (bounded queue, {} file sources) ---",
        512
    );
    let (dir, paths) = temp_assets("load", 512, 48);
    let cfg = LoaderConfig {
        workers: 2,
        queue_capacity: 32,
        limits: AssetLimits::default(),
    };

    // Through the pipeline: submit under back-pressure, drain on the calling thread.
    let mut host = ResourceHost::new().with_loader(cfg.clone());
    let ids: Vec<_> = (0..paths.len())
        .map(|_| host.register(ResourceKind::Image))
        .collect();
    let submit = Instant::now();
    let mut scheduled = 0usize;
    let mut deferred = 0usize;
    for (id, path) in ids.iter().zip(&paths) {
        let mut outcome = host.submit_file(*id, path.clone());
        // The queue is bounded on purpose. A full queue is retryable, and retrying it *is* the back-pressure:
        // draining here is what a frame loop does with the time between frames.
        while let Err(e) = outcome.as_ref() {
            assert!(e.is_retryable(), "unexpected refusal: {e}");
            deferred += 1;
            host.poll();
            std::thread::sleep(Duration::from_micros(200));
            outcome = host.submit_file(*id, path.clone());
        }
        if matches!(
            outcome.expect("queued"),
            SubmitOutcome::Scheduled | SubmitOutcome::Waiting { .. }
        ) {
            scheduled += 1;
        }
    }
    let submit = submit.elapsed();
    let mut polls = 0usize;
    let drain_start = Instant::now();
    let drain = loop {
        polls += 1;
        let applied = host.poll();
        if applied > 0 {
            break drain_start.elapsed();
        }
        if host.outstanding() == 0 {
            break drain_start.elapsed();
        }
        std::thread::sleep(Duration::from_micros(200));
    };
    let mut waited = 0usize;
    while host.handles_in(ResourceState::Decoded).len() < ids.len() && waited < 4_000 {
        host.poll();
        polls += 1;
        std::thread::sleep(Duration::from_micros(500));
        waited += 1;
    }
    let loaded = host.handles_in(ResourceState::Decoded).len();
    let stats = host.stats(DeviceStats::default());
    println!(
        "  {:<34} {:>8.1} µs total  {} submitted ({} retries against a {}-deep queue), {} decoded, {} poll(s)",
        "512 files through 2 workers",
        submit.as_secs_f64() * 1e6,
        scheduled,
        deferred,
        cfg.queue_capacity,
        loaded,
        polls,
    );
    println!(
        "  {:<34} {:>8.1} µs /asset   first completion after the queue was full: the decode happened off-thread",
        "drain to first arrival",
        drain.as_secs_f64() * 1e6 / loaded.max(1) as f64,
    );
    println!(
        "  {:<34} {:>8.1} ns /poll    {} loads applied, {} failed, {} bytes retained",
        "poll() with nothing to do",
        per(
            best(3, || {
                let t = Instant::now();
                for _ in 0..2_000 {
                    host.poll();
                }
                t.elapsed()
            }),
            2_000,
        ),
        stats.loads_applied,
        stats.failed_loads,
        stats.retained_asset_bytes,
    );

    // The same bytes decoded on the thread that asked, as the control for "is the pool earning its keep".
    let mut scratch = ResourceHost::new();
    let control = best(1, || {
        let t = Instant::now();
        let mut done = 0usize;
        for (i, path) in paths.iter().enumerate() {
            let req = LoadRequest {
                id: scratch.register(ResourceKind::Image),
                kind: ResourceKind::Image,
                source: AssetSource::File(path.clone()),
            };
            let outcome = load_one(&req, &AssetLimits::default());
            if matches!(outcome, LoadOutcome::Loaded(_)) {
                done += 1;
                std::hint::black_box(i);
            }
        }
        assert_eq!(done, paths.len());
        t.elapsed()
    });
    println!(
        "  {:<34} {:>8.1} µs /asset   {} files read and decoded serially on this thread: the same work, no pool",
        "synchronous control",
        control.as_secs_f64() * 1e6 / paths.len() as f64,
        paths.len(),
    );

    // Cancellation, and shutdown while requests are in flight — both must be bounded and both must be measured.
    let mut busy = ResourceHost::new().with_loader(cfg);
    let pending: Vec<_> = (0..paths.len())
        .map(|_| busy.register(ResourceKind::Image))
        .collect();
    for (id, path) in pending.iter().zip(&paths) {
        let _ = busy.submit_file(*id, path.clone());
    }
    let cancelled = busy.cancel(pending[0]);
    let shutdown = Instant::now();
    busy.shutdown();
    let shutdown = shutdown.elapsed();
    println!(
        "  {:<34} {:>8.1} ms           {} request(s) outstanding, cancellation of one: {}, workers joined",
        "shutdown during loading",
        shutdown.as_secs_f64() * 1e3,
        busy.outstanding(),
        cancelled,
    );
    let _ = std::fs::remove_dir_all(&dir);
    println!();
}

// ---- 7. the upload queue's bookkeeping ----

fn upload_bookkeeping() {
    println!("--- upload queue (the state machine the renderer drives once per frame) ---");
    let n = 5_000usize;
    let size = 32u32;
    let gpu_each = u64::from(size) * u64::from(size) * 4;
    let mut host = ResourceHost::with_memory(
        MemoryBudget::UNBOUNDED,
        AssetBudget::UNBOUNDED,
        EvictionPolicy::LeastRecentlyUsed,
    );
    let ids: Vec<_> = (0..n).map(|_| host.register(ResourceKind::Image)).collect();
    for (i, id) in ids.iter().enumerate() {
        host.store_image(*id, image_at(size, i), None, 1_024)
            .expect("stored");
    }
    let d = best(3, || {
        let t = Instant::now();
        for (i, id) in ids.iter().enumerate() {
            host.begin_upload(*id).expect("claimable");
            host.finish_upload(*id, gpu_each).expect("chargeable");
            std::hint::black_box(i);
        }
        host.tick();
        t.elapsed()
    });
    let stats = host.stats(DeviceStats {
        gpu_resources: n,
        pending_uploads: 0,
        uploads: n as u64,
        releases: 0,
    });
    line(
        "Decoded → UploadPending → Ready",
        per(d, n as u64),
        "/upload",
        format!(
            "{} ready, {} bytes estimated on the device, {} ticket(s) still queued",
            stats.ready_resources, stats.estimated_gpu_bytes, stats.pending_uploads,
        ),
    );
    assert_eq!(stats.estimated_gpu_bytes, n as u64 * gpu_each);
    println!();
}

// ---- 8. eviction ----

/// A store of `n` distinct `size` images: each stored, a third of them touched (so "least recently used" has a
/// signal to read) and the clock ticked per insertion (so their ages differ). `with_origin` is the difference
/// between an eviction that costs a re-read and one that costs the asset.
fn filled(
    n: usize,
    size: u32,
    budget: MemoryBudget,
    policy: EvictionPolicy,
    with_origin: bool,
) -> (ResourceHost, Vec<ResourceHandle>) {
    let mut host = ResourceHost::with_memory(budget, AssetBudget::UNBOUNDED, policy);
    let ids: Vec<_> = (0..n).map(|_| host.register(ResourceKind::Image)).collect();
    for (i, id) in ids.iter().enumerate() {
        let origin = with_origin.then(|| AssetOrigin::path(format!("bench://evict-{i}.png")));
        host.store_image(*id, image_at(size, i), origin, 4_096)
            .expect("stored");
        if i % 3 == 0 {
            host.touch(*id).expect("live");
        }
        host.tick();
    }
    (host, ids)
}

fn eviction() {
    println!("--- eviction (a 4 MiB CPU ceiling against 8 MiB of reloadable images) ---");
    let size = 64u32;
    let each = u64::from(size) * u64::from(size) * 4;
    let n = (4 * MIB / each) as usize * 2;
    let ceiling = MemoryBudget {
        max_cpu_bytes: 4 * MIB,
        max_gpu_bytes: 64 * MIB,
        max_resource_bytes: 4 * MIB,
    };
    for policy in [
        EvictionPolicy::LeastRecentlyUsed,
        EvictionPolicy::SizeAware,
        EvictionPolicy::CostAware,
    ] {
        // Protect a sixth of them: a referenced resource must never be a victim.
        let guarded = n / 6;
        // Every repetition fills a fresh store. Only the first `evict_to_fit` after a breach has work to do —
        // re-timing it against a host that is already inside its budget would measure an early return.
        let mut sample: Option<(Duration, Duration, usize, u64, usize, u64)> = None;
        for _ in 0..3 {
            let (mut host, ids) = filled(n, size, ceiling, policy, true);
            for id in ids.iter().take(guarded) {
                host.reference(*id).expect("live");
            }
            let t = Instant::now();
            let proposal = host.plan();
            let plan_time = t.elapsed();
            assert_eq!(
                proposal.skipped.sole_copy, 0,
                "an asset with an origin is evictable, which is the point of recording one",
            );
            assert!(
                proposal
                    .victims
                    .iter()
                    .all(|v| !ids[..guarded].contains(&v.id)),
                "a referenced resource appeared in the plan's victim list",
            );
            let before = host.stats(DeviceStats::default()).cpu_bytes;
            let t = Instant::now();
            let applied = host.evict_to_fit();
            let evict_time = t.elapsed();
            let stats = host.stats(DeviceStats::default());
            let freed = before - stats.cpu_bytes;
            for id in ids.iter().take(guarded) {
                assert!(host.has_content(*id), "a referenced resource was evicted");
            }
            assert!(
                stats.cpu_bytes <= ceiling.max_cpu_bytes,
                "the budget is enforced, not advisory ({})",
                stats.cpu_bytes
            );
            assert_eq!(
                stats.evictions, applied as u64,
                "the applied count is the host's, not the plan's",
            );
            assert_eq!(
                stats.evicted_cpu_bytes, freed,
                "the bytes named were the bytes dropped"
            );
            let fastest = match &sample {
                None => true,
                Some((p, e, ..)) => plan_time + evict_time < *p + *e,
            };
            if fastest {
                sample = Some((
                    plan_time,
                    evict_time,
                    applied,
                    freed,
                    proposal.skipped.referenced,
                    stats.cpu_bytes / each,
                ));
            }
        }
        let (plan_time, evict_time, applied, freed, skipped, held) =
            sample.expect("three repetitions");
        println!(
            "  {:<12} plan {:>7.1} µs | evict {:>7.1} µs ({:>5.2} µs each) | {applied} evicted, {:.0} KiB freed, {skipped} guarded skipped, {held} of {n} images held",
            policy.name(),
            plan_time.as_secs_f64() * 1e6,
            evict_time.as_secs_f64() * 1e6,
            per(evict_time, applied as u64) / 1_000.0,
            kib(freed),
        );
    }
    // Two situations in which the only correct plan is to free nothing, and the engine has to report the budget it
    // could not meet instead of reporting success: everything still referenced, and nothing reloadable.
    for (label, with_origin, guarded) in [("all guarded", true, n), ("sole copies", false, 0)] {
        let floor = MemoryBudget {
            max_cpu_bytes: 0,
            ..ceiling
        };
        let (mut host, ids) = filled(
            n,
            size,
            floor,
            EvictionPolicy::LeastRecentlyUsed,
            with_origin,
        );
        for id in ids.iter().take(guarded) {
            host.reference(*id).expect("live");
        }
        let (plan, proposal) = best_with(3, || {
            let t = Instant::now();
            let plan = host.plan();
            (t.elapsed(), plan)
        });
        let freed = host.evict_to_fit();
        let stats = host.stats(DeviceStats::default());
        println!(
            "  {:<12} plan {:>7.1} µs | {freed} evicted, {:.0} KiB freed, {} referenced + {} sole-copy skipped, {:.0} KiB over budget",
            label,
            plan.as_secs_f64() * 1e6,
            kib(stats.evicted_cpu_bytes),
            proposal.skipped.referenced,
            proposal.skipped.sole_copy,
            kib(proposal.remaining_cpu),
        );
        assert!(
            proposal.victims.is_empty(),
            "{label}: nothing here may be taken"
        );
        assert_eq!(freed, 0, "{label}: a refusal must not be applied anyway");
        assert_eq!(
            stats.cpu_bytes,
            n as u64 * each,
            "{label}: every byte is still retained",
        );
        assert!(
            stats.unmet_budgets > 0,
            "{label}: an unmet budget is counted, not hidden",
        );
    }
    println!(
        "  a reference is a refusal and a sole copy is a refusal: the budget goes unmet loudly, with the reason."
    );
    println!();
}

// ---- 9. version invalidation ----

fn versions() {
    println!("--- version invalidation (the §16 question, asked once per frame) ---");
    for n in [1_000usize, 10_000] {
        let mut host = ResourceHost::with_memory(
            MemoryBudget::UNBOUNDED,
            AssetBudget::UNBOUNDED,
            EvictionPolicy::LeastRecentlyUsed,
        );
        let ids: Vec<_> = (0..n).map(|_| host.register(ResourceKind::Image)).collect();
        for (i, id) in ids.iter().enumerate() {
            host.store_image(*id, image_at(8, i), None, 256).expect("s");
        }
        let mut record = ResourceVersions::new();
        let cold = best(1, || {
            let t = Instant::now();
            let changed = record.sync(host.registry());
            assert_eq!(changed.len(), n, "first sight is a change for each");
            t.elapsed()
        });
        let warm = best(5, || {
            let t = Instant::now();
            let changed = record.sync(host.registry());
            assert!(changed.is_empty(), "nothing moved: {}", changed.len());
            t.elapsed()
        });
        let touched = n / 100;
        let mut rep = 0usize;
        let hot = best(5, || {
            // Each repetition edits to *fresh* content: a second store of the same bytes is a retention hit, not
            // an edit, and the version engine is right to stay silent about it.
            for (i, id) in ids.iter().take(touched).enumerate() {
                host.store_image(*id, image_at(8, n + rep * touched + i), None, 256)
                    .expect("edited");
            }
            rep += 1;
            let t = Instant::now();
            let changed = record.sync(host.registry());
            let d = t.elapsed();
            // The versions the store moved are exactly the versions the record reports.
            assert_eq!(
                changed.len(),
                touched,
                "one percent edited, one percent reported"
            );
            for (i, id) in ids.iter().take(touched).enumerate() {
                host.store_image(*id, image_at(8, n + (rep - 1) * touched + i), None, 256)
                    .expect("no-op");
            }
            assert!(
                record.sync(host.registry()).is_empty(),
                "the same bytes are not a change"
            );
            d
        });
        line(
            &format!("{n} resources, first sync"),
            per(cold, n as u64),
            "/resource",
            format!("{n} changes reported"),
        );
        line(
            &format!("{n} resources, unchanged"),
            per(warm, n as u64),
            "/resource",
            "zero changes: an idle frame pays this and nothing more",
        );
        line(
            &format!("{n} resources, {touched} edited"),
            per(hot, n as u64),
            "/resource",
            format!(
                "{touched} damaged, the other {} answered unchanged",
                n - touched
            ),
        );
    }
    println!();
}

// ---- 10. the accounting snapshot ----

fn accounting() {
    println!("--- accounting (a mixed store, reported without exposing it) ---");
    let mut host = ResourceHost::with_memory(
        MemoryBudget::default(),
        AssetBudget::default(),
        EvictionPolicy::LeastRecentlyUsed,
    )
    .with_loader(LoaderConfig::default());
    for i in 0..64 {
        let id = host.register(ResourceKind::Image);
        host.store_image(id, image(24, i as u8), None, 2_048)
            .expect("i");
        if i % 4 == 0 {
            host.reference(id).expect("live");
            host.begin_upload(id).expect("claim");
            host.finish_upload(id, 2_304).expect("charge");
        }
        if i % 7 == 0 {
            // A corrupt asset: refused, counted, and the store still works.
            let bad = host.register(ResourceKind::Image);
            let _ = host.submit_memory(bad, b"not an image".to_vec());
        }
        if i % 9 == 0 {
            let font = host.register(ResourceKind::Font);
            let _ = host.submit_memory(font, b"also not a font".to_vec());
        }
    }
    host.poll();
    let stats = host.stats(DeviceStats {
        gpu_resources: 16,
        pending_uploads: 2,
        uploads: 20,
        releases: 4,
    });
    println!("  {:<34} {}", "logical resources", stats.logical_resources);
    let by_state = format!(
        "{} decoded, {} ready, {} loading, {} failed, {} unregistered",
        stats.decoded_resources,
        stats.ready_resources,
        stats.loading_resources,
        stats.failed_resources,
        stats.unregistered_resources,
    );
    println!("  {:<34} {by_state}", "by state");
    println!(
        "  {:<34} {:.1} KiB retained of {:.0} KiB budget",
        "cpu bytes",
        kib(stats.cpu_bytes),
        kib(stats.budget_cpu_bytes)
    );
    println!(
        "  {:<34} {}",
        "estimated device bytes", stats.estimated_gpu_bytes
    );
    let dedup = format!(
        "{} group(s), {} hits, {} KiB saved, {} collision(s)",
        stats.deduplication_groups,
        stats.deduplication_hits,
        kib(stats.deduplication_saved_bytes),
        stats.hash_collisions,
    );
    println!("  {:<34} {dedup}", "deduplication");
    let loads = format!(
        "{} submitted, {} applied, {} failed, {} deferred decodes",
        stats.loads_submitted,
        stats.loads_applied,
        stats.failed_loads,
        host.counters().deferred_decodes,
    );
    println!("  {:<34} {loads}", "loads");
    let refusals = format!(
        "{} stale references, {} illegal transitions, {} unbalanced releases, {} version bumps",
        stats.stale_references,
        stats.illegal_transitions,
        stats.unbalanced_releases,
        stats.version_bumps,
    );
    println!("  {:<34} {refusals}", "refusals");
    let retained = host.assets().used_bytes();
    println!(
        "  {:<34} {:.1} KiB in {} asset(s)",
        "cpu asset store",
        kib(retained),
        host.assets().len()
    );
    println!();
    println!("{}", host.report(DeviceStats::default()).trim_end());
    println!();
}

fn main() {
    println!("DVR Milestone-6 resource engine benchmark (release build, CPU only)\n");
    println!(
        "environment: {} threads visible to this process, {} byte pointers\n",
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        std::mem::size_of::<usize>() * 8,
    );
    registration();
    retention();
    deduplication();
    repeated_requests();
    lookup();
    async_loading();
    upload_bookkeeping();
    eviction();
    versions();
    accounting();
    println!(
        "note: these are the engine's CPU costs. Texture creation, upload, reuse and release are a device's\n\
         business and are measured by `cargo run --release -p dvr-render --example resource_gpu_bench`."
    );
}
