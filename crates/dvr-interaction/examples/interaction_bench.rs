//! Interaction engine benchmark — dependency-free (no `criterion`), mirroring the Milestone-3 bench style.
//!
//! It measures what Milestone 4 claims and prints raw numbers rather than asserting hard-coded targets. Run in
//! release so the timings mean something:
//!
//! ```text
//!   cargo run --release -p dvr-interaction --example interaction_bench
//! ```
//!
//! For trees of ~100 / ~1 000 / ~10 000 focusable nodes it reports:
//!
//! * **hit-test (cached)**   — one [`HitTester`] built per frame, then per-query latency (worst case: a point
//!   that touches no node, so the search walks every sibling before falling through to the root).
//! * **hit-test (rebuild)**  — the one-shot [`hit_test`] entry point, which rebuilds adjacency every call. The
//!   gap versus cached is exactly the cost the per-frame reuse avoids.
//! * **dispatch**            — a full capture→target→bubble dispatch over a 2-node route with a no-op handler.
//! * **focus traversal**     — rebuilding the ordered candidate list and stepping once (`Tab`).
//!
//! Memory is measured with a counting global allocator (the only `unsafe`, required by `GlobalAlloc`).

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use dvr_core::{Color, Size, Vec2};
use dvr_input::{InputEvent, Modifiers, PointerButton};
use dvr_interaction::{EventControl, FocusManager, HitTester, dispatch, hit_test};
use dvr_scene::{NodeId, NodeKind, Scene, VisualState};

// ---- counting allocator for memory footprint ----

static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Counting;

// SAFETY: each method defers to `System` and only adjusts a counter by the exact layout size; allocations are
// owned and handed back unchanged.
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

/// A flat, worst-case-for-scan tree: `n` small, non-overlapping focusable rectangles as siblings under a
/// full-coverage root. A pointer parked past the last rectangle forces the hit search to walk every sibling.
fn build_scene(n: usize) -> (Scene, NodeId) {
    let mut scene = Scene::new();
    let root = scene.root();
    scene
        .update_size(root, Size::new((n as f32 + 2.0) * 20.0, 400.0))
        .unwrap();
    let mut last = root;
    for i in 0..n {
        let id = scene
            .add(
                NodeKind::Rectangle {
                    color: Color::rgb8(80, 120, 200),
                },
                VisualState::at(Vec2::new(i as f32 * 20.0, 0.0), Size::new(10.0, 10.0)),
            )
            .unwrap();
        scene.set_focusable(id, true).unwrap();
        last = id;
    }
    (scene, last)
}

// ---- measurement helpers ----

fn median(mut xs: Vec<Duration>) -> Duration {
    xs.sort_unstable();
    xs[xs.len() / 2]
}

fn micros(d: Duration) -> f64 {
    d.as_secs_f64() * 1e6
}

fn bench(n: usize, reps: usize) {
    let base_mem = LIVE.load(Ordering::Relaxed);
    let (scene, last) = build_scene(n);
    let scene_mem = LIVE.load(Ordering::Relaxed);
    let snapshot = scene.snapshot();
    let snapshot_mem = LIVE.load(Ordering::Relaxed);

    // A miss point past every rectangle => worst-case O(n) walk, then falls through to the root.
    let miss = Vec2::new((n as f32 + 1.0) * 20.0, 300.0);

    // CACHED hit-test: build the tester once, then time only the query.
    let tester = HitTester::new(&snapshot);
    let cached = median(
        (0..reps)
            .map(|_| {
                let t = Instant::now();
                black_box(tester.hit(miss));
                t.elapsed()
            })
            .collect(),
    );

    // REBUILD hit-test: the one-shot entry point that rebuilds adjacency every call.
    let rebuilt = median(
        (0..reps)
            .map(|_| {
                let t = Instant::now();
                black_box(hit_test(&snapshot, miss));
                t.elapsed()
            })
            .collect(),
    );

    // DISPATCH: a full three-phase walk over the deepest node's route with a no-op handler.
    let route = tester.route(last).unwrap_or_else(|| vec![last]);
    let pointer_event = InputEvent::PointerDown {
        button: PointerButton::Primary,
        pos: miss,
        modifiers: Modifiers::NONE,
        at: 0,
    };
    let disp = median(
        (0..reps)
            .map(|_| {
                let t = Instant::now();
                let out = dispatch(pointer_event, &route, |_| EventControl::PROPAGATE);
                black_box(out.visited.len());
                t.elapsed()
            })
            .collect(),
    );

    // FOCUS: rebuild candidates and step once (Tab), the per-keypress cost.
    let focus = median(
        (0..reps)
            .map(|_| {
                let t = Instant::now();
                let cand = FocusManager::candidates(&snapshot);
                black_box(cand.len());
                t.elapsed()
            })
            .collect(),
    );

    println!("--- {} nodes ---", scene.len());
    println!("  hit-test (cached)  : {:>9.1} µs", micros(cached));
    println!("  hit-test (rebuild) : {:>9.1} µs", micros(rebuilt));
    println!("  dispatch (3-phase) : {:>9.1} µs", micros(disp));
    println!("  focus candidates   : {:>9.1} µs", micros(focus));
    println!(
        "  live heap: scene {:.0} KiB, +snapshot {:.0} KiB total",
        (scene_mem - base_mem).max(0) as f64 / 1024.0,
        (snapshot_mem - base_mem).max(0) as f64 / 1024.0
    );
    if rebuilt.as_secs_f64() > 0.0 {
        println!(
            "  reuse ratio (rebuild / cached): {:.1}x",
            rebuilt.as_secs_f64() / cached.as_secs_f64()
        );
    }
    println!();
    black_box(&scene);
}

fn main() {
    println!("DVR Milestone-4 interaction benchmark (release build)\n");
    bench(100, 2000);
    bench(1_000, 800);
    bench(10_000, 120);
}
