//! Incremental rendering benchmark — full repaint vs damage-driven partial repaint, on the GPU, headless.
//!
//! ```text
//!   cargo run --release -p dvr-render --example incremental_bench
//! ```
//!
//! It needs no window: every measurement runs against an offscreen target ([`Renderer::new_headless`]) and is
//! read back for verification. Without a usable adapter the program says so and exits rather than printing
//! numbers it did not produce.
//!
//! Three ways of drawing one frame are timed on identical content, and all three are real GPU frames — the
//! reported plan kind comes from what the compositor says it executed, and the identity line compares the
//! patched target against a full redraw texel for texel:
//!
//! * **incremental** — diff → damage → cache → schedule → patch the damaged regions only;
//! * **forced full** — the same pipeline with the damage threshold at zero, so the scheduler must repaint the
//!   whole target (while still reusing cached per-node geometry);
//! * **cold full** — the pre-Milestone-5 shape of a frame: every node re-projected, re-tessellated and drawn.
//!
//! Each frame is timed twice: the CPU span (plan + tessellate + encode + submit) and the same span plus a
//! [`Renderer::wait_gpu`] drain. The difference is the work the GPU was still doing after the CPU handed off, so
//! scheduling cost and rendering cost stay visible separately instead of collapsing into one number. Draining
//! every queue each frame measures a frame that must complete *now*, not pipelined throughput — the conservative
//! choice, and the one that matters for input latency.

use std::collections::HashMap;
use std::hint::black_box;
use std::time::{Duration, Instant};

use dvr_core::{Color, Corners, Size, Vec2};
use dvr_render::{
    CumulativeStats, GpuWork, ImageHandle, IncrementalConfig, IncrementalPipeline, MergeConfig,
    RenderStats, Renderer, SchedulerConfig,
};
use dvr_scene::{NodeId, NodeKind, ResourceId, Scene, VisualState};

const VIEWPORT: (u32, u32) = (1280, 720);
/// One tile is moved per frame — the workload incremental rendering exists for.
const MOVED: usize = 1;

const BG: Color = Color::rgb8(24, 26, 32);
/// A translucent tile: where tiles overlap, a patched region has to re-blend the layers under it.
const GLASS: Color = Color::rgba(1.0, 1.0, 1.0, 0.35);
const TILE: [Color; 4] = [
    Color::rgb8(60, 110, 220),
    Color::rgb8(220, 120, 60),
    Color::rgb8(90, 180, 120),
    Color::rgb8(180, 90, 190),
];

fn state(x: f32, y: f32, w: f32, h: f32) -> VisualState {
    VisualState::at(Vec2::new(x, y), Size::new(w, h))
}

fn no_images() -> HashMap<ResourceId, ImageHandle> {
    HashMap::new()
}

/// Pipeline settings under test: a real merge configuration and a generous region budget so partial plans are
/// possible. Only the scheduler's damage threshold varies between rigs.
fn config(full_redraw_fraction: f32) -> IncrementalConfig {
    IncrementalConfig {
        merge: MergeConfig {
            gap: 4,
            blowup: 1.6,
            max_regions: 32,
        },
        scheduler: SchedulerConfig {
            full_redraw_fraction,
            max_regions: 32,
        },
        scale: 1.0,
        cache_budget: 8 * 1024 * 1024,
    }
}

// ---- scene construction ----

/// A grid of `n` tiles filling the viewport under a full-bleed background, with rounded corners and
/// translucency mixed in so a patch replays the same pipelines a full frame does. Returns the scene and the
/// tiles (not the background) in draw order, with the cell origin each one started at.
struct Tiles {
    ids: Vec<NodeId>,
    origins: Vec<(f32, f32)>,
}

fn build_scene(n: usize) -> (Scene, Tiles) {
    let mut scene = Scene::new();
    let root = scene.root();
    let (w, h) = (VIEWPORT.0 as f32, VIEWPORT.1 as f32);
    scene
        .update_size(root, Size::new(w, h))
        .expect("root resizes");
    scene
        .add(NodeKind::Rectangle { color: BG }, state(0.0, 0.0, w, h))
        .expect("background");

    let cols = ((n as f32).sqrt().ceil() as u32).max(1);
    let rows = ((n as f32 / cols as f32).ceil() as u32).max(1);
    let cw = w / cols as f32;
    let ch = h / rows as f32;
    let radius = (cw.min(ch) * 0.2).max(1.0);
    let mut ids = Vec::with_capacity(n);
    let mut origins = Vec::with_capacity(n);
    for i in 0..n {
        let x = (i as u32 % cols) as f32 * cw;
        let y = (i as u32 / cols) as f32 * ch;
        let color = if i % 11 == 5 { GLASS } else { TILE[i % 4] };
        // Tiles are inset from their cell so neighbours do not overlap: damage from moving one stays local.
        let placed = state(x, y, cw * 0.85, ch * 0.85);
        let id = if i % 7 == 3 {
            scene
                .add(
                    NodeKind::RoundedRectangle {
                        color,
                        corners: Corners::uniform(radius),
                    },
                    placed,
                )
                .expect("tile")
        } else {
            scene
                .add(NodeKind::Rectangle { color }, placed)
                .expect("tile")
        };
        ids.push(id);
        origins.push((x, y));
    }
    (scene, Tiles { ids, origins })
}

/// Shift `moved` tiles within their own cells, as an animation would: the damage stays roughly the size of the
/// tiles touched, which is what the threshold sweep needs to vary cleanly. The offset comes from a proper hash
/// finalizer over `(tile, frame)` — an offset that only depended on the tile would hand a revisited tile its
/// previous position back, and the frame would silently measure *no* damage. A no-op frame is not what is under
/// test here, so the sweep's rig keeps a monotonic frame counter as well.
fn jitter(scene: &mut Scene, tiles: &Tiles, tick: usize, moved: usize) {
    let len = tiles.ids.len();
    if len == 0 {
        return;
    }
    for k in 0..moved.min(len) {
        let i = (tick * moved + k) % len;
        let mut h = (i as u64) ^ (tick as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        h ^= h >> 33;
        h = h.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
        h ^= h >> 29;
        let dx = (h % 9) as f32;
        let dy = ((h >> 16) % 7) as f32;
        let (x, y) = tiles.origins[i];
        let _ = scene.update_position(tiles.ids[i], Vec2::new(x + dx, y + dy));
    }
}

// ---- measurement plumbing ----

/// What one timed frame did.
struct Sample {
    work: GpuWork,
    fell_back: bool,
    regions: usize,
    nodes_redrawn: usize,
    /// Damage the analysis found, as a fraction of the target — the quantity the threshold compares against.
    damage_ratio: f32,
    /// CPU span: plan, tessellate, encode, submit.
    cpu: Duration,
    /// Same span plus the GPU drain: what a caller waiting on this frame would see.
    total: Duration,
}

impl Sample {
    fn gpu_tail(&self) -> Duration {
        self.total.saturating_sub(self.cpu)
    }
}

/// The samples for one configuration, reduced to the numbers worth printing.
struct Run {
    samples: Vec<Sample>,
}

impl Run {
    fn partials(&self) -> usize {
        self.samples
            .iter()
            .filter(|s| matches!(s.work, GpuWork::Partial { .. }))
            .count()
    }
    fn fulls(&self) -> usize {
        self.samples
            .iter()
            .filter(|s| s.work == GpuWork::Full)
            .count()
    }
    fn fell_back(&self) -> usize {
        self.samples.iter().filter(|s| s.fell_back).count()
    }
    fn med_cpu(&self) -> Duration {
        median(self.samples.iter().map(|s| s.cpu).collect())
    }
    fn med_total(&self) -> Duration {
        median(self.samples.iter().map(|s| s.total).collect())
    }
    fn med_gpu(&self) -> Duration {
        median(self.samples.iter().map(|s| s.gpu_tail()).collect())
    }
    fn med_regions(&self) -> f64 {
        median_f(self.samples.iter().map(|s| s.regions as f64).collect())
    }
    fn med_redrawn(&self) -> f64 {
        median_f(
            self.samples
                .iter()
                .map(|s| s.nodes_redrawn as f64)
                .collect(),
        )
    }
    fn med_cover(&self) -> f64 {
        median_f(self.samples.iter().map(|s| s.damage_ratio as f64).collect())
    }
    /// Frames the GPU drew nothing on, because the edit turned out to damage nothing.
    fn noops(&self) -> usize {
        self.samples
            .iter()
            .filter(|s| s.work == GpuWork::NoOp)
            .count()
    }
    fn cell(&self) -> String {
        format!(
            "{:.0}/{:.0} µs p{}/f{}/n{} c{:.1}%",
            us(self.med_cpu()),
            us(self.med_total()),
            self.partials(),
            self.fulls(),
            self.noops(),
            self.med_cover() * 100.0,
        )
    }
}

fn median(mut xs: Vec<Duration>) -> Duration {
    xs.sort_unstable();
    let n = xs.len();
    if n == 0 { Duration::ZERO } else { xs[n / 2] }
}

/// Median of floats, for counts (`usize`/`f64`) where a half-drawn node is a legitimate middle value.
fn median_f(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if xs.is_empty() { 0.0 } else { xs[xs.len() / 2] }
}

fn us(d: Duration) -> f64 {
    d.as_secs_f64() * 1e6
}

fn speedup(slow: Duration, fast: Duration) -> String {
    if fast.is_zero() {
        "n/a".into()
    } else {
        format!("{:.2}x", slow.as_secs_f64() / fast.as_secs_f64())
    }
}

/// One renderer, the pipeline driving it, and the scene being mutated: a self-contained measurement context.
struct Rig {
    renderer: Renderer,
    pipe: IncrementalPipeline,
    scene: Scene,
    tiles: Tiles,
    /// Monotonic across every measurement on this rig, so no two frames repeat an edit and a cell of the
    /// sweep can never be quietly measuring a clean frame.
    tick: usize,
}

impl Rig {
    /// Build a rig with incremental rendering switched on and paint its baseline (always a full frame).
    /// `None` when the machine cannot produce an offscreen target.
    fn new(n: usize, cfg: IncrementalConfig) -> Option<Rig> {
        let mut renderer = Renderer::new_headless(VIEWPORT, BG).ok()?;
        renderer.set_incremental(true);
        let mut pipe = IncrementalPipeline::new(cfg);
        let (scene, tiles) = build_scene(n);
        let snap = scene.snapshot();
        pipe.render(&mut renderer, &snap, &no_images()).ok()?;
        Some(Rig {
            renderer,
            pipe,
            scene,
            tiles,
            tick: 0,
        })
    }

    /// Nudge `moved` tiles inside their cells, then render one timed frame. `cold` throws away the cache and
    /// the diff baseline first, which is what a frame costs when nothing at all may be reused.
    fn frame(&mut self, moved: usize, cold: bool) -> Sample {
        jitter(&mut self.scene, &self.tiles, self.tick, moved);
        self.tick += 1;
        let snap = self.scene.snapshot();
        if cold {
            self.pipe.invalidate(&mut self.renderer);
        }
        let start = Instant::now();
        let outcome = self
            .pipe
            .render(&mut self.renderer, &snap, &no_images())
            .expect("frame renders");
        let cpu = start.elapsed();
        self.renderer.wait_gpu();
        let total = start.elapsed();
        Sample {
            work: outcome.report.work,
            fell_back: outcome.report.fell_back,
            regions: outcome.plan.regions.len(),
            nodes_redrawn: outcome.stats.nodes_redrawn,
            damage_ratio: outcome.stats.damage_ratio,
            cpu,
            total,
        }
    }
}

fn measure(rig: &mut Rig, reps: usize, moved: usize, cold: bool) -> Run {
    Run {
        samples: (0..reps).map(|_| rig.frame(moved, cold)).collect(),
    }
}

fn row(label: &str, run: &Run, extra: &str) {
    println!(
        "  {:<26} cpu {:>8.1} µs | gpu tail {:>8.1} µs | frame {:>8.1} µs |{}",
        label,
        us(run.med_cpu()),
        us(run.med_gpu()),
        us(run.med_total()),
        extra
    );
}

// ---- per-size benchmark ----

fn bench(n: usize, reps: usize) {
    let Some(mut inc) = Rig::new(n, config(0.5)) else {
        println!("--- {n} nodes: skipped (no offscreen adapter)\n");
        return;
    };
    let mut forced = Rig::new(n, config(0.0)).expect("adapter worked once, so it works again");
    let mut cold = Rig::new(n, config(0.5)).expect("adapter worked once, so it works again");

    let inc_run = measure(&mut inc, reps, MOVED, false);
    let forced_run = measure(&mut forced, reps, MOVED, false);
    let cold_run = measure(&mut cold, reps, MOVED, true);

    // Planning cost alone, with no renderer involved: the same diff → damage → decide chain, advancing its own
    // baseline so each frame is measured against the previous one rather than a stale scene.
    let (mut cscene, ctiles) = build_scene(n);
    let mut cpu_pipe = IncrementalPipeline::new(config(0.5));
    let mut plan_times: Vec<Duration> = Vec::with_capacity(reps);
    let mut partial_plans = 0usize;
    let mut last: Option<RenderStats> = None;
    cpu_pipe.set_baseline(cscene.snapshot());
    for t in 0..reps {
        jitter(&mut cscene, &ctiles, t, MOVED);
        let snap = cscene.snapshot();
        let start = Instant::now();
        let (change, plan, measured) = cpu_pipe.decide(&snap, VIEWPORT, true);
        plan_times.push(start.elapsed());
        cpu_pipe.set_baseline(snap);
        if plan.is_partial() {
            partial_plans += 1;
        }
        black_box((change.damage.raw_count(), plan.regions.len()));
        last = Some(measured);
    }
    let plan_only = median(plan_times);

    // The measured frames must also be *correct*: compare the patched target against a full repaint of the
    // same content by a renderer that never saw any earlier frame.
    let patched = inc.renderer.read_target_pixels().expect("read patched");
    let mut reference = Renderer::new_headless(VIEWPORT, BG).expect("offscreen reference");
    reference.set_incremental(true);
    let mut ref_pipe = IncrementalPipeline::new(config(0.5));
    let final_snap = inc.scene.snapshot();
    ref_pipe
        .render(&mut reference, &final_snap, &no_images())
        .expect("reference frame");
    reference.wait_gpu();
    let full = reference.read_target_pixels().expect("read reference");
    let differing = patched.differing_texels(&full);

    let totals: CumulativeStats = inc.pipe.totals();
    let cache = inc.pipe.cache_stats();
    let last = last.expect("planning ran");

    println!(
        "--- {n} nodes ({}x{} offscreen, {MOVED} tile moved per frame) ---",
        VIEWPORT.0, VIEWPORT.1
    );
    println!(
        "  {:<26} {:>8.1} µs | partial {partial_plans}/{reps} | damage {:.2}% of target, {:.0} nodes redrawn",
        "planning only (no draw)",
        us(plan_only),
        last.damage_ratio * 100.0,
        last.nodes_redrawn,
    );
    row(
        "incremental frame",
        &inc_run,
        &format!(
            " partial {}/{} , full {}, {} regions, {:.0} nodes redrawn",
            inc_run.partials(),
            reps,
            inc_run.fulls(),
            inc_run.med_regions(),
            inc_run.med_redrawn(),
        ),
    );
    row(
        "forced full frame",
        &forced_run,
        &format!(
            " full {}/{}, {:.0} nodes drawn per frame",
            forced_run.fulls(),
            reps,
            forced_run.med_redrawn(),
        ),
    );
    row("cold full frame", &cold_run, "");
    println!(
        "  vs forced full             {:>7} cpu | {:>7} gpu-inclusive",
        speedup(forced_run.med_cpu(), inc_run.med_cpu()),
        speedup(forced_run.med_total(), inc_run.med_total()),
    );
    println!(
        "  vs cold full               {:>7} cpu | {:>7} gpu-inclusive",
        speedup(cold_run.med_cpu(), inc_run.med_cpu()),
        speedup(cold_run.med_total(), inc_run.med_total()),
    );
    println!(
        "  planning cache             {} entries, {:.0} KiB of {} KiB budget, hits {}/misses {}/evictions {}",
        cache.entries,
        cache.bytes_held as f64 / 1024.0,
        config(0.5).cache_budget / 1024,
        cache.hits,
        cache.misses,
        cache.evictions,
    );
    println!(
        "  run totals                 frames {}, node reuse {:.1}%, target invalidations {}",
        totals.frames,
        totals.reuse_ratio() * 100.0,
        inc.pipe.fallbacks(),
    );
    println!(
        "  pixel identity vs repaint  {differing} differing texels of {}",
        patched.data.len() / 4
    );
    if inc_run.fell_back() > 0 {
        println!(
            "  note: {} frames planned partial but had no reusable pixels",
            inc_run.fell_back()
        );
    }
    println!();
}

// ---- damage threshold sweep ----

/// Sweep the scheduler's `full_redraw_fraction` against growing damage. There is no single best threshold: the
/// crossover depends on scene size, damage area and how much of a frame is CPU planning versus GPU drawing, so
/// it is measured here rather than assumed. Each cell is `cpu µs / frame µs` (the frame figure includes the
/// queue drain), then how many of the reps the GPU executed partially (`p`), in full (`f`) or not at all (`n`),
/// and the median damage coverage `c` the analysis measured — the value the threshold is compared against.
/// A cell whose `p`/`f` split flips as the threshold moves is the point of the table; a cell that never flips
/// means the threshold is not the thing deciding there.
fn sweep() {
    let n = 1_000;
    let Some(mut rig) = Rig::new(n, config(0.5)) else {
        println!("damage threshold sweep: skipped (no offscreen adapter)\n");
        return;
    };
    let reps = 12;
    // Damage grows from one tile to nearly half the scene, so the thresholds below actually disagree with each
    // other: coverage here runs from a fraction of a percent up to tens of percent of the target.
    let thresholds = [0.02f32, 0.05, 0.15, 0.35, 0.6];
    let damages = [4usize, 32, 128, 400];
    const CELL: usize = 34;

    println!("--- damage threshold sweep ({n} nodes, {reps} frames per cell) ---");
    print!("  {:<10}", "threshold");
    for &d in &damages {
        print!(
            "{:<CELL$}",
            format!(
                "{d} tiles moved ({:.1}% of nodes)",
                d as f64 * 100.0 / n as f64
            ),
            CELL = CELL
        );
    }
    println!();
    for &th in &thresholds {
        rig.pipe.set_scheduler(SchedulerConfig {
            full_redraw_fraction: th,
            max_regions: 32,
        });
        print!("  {:<10}", format!("{th:.2}"));
        for &d in &damages {
            let run = measure(&mut rig, reps, d, false);
            print!("{:<CELL$}", run.cell(), CELL = CELL);
        }
        println!();
    }
    println!(
        "  cells read cpu µs / frame µs, then the {reps} reps split into partial (p) / full (f) / no-op (n)"
    );
    println!(
        "  frames and the median damage coverage (c) the scheduler judged against the threshold."
    );
    println!(
        "  note: a low threshold turns small edits into full repaints; a high one lets large edits stay"
    );
    println!(
        "  partial. 400 tiles also crosses the damage tracker's raw-box ceiling, which coalesces the frame"
    );
    println!(
        "  into a full repaint by design — correctness first, and c reaching 100% above is that flip."
    );
    println!(
        "  caveat: timings on a shared desktop GPU vary by tens of percent between rows; the p/f split is the"
    );
    println!("  deterministic signal here, so read the decision changes first and the µs second.");
    println!();
}

fn main() {
    println!("DVR Milestone-5 incremental rendering benchmark (release build)\n");
    if let Err(e) = Renderer::new_headless((8, 8), BG) {
        println!("no adapter can build an offscreen target ({e}) — nothing was measured");
        return;
    }
    println!(
        "target: {}x{} offscreen Rgba8Unorm, queue drained after every frame\n",
        VIEWPORT.0, VIEWPORT.1
    );
    bench(100, 200);
    bench(1_000, 120);
    bench(10_000, 25);
    sweep();
}
