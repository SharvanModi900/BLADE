//! GPU validation of incremental rendering: a partial frame must be **pixel-identical** to a full redraw.
//!
//! These tests render offscreen (`Renderer::new_headless`), so no window is needed; they are skipped with a
//! printed reason when the machine has no usable adapter. The target format is non-sRGB `Rgba8Unorm`, so the
//! bytes read back are the values the shaders wrote — a byte comparison is a real comparison, not an
//! approximation.
//!
//! The method is the same in every test: build the same content twice through two independent renderers, one
//! driven frame-by-frame so the second frame can be patched, one given only the final scene so it must paint
//! everything, then compare the two readbacks texel for texel.

use std::collections::HashMap;

use dvr_core::{Color, Corners, Size, Vec2};
use dvr_render::{
    GpuWork, ImageHandle, IncrementalConfig, IncrementalPipeline, MergeConfig, PlanKind, Renderer,
    SchedulerConfig, analyse,
};
use dvr_scene::{NodeId, NodeKind, Paint, ResourceId, Scene, VisualState};

/// The merge settings the tests plan with, repeated here so `analyse` can be called on the same terms the
/// pipeline uses.
const MERGE: MergeConfig = MergeConfig {
    gap: 0,
    blowup: 1.0,
    max_regions: 64,
};

const RED: Color = Color::rgba(1.0, 0.0, 0.0, 1.0);
const GREEN: Color = Color::rgba(0.0, 1.0, 0.0, 1.0);
const BLUE: Color = Color::rgba(0.0, 0.0, 1.0, 1.0);
/// Half-transparent: a partial region that rebuilds it wrong changes the blended result, which is exactly what
/// the identity checks are sensitive to.
const TRANSLUCENT: Color = Color::rgba(1.0, 1.0, 0.0, 0.5);
const SIZE: (u32, u32) = (64, 64);

fn state(x: f32, y: f32, w: f32, h: f32) -> VisualState {
    VisualState::at(Vec2::new(x, y), Size::new(w, h))
}

fn no_images() -> HashMap<ResourceId, ImageHandle> {
    HashMap::new()
}

/// No region merging and a generous region cap, so a small edit is *always* planned as a partial update and
/// the test can assert on the partial path rather than a silent full redraw.
fn pipeline() -> IncrementalPipeline {
    IncrementalPipeline::new(IncrementalConfig {
        merge: MERGE,
        scheduler: SchedulerConfig {
            full_redraw_fraction: 0.9,
            max_regions: 32,
        },
        scale: 1.0,
        cache_budget: 1 << 20,
    })
}

/// One renderer plus a primed baseline frame, or `None` when the machine cannot produce an offscreen surface.
fn started(scene: &Scene) -> Option<(Renderer, IncrementalPipeline)> {
    let mut renderer = match Renderer::new_headless(SIZE, Color::BLACK) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("skipping incremental pixel test: no offscreen adapter ({e})");
            return None;
        }
    };
    renderer.set_incremental(true);
    let mut pipe = pipeline();
    let first = match pipe.render(&mut renderer, &scene.snapshot(), &no_images()) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("skipping incremental pixel test: first frame failed ({e})");
            return None;
        }
    };
    // A baseline frame is always a full paint; if that were not true the pipeline would be lying elsewhere.
    assert_eq!(first.report.work, GpuWork::Full);
    Some((renderer, pipe))
}

/// Content: an opaque background, a large translucent panel, an image-less rounded card and a small dot that
/// the tests move. Overlaps make blending and z-order part of the comparison.
fn build_scene() -> Scene {
    let mut scene = Scene::new();
    let root = scene.root();
    scene
        .update_size(root, Size::new(SIZE.0 as f32, SIZE.1 as f32))
        .expect("root resizes");
    scene
        .add(
            NodeKind::Rectangle { color: RED },
            state(0.0, 0.0, 64.0, 64.0),
        )
        .expect("background");
    scene
        .add(
            NodeKind::Rectangle { color: TRANSLUCENT },
            state(8.0, 8.0, 32.0, 32.0),
        )
        .expect("panel");
    scene
        .add(
            NodeKind::RoundedRectangle {
                color: GREEN,
                corners: Corners::uniform(6.0),
            },
            state(20.0, 20.0, 24.0, 24.0),
        )
        .expect("card");
    scene
        .add(
            NodeKind::Rectangle { color: BLUE },
            state(4.0, 44.0, 8.0, 8.0),
        )
        .expect("dot");
    scene
}

#[test]
fn moving_a_node_partially_and_matches_a_full_redraw_exactly() {
    let Some((mut incremental, mut pipe)) = started(&build_scene()) else {
        return;
    };

    // Edit: move the dot onto the translucent panel. Nothing else changes, so damage is small and local, but
    // the patched region has to be rebuilt as background → panel → dot for the blend to come out right.
    let mut scene = build_scene();
    let dot = scene.snapshot().nodes().last().unwrap().id;
    scene
        .update_position(dot, Vec2::new(12.0, 30.0))
        .expect("move dot");
    let moved = scene.snapshot();

    let outcome = pipe
        .render(&mut incremental, &moved, &no_images())
        .expect("second frame");
    assert!(
        outcome.report.work.is_partial(),
        "a small move must actually be rendered partially, not as a full redraw (work = {:?})",
        outcome.report.work
    );
    assert!(
        !outcome.report.fell_back,
        "the target held pixels, so no fallback was allowed"
    );
    let patched = incremental
        .read_target_pixels()
        .expect("read patched target");

    // The same content, painted once from scratch by a different renderer.
    let mut reference = Renderer::new_headless(SIZE, Color::BLACK).expect("offscreen renderer");
    reference.set_incremental(true);
    let mut ref_pipe = pipeline();
    ref_pipe
        .render(&mut reference, &moved, &no_images())
        .expect("reference frame");
    let full = reference.read_target_pixels().expect("read reference");

    assert_eq!(
        patched.differing_texels(&full),
        0,
        "incremental and full frames differ: partial rendering is not pixel-identical"
    );
}

#[test]
fn only_damaged_pixels_change_between_frames() {
    let Some((mut renderer, mut pipe)) = started(&build_scene()) else {
        return;
    };
    let before = renderer.read_target_pixels().expect("read baseline");

    let mut scene = build_scene();
    let dot = scene.snapshot().nodes().last().unwrap().id;
    scene
        .update_position(dot, Vec2::new(12.0, 30.0))
        .expect("move dot");
    let after_snapshot = scene.snapshot();
    let outcome = pipe
        .render(&mut renderer, &after_snapshot, &no_images())
        .expect("second frame");
    let after = renderer.read_target_pixels().expect("read patched");

    // Every changed texel must lie inside a damaged region: the untouched pixels are literally reused.
    let regions: Vec<(u32, u32, u32, u32)> =
        outcome.plan.regions.iter().map(|r| r.scissor()).collect();
    assert!(!regions.is_empty(), "a partial plan must carry regions");
    let mut outside = 0usize;
    for y in 0..SIZE.1 {
        for x in 0..SIZE.0 {
            if before.pixel(x, y) == after.pixel(x, y) {
                continue;
            }
            let inside = regions
                .iter()
                .any(|&(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh);
            if !inside {
                outside += 1;
            }
        }
    }
    assert_eq!(
        outside, 0,
        "pixels outside the damage regions were rewritten by a partial frame"
    );
}

#[test]
fn removing_a_node_restores_what_was_underneath() {
    let Some((mut renderer, mut pipe)) = started(&build_scene()) else {
        return;
    };

    let mut scene = build_scene();
    let card = scene
        .snapshot()
        .nodes()
        .iter()
        .rev()
        .find(|n| matches!(n.paint, Paint::Rounded { .. }))
        .map(|n| n.id)
        .expect("card exists");
    scene.remove_node(card).expect("remove card");
    let without = scene.snapshot();

    let outcome = pipe
        .render(&mut renderer, &without, &no_images())
        .expect("frame after removal");
    let patched = renderer.read_target_pixels().expect("read patched");

    let mut reference = Renderer::new_headless(SIZE, Color::BLACK).expect("offscreen renderer");
    reference.set_incremental(true);
    let mut ref_pipe = pipeline();
    ref_pipe
        .render(&mut reference, &without, &no_images())
        .expect("reference frame");
    let full = reference.read_target_pixels().expect("read reference");

    assert!(
        outcome.plan.kind == PlanKind::Partial,
        "the removal should be small enough to patch (plan = {:?})",
        outcome.plan.kind
    );
    assert_eq!(
        patched.differing_texels(&full),
        0,
        "a vacated area must be rebuilt from the nodes underneath it, not cleared"
    );
}

#[test]
fn a_clean_frame_issues_no_draws_and_keeps_the_pixels() {
    let Some((mut renderer, mut pipe)) = started(&build_scene()) else {
        return;
    };
    let baseline = renderer.read_target_pixels().expect("read baseline");

    // Same snapshot again: nothing changed, so the scheduler must answer NoOp and the GPU must draw nothing.
    let same = build_scene().snapshot();
    let outcome = pipe
        .render(&mut renderer, &same, &no_images())
        .expect("second frame");
    assert_eq!(
        outcome.stats.plan,
        PlanKind::NoOp,
        "an identical snapshot must not schedule work"
    );
    assert_eq!(outcome.report.work, GpuWork::NoOp);
    assert_eq!(outcome.stats.nodes_redrawn, 0);
    let after = renderer.read_target_pixels().expect("read after no-op");
    assert_eq!(after.data, baseline.data);
}

#[test]
fn a_reorder_is_repainted_in_full() {
    let Some((mut renderer, mut pipe)) = started(&build_scene()) else {
        return;
    };

    // Swap two surviving nodes' draw order: same set, same places, different overlap compositing.
    let mut scene = build_scene();
    let root = scene.root();
    let ids: Vec<NodeId> = scene
        .snapshot()
        .nodes()
        .iter()
        .filter(|n| n.parent == Some(root))
        .map(|n| n.id)
        .collect();
    let first = ids[0];
    scene
        .set_parent(first, root, Some(ids.len()))
        .expect("reorder");
    let reordered = scene.snapshot();

    let outcome = pipe
        .render(&mut renderer, &reordered, &no_images())
        .expect("second frame");
    // The pipeline owns its own diff, so re-analyse the same edit to check *why* the frame was full: a reorder
    // must be caught as structural, not merely inferred from the draw.
    let change = analyse(&build_scene().snapshot(), &reordered, SIZE, 1.0, &MERGE);
    assert!(
        change.structural,
        "a reorder must be detected as structural"
    );
    assert!(
        outcome.plan.is_full(),
        "the scheduler must refuse to patch a reorder"
    );
    assert!(outcome.report.work.is_full());
}
