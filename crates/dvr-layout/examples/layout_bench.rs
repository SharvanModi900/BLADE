//! Layout engine benchmark — dependency-free (no `criterion`, no extra crates).
//!
//! It measures what Milestone 3 actually claims to be able to do, and prints the raw numbers instead of
//! asserting any hard-coded target. Run it in release mode so the timings mean something:
//!
//! ```text
//!   cargo run --release -p dvr-layout --example layout_bench
//! ```
//!
//! Workloads, for trees of ~100 / ~1 000 / ~10 000 nodes (a branching flex tree, alternating row/column so the
//! solver does real work):
//!
//! * **cold full layout** — a brand-new engine (empty cache) lays out the whole tree + commits.
//! * **incremental single-node update** — a warm engine (already laid out) after resizing ONE leaf: only the
//!   ancestor chain should be recomputed. Reported alongside its cache-hit rate to make the claim checkable.
//!
//! Memory is measured with a counting global allocator (the only `unsafe` here, and it is required by the
//! `GlobalAlloc` trait), so the byte figures are real live allocations, not estimates.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use dvr_core::{Alignment, Color, Dimension, Display, LayoutStyle, MainAxis, Size, Vec2};
use dvr_layout::LayoutEngine;
use dvr_scene::{NodeId, NodeKind, Scene, VisualState};

// ---- counting allocator for memory footprint ----

static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Counting;

// SAFETY: each method defers to `System` and only adjusts a counter by the exact layout size; allocations are
// owned and handed back unchanged. `realloc` reports the new size and drops the old size symmetrically.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        unsafe { System.dealloc(p, layout) }
    }
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let np = unsafe { System.realloc(p, layout, new_size) };
        if !np.is_null() {
            LIVE.fetch_add(new_size as isize, Ordering::Relaxed);
            LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        }
        np
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

// ---- scene construction ----

/// Recursively build a branching flex tree, alternating row/column so grow + intrinsic sizing run. Leaf
/// rectangles carry an authored size; the first leaf found is recorded in `leaf` as the mutation target.
fn build_subtree(
    scene: &mut Scene,
    parent: NodeId,
    depth: usize,
    branching: usize,
    budget: &mut usize,
    leaf: &mut Option<NodeId>,
) {
    let axis = if depth % 2 == 0 {
        MainAxis::Row
    } else {
        MainAxis::Column
    };
    for i in 0..branching {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let style = if depth == 0 {
            LayoutStyle {
                width: Dimension::px(40.0),
                height: Dimension::px(24.0),
                align: if i % 3 == 0 {
                    Alignment::Stretch
                } else {
                    Alignment::Start
                },
                ..LayoutStyle::default()
            }
        } else {
            LayoutStyle {
                display: Display::Flex,
                main_axis: axis,
                width: Dimension::pct(100.0),
                height: Dimension::Auto,
                flex: dvr_core::FlexItem {
                    grow: 1.0,
                    shrink: 1.0,
                    ..Default::default()
                },
                gap: 4.0,
                ..LayoutStyle::default()
            }
        };
        let id = scene
            .create_node_with_layout(
                parent,
                NodeKind::Rectangle {
                    color: Color::rgb8(90, 120, 200),
                },
                VisualState::at(Vec2::ZERO, Size::new(40.0, 24.0)),
                style,
            )
            .unwrap();
        if depth == 0 && leaf.is_none() {
            *leaf = Some(id);
        }
        if depth > 0 {
            build_subtree(scene, id, depth - 1, branching, budget, leaf);
        }
    }
}

/// Build a fresh scene of approximately `n` nodes; returns the scene, live node count, and one leaf to mutate.
fn build_scene(n: usize) -> (Scene, usize, NodeId) {
    let mut scene = Scene::new();
    let root = scene.root();
    scene
        .set_layout(
            root,
            LayoutStyle {
                display: Display::Flex,
                main_axis: MainAxis::Column,
                width: Dimension::pct(100.0),
                height: Dimension::pct(100.0),
                padding: dvr_core::Edges::all(8.0),
                gap: 8.0,
                ..LayoutStyle::default()
            },
        )
        .unwrap();

    let branching = 4;
    let depth = (n as f64).log(branching as f64).ceil() as usize;
    let mut budget = n;
    let mut leaf = None;
    build_subtree(&mut scene, root, depth, branching, &mut budget, &mut leaf);
    let leaf = leaf.unwrap_or(root);
    let count = scene.len();
    (scene, count, leaf)
}

// ---- measurement helpers ----

fn median(mut xs: Vec<Duration>) -> Duration {
    xs.sort_unstable();
    xs[xs.len() / 2]
}

fn micros(d: Duration) -> f64 {
    d.as_secs_f64() * 1e6
}

fn rate(hits: usize, misses: usize) -> f64 {
    let total = hits + misses;
    if total == 0 {
        0.0
    } else {
        hits as f64 * 100.0 / total as f64
    }
}

fn bench(n: usize, reps: usize) {
    let viewport = Size::new(1920.0, 1080.0);

    let base_mem = LIVE.load(Ordering::Relaxed);
    let (mut scene, count, leaf) = build_scene(n);
    let build_mem = LIVE.load(Ordering::Relaxed);

    // Warm a persistent engine to a steady state (the "already laid out" baseline for incremental).
    let mut warm = LayoutEngine::default();
    {
        let out = warm.layout(&scene, viewport);
        dvr_layout::commit(&mut scene, &out);
    }
    let engine_mem = LIVE.load(Ordering::Relaxed);

    // COLD full layout: a fresh engine (empty cache) each repetition, laid out + committed onto the scene.
    let mut cold_times = Vec::with_capacity(reps);
    let mut cold_stats = None;
    for _ in 0..reps {
        let mut engine = LayoutEngine::default();
        let t = Instant::now();
        let out = engine.layout(&scene, viewport);
        dvr_layout::commit(&mut scene, &out);
        cold_times.push(t.elapsed());
        black_box(&scene);
        cold_stats = Some(out.stats());
    }
    let cold = median(cold_times);

    // INCREMENTAL single-node update on the warm engine: resize one leaf, re-layout + commit, each repetition.
    let mut inc_times = Vec::with_capacity(reps);
    let mut inc_stats = None;
    for r in 0..reps {
        let new_w = 40.0 + (r % 8) as f32 * 2.0;
        let _ = scene.update_size(leaf, Size::new(new_w, 24.0));
        let t = Instant::now();
        let out = warm.layout(&scene, viewport);
        dvr_layout::commit(&mut scene, &out);
        inc_times.push(t.elapsed());
        black_box(&scene);
        inc_stats = Some(out.stats());
    }
    let inc = median(inc_times);

    let (cm, ca, ch, cmi) = stats_of(cold_stats);
    let (im, ia, ih, imi) = stats_of(inc_stats);

    println!("--- {count} nodes ---");
    println!(
        "  cold full layout   : {:>9.1} µs | measured={cm:<5} arranged={ca:<5} hits={ch:<5} misses={cmi:<5} hit_rate={:>5.1}%",
        micros(cold),
        rate(ch, cmi)
    );
    println!(
        "  incremental update : {:>9.1} µs | measured={im:<5} arranged={ia:<5} hits={ih:<5} misses={imi:<5} hit_rate={:>5.1}%",
        micros(inc),
        rate(ih, imi)
    );
    println!(
        "  live heap: scene {:.0} KiB, +engine {:.0} KiB total",
        (build_mem - base_mem).max(0) as f64 / 1024.0,
        (engine_mem - base_mem).max(0) as f64 / 1024.0
    );
    if inc.as_secs_f64() > 0.0 {
        println!(
            "  speedup (cold / incremental): {:.1}x",
            cold.as_secs_f64() / inc.as_secs_f64()
        );
    }
    println!();

    // Keep the scene alive until the end so its memory was attributed correctly above.
    black_box(&scene);
}

fn stats_of(s: Option<dvr_layout::LayoutStats>) -> (usize, usize, usize, usize) {
    s.map(|s| {
        (
            s.nodes_measured,
            s.nodes_arranged,
            s.cache_hits,
            s.cache_misses,
        )
    })
    .unwrap_or((0, 0, 0, 0))
}

fn main() {
    println!("DVR Milestone-3 layout benchmark (release build)\n");
    bench(100, 300);
    bench(1_000, 120);
    bench(10_000, 25);
}
