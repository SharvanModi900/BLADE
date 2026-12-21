//! `resource_gpu_bench` — the device half of Milestone 6, measured on a real adapter with no window.
//!
//! ```text
//!   cargo run --release -p dvr-render --example resource_gpu_bench
//! ```
//!
//! The CPU half lives in `dvr-resource/examples/resource_bench.rs` and never touches a device; nothing here
//! re-times it. What is measured below is the work only a renderer can do — create a texture, move pixels into
//! it, hand the same texture to another resource, destroy it — and it is measured against this machine's actual
//! adapter. With no adapter that can build an offscreen target the program says so and exits, so a printed
//! number is always a measurement rather than an expectation.
//!
//! **Two clocks, on purpose.** A wgpu call returns when the work has been *submitted*, not when the device has
//! executed it, so one number would describe neither. Every line therefore reports the CPU span of the call and,
//! separately, the same span closed by a [`Renderer::wait_gpu`] drain: the difference is what the GPU was still
//! doing after the thread handed off. The two are never merged into one figure — that separation is what §20 asks
//! for, and it is why submission costs print in ns and drained costs print in µs. The drain is a queue
//! *completion*: this backend has no per-operation GPU timestamps, so the device column bounds the work rather
//! than timing one copy of it.
//!
//! Sections, in the order §20 asks for them:
//!
//! 1. **texture creation and GPU upload** — distinct images realized for the first time at three sizes, so both
//!    the per-texture and the per-byte cost are visible;
//! 2. **repeated texture reuse** — further resources asking for content that already exists, the frame after
//!    that, and the map a scene walk builds every frame;
//! 3. **the idle frame** — thousands of ready resources polled by a loop that has nothing to do;
//! 4. **the frame budget and the device ceiling** — what a limit costs, how long a deferred upload waits, and the
//!    fact that a ceiling is never exceeded;
//! 5. **GPU resource release** — unregistering, and the destroys that follow;
//! 6. **eviction and re-realization** — a GPU-only miss, then a miss that also loses the CPU pixels and has to
//!    re-read the file. The second is the number an eviction policy trades memory against.
//!
//! Every claim a line makes is checked against the store's own counters (`GpuSyncReport`, `GpuStats`,
//! `DeviceStats`) inside the rep that produced the timing, so a number cannot come from a run that did not do the
//! thing being measured.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use dvr_core::Color;
use dvr_render::{GpuBudget, GpuSyncReport, Renderer};
use dvr_resource::{
    AssetBudget, AssetLimits, DecodedImage, EvictionPolicy, LoaderConfig, MemoryBudget,
    ResourceHandle, ResourceHost, ResourceKind, ResourceState, encode_png,
};

const MIB: u64 = 1 << 20;

// ---- content ----

/// One of a batch of distinct images: the body is colored by `i` and the first pixel carries all 24 bits of it.
/// Same rule as the CPU benchmark — a batch that is only *nominally* distinct makes a creation run measure
/// deduplication instead, and every number below would be about the wrong thing.
fn pixels(size: u32, i: usize) -> Vec<u8> {
    let mut pixels = vec![(i >> 8) as u8; (size * size * 4) as usize];
    let marker = [i as u8, (i >> 8) as u8, (i >> 16) as u8, 0xff];
    pixels[..4].copy_from_slice(&marker);
    pixels
}

fn image_at(size: u32, i: usize) -> DecodedImage {
    DecodedImage::new(size, size, pixels(size, i)).expect("extent matches")
}

fn png_at(size: u32, i: usize) -> Vec<u8> {
    encode_png(size, size, pixels(size, i)).expect("encodable")
}

/// What the engine charges for one realized image: mip-0 bytes with rows padded up to wgpu's 256-byte copy
/// alignment. An *estimate* of texture memory, and the unit every budget line below is stated in.
fn estimate(size: u32) -> u64 {
    let row = (size as u64 * 4).div_ceil(256) * 256;
    row * size as u64
}

// ---- measurement plumbing ----

/// Best of `reps` runs of one whole batch: the floor is the figure that reproduces on a desktop machine.
fn best(reps: usize, mut run: impl FnMut() -> Duration) -> Duration {
    let mut out = Duration::MAX;
    for _ in 0..reps {
        out = out.min(run());
    }
    out
}

fn per(total: Duration, ops: u64) -> f64 {
    if ops == 0 {
        0.0
    } else {
        total.as_secs_f64() * 1e9 / ops as f64
    }
}

fn us(span: Duration) -> f64 {
    span.as_secs_f64() * 1e6
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / MIB as f64
}

/// A submission-side measurement, in CPU nanoseconds per operation.
fn cpu(what: &str, ns: f64, note: impl Into<String>) {
    println!("  {:<34} {:>9.1} ns cpu   {}", what, ns, note.into());
}

/// The same batch with its queue drained: the microseconds the thread spent inside `wait_gpu()` after the
/// submission clock had stopped, which is the device's execution a submission measurement cannot see. A *batch*
/// figure — the note divides it out per operation, because the `ns cpu` row above is already per operation.
fn gpu(what: &str, micros: f64, note: impl Into<String>) {
    println!("  {:<34} {:>9.1} µs gpu   {}", what, micros, note.into());
}

/// A plain fact, printed where a duration would imply a measurement that was not made.
fn note(what: &str, value: impl Into<String>, tail: impl Into<String>) {
    println!("  {:<34} {:>14}        {}", what, value.into(), tail.into());
}

/// A renderer for an offscreen target, or `None` with a printed reason.
fn headless() -> Option<Renderer> {
    match Renderer::new_headless((64, 64), Color::BLACK) {
        Ok(renderer) => Some(renderer),
        Err(e) => {
            println!("  no offscreen adapter: {e}");
            None
        }
    }
}

/// The bench measures whole batches, so the per-frame ceiling must not be the thing it measures. Each section
/// raises it explicitly and the budget section sets its own limits back down again: the store's default is
/// sixteen uploads a frame, which is the right policy for an application and the wrong one for a measurement.
fn batch(renderer: &mut Renderer) {
    renderer.set_gpu_budget(GpuBudget {
        uploads_per_frame: usize::MAX,
        max_device_bytes: u64::MAX,
    });
}

/// Register and synchronously retain `n` distinct `size` images.
///
/// Retention is the CPU benchmark's subject; here it is only the setup that puts content in front of a device.
fn store(host: &mut ResourceHost, size: u32, n: usize, offset: usize) -> Vec<ResourceHandle> {
    let mut ids = Vec::with_capacity(n);
    for i in 0..n {
        let id = host.register(ResourceKind::Image);
        host.store_image(id, image_at(size, i + offset), None, 0)
            .expect("retained");
        ids.push(id);
    }
    ids
}

/// Give the device back what a section took: unregister, destroy, drain. Untimed by design — the section that
/// times a release times its own — and checked, because a later section's "empty device" claim depends on it.
fn clear(renderer: &mut Renderer, host: &mut ResourceHost, ids: &[ResourceHandle]) {
    for id in ids {
        let _ = host.unregister(*id);
    }
    renderer.sync_resources(host);
    renderer.wait_gpu();
    let stats = renderer.resource_stats();
    assert_eq!(
        (
            stats.objects,
            stats.bytes_held,
            renderer.device_stats().gpu_resources
        ),
        (0, 0, 0),
        "a section left the device non-empty"
    );
}

// ---- environment ----

fn environment(renderer: &Renderer) {
    println!("--- environment ---");
    // `Renderer` keeps no adapter handle (a wgpu 24 device does not expose one), so the adapter is requested
    // again with the options the renderer itself uses. Same instance and same options means the same choice on a
    // multi-GPU machine; the limits printed under it come from the renderer's own device, which is what the
    // measurements below actually obey.
    let instance = wgpu::Instance::default();
    match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        compatible_surface: None,
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
    })) {
        Some(adapter) => {
            let info = adapter.get_info();
            println!(
                "  adapter   {:<40} {:?} / {:?}",
                info.name, info.backend, info.device_type
            );
            println!("  driver    {} {}", info.driver, info.driver_info);
            println!(
                "  ids       vendor {:#06x} device {:#06x}",
                info.vendor, info.device
            );
        }
        None => println!("  adapter   none reported for an offscreen request"),
    }
    let limits = renderer.device().limits();
    let (w, h) = renderer.target_size();
    println!(
        "  target    {w}x{h} {:?}, incremental {}",
        renderer.surface_format(),
        renderer.is_incremental()
    );
    println!(
        "  limits    {}x{} max texture, {} KiB max buffer",
        limits.max_texture_dimension_2d,
        limits.max_texture_dimension_2d,
        limits.max_buffer_size / 1024
    );
    println!(
        "  cpu       {} thread(s) visible to this process",
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    );
    println!();
}

// ---- 1. texture creation and upload ----

/// §20's first two GPU items, which one [`Renderer::sync_resources`] is: the texture is created and its pixels
/// written before the call returns, and the device performs the copy afterwards.
fn creation(renderer: &mut Renderer) {
    println!("--- texture creation and gpu upload (distinct content, queue drained per batch) ---");
    batch(renderer);
    for (size, n) in [(16u32, 2_000usize), (64, 1_000), (256, 256)] {
        let est = estimate(size);
        let mut fastest = Duration::MAX;
        let mut drained = Duration::MAX;
        let mut report = GpuSyncReport::default();
        for rep in 0..3 {
            let mut host = ResourceHost::unlimited();
            // Offset the content per rep: identical pixels across reps would be one texture and one measurement
            // of something else.
            let ids = store(&mut host, size, n, rep * n);
            let start = Instant::now();
            let sample = renderer.sync_resources(&mut host);
            let submit = start.elapsed();
            renderer.wait_gpu();
            let total = start.elapsed();
            if submit < fastest {
                fastest = submit;
                drained = total;
                report = sample;
            }
            clear(renderer, &mut host, &ids);
        }
        assert_eq!(
            (report.uploads, report.reuses, report.objects),
            (n, 0, n),
            "the sample being timed did not do the work being timed: {report:?}"
        );
        assert_eq!(report.bytes_held, est * n as u64, "one charge per texture");
        let device = drained.saturating_sub(fastest);
        cpu(
            &format!("{n} x {size}x{size} uploaded"),
            per(fastest, n as u64),
            format!(
                "{} MiB estimated, {:.0} KiB per texture",
                mib(report.bytes_held),
                est as f64 / 1024.0
            ),
        );
        gpu(
            "",
            us(device),
            format!(
                "{:.0} ns per texture waited; {:.1} µs wall for the batch, submission included",
                per(device, n as u64),
                us(drained)
            ),
        );
    }
    println!();
}

// ---- 2. repeated texture reuse ----

fn reuse(renderer: &mut Renderer) {
    println!("--- repeated texture reuse (the device cache answering a hit) ---");
    batch(renderer);
    let size = 48u32;
    let est = estimate(size);

    // Many resources, one content: one object, and every other resource's attach is free.
    let n = 4_000usize;
    let mut host = ResourceHost::unlimited();
    let ids: Vec<ResourceHandle> = (0..n)
        .map(|_| {
            let id = host.register(ResourceKind::Image);
            host.store_image(id, image_at(size, 7), None, 0)
                .expect("retained");
            id
        })
        .collect();
    let start = Instant::now();
    let first = renderer.sync_resources(&mut host);
    let cold = start.elapsed();
    renderer.wait_gpu();
    let cold_drained = start.elapsed();
    assert_eq!(
        (first.uploads, first.reuses, first.objects),
        (1, n - 1, 1),
        "one content is one texture however many asked for it: {first:?}"
    );
    assert_eq!(first.bytes_held, est, "one texture is charged once");
    cpu(
        &format!("{n} resources, 1 content"),
        per(cold, n as u64),
        format!(
            "1 upload + {} attaches, {:.2} KiB held",
            first.reuses,
            first.bytes_held as f64 / 1024.0
        ),
    );
    gpu(
        "",
        us(cold_drained.saturating_sub(cold)),
        format!(
            "{:.0} ns per resource waited; {:.1} µs wall for the batch, submission included",
            per(cold_drained.saturating_sub(cold), n as u64),
            us(cold_drained)
        ),
    );

    // The frame after: nothing moved, so the same call has to cost the poll and nothing else.
    let warm = best(200, || {
        let start = Instant::now();
        let report = renderer.sync_resources(&mut host);
        let elapsed = start.elapsed();
        assert!(
            report.is_idle() && report.offered == 0,
            "a quiet frame touched the device: {report:?}"
        );
        elapsed
    });
    cpu(
        "re-sync, nothing new",
        per(warm, 1),
        format!(
            "per frame with {n} ready resources, {:.0} ns each",
            per(warm, n as u64)
        ),
    );

    // The per-frame lookup a scene walk actually pays: every drawable resource to its texture.
    let map = best(200, || {
        let start = Instant::now();
        let images: HashMap<u64, _> = renderer.resource_images(&host);
        let elapsed = start.elapsed();
        assert_eq!(images.len(), n, "every resource resolved to a texture");
        let distinct: HashSet<_> = images.values().collect();
        assert_eq!(distinct.len(), 1, "and they all name the same one");
        elapsed
    });
    cpu(
        "resource → handle map",
        per(map, n as u64),
        format!("{n} lookups per frame"),
    );
    clear(renderer, &mut host, &ids);

    // The same shape with real variety, so the hit rate below is about sharing rather than about counting.
    let distinct = 2_000usize;
    let groups = 20usize;
    let mut host = ResourceHost::unlimited();
    let ids: Vec<ResourceHandle> = (0..distinct)
        .map(|i| {
            let id = host.register(ResourceKind::Image);
            host.store_image(id, image_at(size, i % groups), None, 0)
                .expect("retained");
            id
        })
        .collect();
    let start = Instant::now();
    let report = renderer.sync_resources(&mut host);
    let elapsed = start.elapsed();
    renderer.wait_gpu();
    assert_eq!((report.uploads, report.objects), (groups, groups));
    assert_eq!(report.bytes_held, est * groups as u64);
    let hits = report.reuses as f64 * 100.0 / (report.reuses + report.uploads) as f64;
    cpu(
        &format!("{distinct} resources, {groups} contents"),
        per(elapsed, distinct as u64),
        format!(
            "{} uploads + {} reuses = {:.1}% hit rate, {} textures",
            report.uploads, report.reuses, hits, report.objects
        ),
    );
    clear(renderer, &mut host, &ids);
    println!();
}

// ---- 3. the idle frame ----

/// The cost a frame loop pays for the resource engine when nothing has happened.
///
/// It is not zero, and the benchmark says so: an idle [`Renderer::sync_resources`] derives the upload queue by
/// scanning the arena and compares the resource versions it last saw, so the quiet frame costs a small constant
/// per *registered* resource — whether or not the frame draws it. That is the real trade a large store makes,
/// and it is why the two sizes below are measured against each other rather than one being quoted as "free".
fn idle_frame(renderer: &mut Renderer) {
    println!("--- the idle frame (thousands of ready resources, nothing new) ---");
    batch(renderer);
    let mut rates = Vec::new();
    for n in [1_000usize, 5_000] {
        let mut host = ResourceHost::unlimited();
        let ids = store(&mut host, 16, n, 100_000);
        let first = renderer.sync_resources(&mut host);
        renderer.wait_gpu();
        assert_eq!(first.objects, n);

        let sync = best(500, || {
            let start = Instant::now();
            let report = renderer.sync_resources(&mut host);
            let elapsed = start.elapsed();
            assert!(report.is_idle(), "{report:?}");
            elapsed
        });
        let rate = per(sync, n as u64);
        rates.push((n, rate));
        cpu(
            &format!("{n} ready resources"),
            per(sync, 1),
            format!("per idle frame: {rate:.0} ns per resource held"),
        );

        let mapped = best(500, || {
            let start = Instant::now();
            let images = renderer.resource_images(&host);
            let elapsed = start.elapsed();
            assert_eq!(images.len(), n);
            elapsed
        });
        cpu(
            &format!("{n} handle lookups"),
            per(mapped, n as u64),
            "per resource, including building the map a frame records from",
        );
        clear(renderer, &mut host, &ids);
    }
    let growth = rates[1].1 / rates[0].1;
    note(
        "idle cost scaling",
        format!("{growth:.2}x"),
        "for 5x the resources held",
    );
    println!(
        "           the idle scan is linear in what is *registered*, not in what changed: a store that keeps\n\
         5 000 resources while the frame draws 50 pays for 5 000 every frame. Unregister what is no longer drawn."
    );
    println!();
}

// ---- 4. the frame budget and the device ceiling ----

fn budget(renderer: &mut Renderer) {
    println!("--- gpu cache behaviour: a per-frame budget and a device ceiling ---");
    let size = 64u32;
    let est = estimate(size);
    let n = 200usize;

    // A frame budget bounds the submission cost of one frame. It is a wait rather than a failure: the content
    // stays intact, the resource stays `Decoded`, and a later frame finishes the job.
    let mut host = ResourceHost::unlimited();
    let ids = store(&mut host, size, n, 0);
    renderer.set_gpu_budget(GpuBudget {
        uploads_per_frame: 8,
        max_device_bytes: u64::MAX,
    });
    let start = Instant::now();
    let mut frames = 1usize;
    let mut report = renderer.sync_resources(&mut host);
    while report.deferred > 0 {
        report = renderer.sync_resources(&mut host);
        frames += 1;
        assert!(frames < 1_000, "a frame budget must converge: {report:?}");
    }
    let converged = start.elapsed();
    renderer.wait_gpu();
    assert_eq!(report.objects, n);
    assert_eq!(host.handles_in(ResourceState::Ready).len(), n);
    cpu(
        &format!("{n} uploads at 8/frame"),
        per(converged, frames as u64),
        format!(
            "{frames} frames to converge, {:.1} µs per throttled frame",
            us(converged) / frames as f64
        ),
    );
    note(
        "deferrals counted",
        format!("{}", renderer.resource_stats().deferred),
        "cumulative: the store reports every wait, not only the last frame's",
    );
    clear(renderer, &mut host, &ids);

    // A device ceiling is a different kind of no. Nothing converges while the estimate exceeds it, and the point
    // of the measurement is that the store never goes over it anyway.
    let mut host = ResourceHost::unlimited();
    let ids = store(&mut host, size, n, 0);
    let ceiling = 8 * est;
    renderer.set_gpu_budget(GpuBudget {
        uploads_per_frame: 16,
        max_device_bytes: ceiling,
    });
    let mut held = 0u64;
    let mut deferred = 0usize;
    for _ in 0..6 {
        let report = renderer.sync_resources(&mut host);
        held = report.bytes_held;
        deferred = report.deferred;
        assert!(
            held <= ceiling,
            "the ceiling was exceeded: {held} > {ceiling}"
        );
    }
    renderer.wait_gpu();
    let ready = host.handles_in(ResourceState::Ready).len();
    assert_eq!(ready, 8, "the ceiling admits exactly its own worth");
    note(
        &format!("ceiling {:.0} KiB", ceiling as f64 / 1024.0),
        format!("{:.1} KiB", held as f64 / 1024.0),
        format!(
            "held after 6 frames, {deferred} still deferred every frame: a ceiling is a refusal, retried not forgotten"
        ),
    );
    note(
        "resources drawable",
        format!("{ready}/{n}"),
        "the rest stay decoded, so they draw the moment room appears",
    );
    renderer.set_gpu_budget(GpuBudget {
        uploads_per_frame: usize::MAX,
        max_device_bytes: u64::MAX,
    });
    let report = renderer.sync_resources(&mut host);
    renderer.wait_gpu();
    assert_eq!(
        report.objects, n,
        "the same work succeeds once the ceiling lifts"
    );
    note(
        "after lifting it",
        format!("{}/{}", report.objects, n),
        "one sync realizes what six frames refused",
    );
    clear(renderer, &mut host, &ids);
    println!();
}

// ---- 5. GPU resource release ----

fn release(renderer: &mut Renderer) {
    println!("--- gpu resource release (unregister, then the destroys) ---");
    batch(renderer);
    for (size, n) in [(32u32, 2_000usize), (128, 512)] {
        let est = estimate(size);
        let mut host = ResourceHost::unlimited();
        let ids = store(&mut host, size, n, 0);
        let first = renderer.sync_resources(&mut host);
        renderer.wait_gpu();
        assert_eq!(first.objects, n);

        for id in &ids {
            let _ = host.unregister(*id);
        }
        let start = Instant::now();
        let report = renderer.sync_resources(&mut host);
        let submit = start.elapsed();
        renderer.wait_gpu();
        let total = start.elapsed();
        assert_eq!(
            (report.releases, report.objects, report.bytes_held),
            (n, 0, 0),
            "every texture a retired resource named is gone: {report:?}"
        );
        assert_eq!(renderer.device_stats().gpu_resources, 0);
        assert!(
            renderer.resource_stats().releases >= n as u64,
            "the cumulative release count must have moved"
        );
        cpu(
            &format!("{n} x {size}x{size} released"),
            per(submit, n as u64),
            format!(
                "{} destroyed, {:.1} MiB of estimate given back",
                report.releases,
                mib(est * n as u64)
            ),
        );
        gpu(
            "",
            us(total.saturating_sub(submit)),
            format!(
                "{:.0} ns per destroy waited; {:.1} µs wall for the batch, submission included",
                per(total.saturating_sub(submit), n as u64),
                us(total)
            ),
        );
    }
    println!();
}

// ---- 6. eviction and re-realization ----

/// Two misses, kept apart on purpose. A GPU-only miss still has the pixels, so it costs a texture. A miss that
/// also loses them costs a read, a decode *and* a texture — and the second is what an eviction policy is really
/// trading memory against.
fn eviction(renderer: &mut Renderer) {
    println!("--- eviction and re-realization (a gpu miss, then a full miss) ---");
    let size = 96u32;
    let est = estimate(size);
    let n = 64usize;

    // (a) The GPU-only miss. Content with no origin cannot be re-read, so the host keeps its pixels and gives up
    // only the realization — and the renderer, told to upload nothing this frame, shows the drop on its own.
    batch(renderer);
    let mut host = ResourceHost::unlimited();
    let ids = store(&mut host, size, n, 0);
    renderer.sync_resources(&mut host);
    renderer.wait_gpu();
    let before = renderer.image_of_resource(ids[0].pack()).expect("realized");

    renderer.set_gpu_budget(GpuBudget {
        uploads_per_frame: 0,
        max_device_bytes: u64::MAX,
    });
    let start = Instant::now();
    for id in &ids {
        host.invalidate(*id);
    }
    let report = renderer.sync_resources(&mut host);
    let dropped = start.elapsed();
    renderer.wait_gpu();
    assert_eq!(
        (report.releases, report.uploads, report.objects),
        (n, 0, 0),
        "invalidation took the objects and made none: {report:?}"
    );
    assert_eq!(
        report.deferred, n,
        "the tickets are waiting for a frame with room"
    );
    assert!(
        ids.iter().all(|id| host.has_content(*id)),
        "the pixels stayed: this is a device-side eviction, not a loss of the asset"
    );
    assert_eq!(
        host.counters().retention_refusals as usize,
        n,
        "and the refusal to drop a sole copy is reported rather than hidden"
    );
    cpu(
        &format!("{n} realizations dropped"),
        per(dropped, n as u64),
        "invalidate + destroy, content still resident",
    );

    batch(renderer);
    let start = Instant::now();
    let report = renderer.sync_resources(&mut host);
    let remake = start.elapsed();
    renderer.wait_gpu();
    assert_eq!((report.uploads, report.objects), (n, n));
    assert_ne!(
        renderer.image_of_resource(ids[0].pack()),
        Some(before),
        "the rebuilt image is a new object, not the old one revived"
    );
    cpu(
        &format!("{n} textures re-made"),
        per(remake, n as u64),
        format!("from retained pixels, {est} bytes of estimate each"),
    );
    let gpu_only = per(remake, n as u64);
    clear(renderer, &mut host, &ids);

    // (b) The full miss, through the real pipeline: files on disk, worker threads, an explicit invalidation that
    // is allowed to take the pixels because an origin can put them back.
    let dir = temp_assets(n, size);
    let paths: Vec<String> = (0..n)
        .map(|i| {
            dir.join(format!("tile-{i:04}.png"))
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let mut host = ResourceHost::with_memory(
        MemoryBudget::UNBOUNDED,
        AssetBudget::UNBOUNDED,
        EvictionPolicy::LeastRecentlyUsed,
    )
    .with_loader(LoaderConfig {
        workers: 2,
        queue_capacity: 16,
        limits: AssetLimits::default(),
    });
    batch(renderer);
    let ids: Vec<ResourceHandle> = paths
        .iter()
        .map(|_| host.register(ResourceKind::Image))
        .collect();
    let started = Instant::now();
    let (retried, polls) = submit_all(&mut host, &ids, &paths);
    let loaded = started.elapsed();
    let start = Instant::now();
    let report = renderer.sync_resources(&mut host);
    let upload = start.elapsed();
    renderer.wait_gpu();
    assert_eq!((report.uploads, report.objects), (n, n));
    cpu(
        &format!("{n} pngs loaded"),
        per(loaded, n as u64),
        format!(
            "read + decode off-thread, {polls} poll(s), {retried} retry(ies) against a 16-deep queue"
        ),
    );
    cpu(
        &format!("{n} of them uploaded"),
        per(upload, n as u64),
        format!("{:.1} MiB held", mib(report.bytes_held)),
    );

    let start = Instant::now();
    for id in &ids {
        host.invalidate(*id);
    }
    let report = renderer.sync_resources(&mut host);
    let dropped = start.elapsed();
    renderer.wait_gpu();
    assert_eq!(
        (report.releases, report.objects),
        (n, 0),
        "a reloadable resource loses both copies: {report:?}"
    );
    cpu(
        &format!("{n} evicted outright"),
        per(dropped, n as u64),
        format!(
            "cpu + device released, {} still holding content",
            ids.iter().filter(|id| host.has_content(**id)).count()
        ),
    );

    // The way back is `reconcile`, and one call is not necessarily all of it: a reload that does not fit the
    // bounded queue leaves the resource retryable rather than half-moved, so a frame loop calls reconcile on
    // every frame until the store is whole again. Timed as the loop it actually is.
    let start = Instant::now();
    let mut reloads = 0usize;
    let mut passes = 0usize;
    let mut polled = 0usize;
    while ready(&host) < n && passes < n {
        passes += 1;
        reloads += host.reconcile();
        polled += drain(&mut host, n);
    }
    let report = renderer.sync_resources(&mut host);
    let miss = start.elapsed();
    renderer.wait_gpu();
    assert_eq!(
        ready(&host),
        n,
        "every evicted file came back before the texture was remade"
    );
    assert_eq!((report.uploads, report.objects), (n, n));
    cpu(
        &format!("{n} full misses"),
        per(miss, n as u64),
        format!(
            "{reloads} reload(s) over {passes} reconcile pass(es), {polled} poll(s), texture included"
        ),
    );
    let ratio = per(miss, n as u64) / gpu_only;
    note(
        "full miss / gpu-only miss",
        format!("{ratio:.1}x"),
        "the pixels, not the object, are what an eviction costs",
    );

    let stats = host.stats(renderer.device_stats());
    assert_eq!(stats.estimated_gpu_bytes, report.bytes_held);
    note(
        "store accounting",
        format!("{:.1} MiB", mib(stats.cpu_bytes)),
        format!(
            "{} resources, {} textures, {} KiB estimated on the device",
            stats.logical_resources,
            stats.gpu_resource_count,
            stats.estimated_gpu_bytes / 1024
        ),
    );
    // §16 in one line: everything the engine moved above is *recorded* by the renderer and still owed to a frame.
    // Nothing here drew a frame, so the count is exact; the fold that pays it is verified by
    // `tests/resource_damage.rs` and demonstrated by `first_window`'s `resource_demo`.
    let damage = renderer.resource_damage();
    note(
        "pending §16 damage",
        format!("{} + {}", damage.resources, damage.faces),
        format!(
            "resources and faces owed, stale batches {}; every sync above was counted and none was paid for",
            damage.stale_batches
        ),
    );
    renderer.reset_node_batches();
    assert!(
        renderer.resource_damage().is_clean(),
        "a renderer with nothing cached owes no damage: the next frame repaints and pays in pixels"
    );
    note(
        "after reset_node_batches",
        "clean",
        "the other way the debt closes — a frame recorded from scratch needs no fold",
    );
    clear(renderer, &mut host, &ids);
    let _ = std::fs::remove_dir_all(&dir);
    println!();
}

/// Poll until `n` resources are drawable, and report how many polls it took. A stalled pipeline is a failure, not
/// a slow sample: the loop bounds itself and the caller's assertion then says what is actually true.
fn drain(host: &mut ResourceHost, n: usize) -> usize {
    let mut polls = 0usize;
    let deadline = Instant::now() + Duration::from_secs(30);
    while ready(host) < n {
        polls += 1;
        host.poll();
        if host.outstanding() == 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "loading stalled at {polls} polls"
        );
        std::thread::sleep(Duration::from_micros(200));
    }
    polls.max(1)
}

/// Ask for every file, against a queue that is deliberately shallow.
///
/// A full queue is a retryable refusal rather than a failure, and draining while retrying is exactly what a frame
/// loop does with the time between frames — so the bench does that instead of asking for a queue wide enough to
/// never notice. Returns the retry count and the poll count.
fn submit_all(host: &mut ResourceHost, ids: &[ResourceHandle], paths: &[String]) -> (usize, usize) {
    let mut retried = 0usize;
    let mut polls = 0usize;
    let mut open: Vec<usize> = (0..ids.len()).collect();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !open.is_empty() {
        let before = open.len();
        for i in std::mem::take(&mut open) {
            match host.submit_file(ids[i], paths[i].clone()) {
                Ok(_) => {}
                Err(e) => {
                    assert!(e.is_retryable(), "unexpected refusal: {e}");
                    retried += 1;
                    open.push(i);
                }
            }
        }
        polls += 1;
        host.poll();
        if open.len() == before {
            std::thread::sleep(Duration::from_micros(200));
        }
        assert!(Instant::now() < deadline, "submission never drained");
    }
    polls += drain(host, ids.len());
    (retried, polls)
}

/// Resources whose content the CPU store can hand to a device this frame.
fn ready(host: &ResourceHost) -> usize {
    host.handles_in(ResourceState::Decoded).len() + host.handles_in(ResourceState::Ready).len()
}

fn temp_assets(count: usize, size: u32) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dvr-resource-gpu-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    for i in 0..count {
        std::fs::write(dir.join(format!("tile-{i:04}.png")), png_at(size, i)).expect("written");
    }
    dir
}

fn main() {
    println!("DVR Milestone-6 resource engine benchmark — GPU half (release build)\n");
    let Some(mut renderer) = headless() else {
        println!("\nno adapter can build an offscreen target — nothing was measured");
        return;
    };
    environment(&renderer);
    creation(&mut renderer);
    reuse(&mut renderer);
    idle_frame(&mut renderer);
    budget(&mut renderer);
    release(&mut renderer);
    eviction(&mut renderer);
    println!(
        "note: a desktop GPU's timings vary by tens of percent between rows. The counters each line reports are\n\
         exact and were asserted, so a number here means the work it names happened; how long it took is the\n\
         approximate part."
    );
}
