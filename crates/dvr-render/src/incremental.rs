//! The whole incremental pipeline wired into one call.
//!
//! [`IncrementalPipeline::render`] runs, in order: **change detection** ([`crate::analyse]` against the previous
//! snapshot) → **the resource fold** (Milestone 6 §16: content versions, replaced faces and destroyed textures,
//! folded into the same change report before any decision is taken) → **damage tracking** (the [`crate::MergeConfig`]
//! inside) → **cache validation** ([`RenderCache`], subtree fingerprints, four guards) → **scheduling**
//! ([`Scheduler`]: no-op / partial / full) → **incremental GPU rendering** ([`Renderer::present_incremental`],
//! scissored load-and-patch passes on a persistent target) → **composition** (the blit to the swapchain).
//!
//! The type owns only CPU state — the last snapshot, the planning cache, the scheduler. The pixels belong to
//! the [`Renderer`], which can equally be driven without this helper by calling the same stages by hand.
//!
//! Every number it returns is measured, not asserted: the plan the scheduler chose, the work the GPU reported
//! doing, whether a partial plan had to fall back to a full repaint, and the cache's own counters.

use std::collections::HashMap;

use dvr_core::{Error, Result};
use dvr_scene::{ResourceId, SceneSnapshot};

use crate::cache::{CacheStats, RenderCache};
use crate::change::{FrameChange, analyse};
use crate::composition::{IncrementalReport, RenderPlan, Scheduler, SchedulerConfig};
use crate::damage::MergeConfig;
use crate::renderer::{ImageHandle, Renderer};
use crate::stats::{CumulativeStats, RenderStats};

/// Tuning for the incremental pipeline. None of these is a claimed optimum — `examples/incremental_bench.rs`
/// sweeps the scheduler's damage threshold and reports what it measures.
#[derive(Clone, Debug)]
pub struct IncrementalConfig {
    /// How damage boxes are merged into regions.
    pub merge: MergeConfig,
    /// When damage is too large or too fragmented, the scheduler switches to a full redraw.
    pub scheduler: SchedulerConfig,
    /// Ratio from scene coordinates to target pixels (1.0 when the scene is authored in physical pixels).
    pub scale: f32,
    /// Planning-cache memory cap in bytes.
    pub cache_budget: u64,
}

impl Default for IncrementalConfig {
    fn default() -> Self {
        IncrementalConfig {
            merge: MergeConfig::default(),
            scheduler: SchedulerConfig::default(),
            scale: 1.0,
            cache_budget: 4 * 1024 * 1024,
        }
    }
}

/// What one incremental frame did, end to end.
#[derive(Clone, Debug)]
pub struct FrameOutcome {
    /// The scheduler's decision.
    pub plan: RenderPlan,
    /// Measured damage and node reuse for the frame.
    pub stats: RenderStats,
    /// What the GPU actually executed.
    pub report: IncrementalReport,
    /// Planning-cache counters after this frame.
    pub cache: CacheStats,
    /// Nodes whose batches had to be rebuilt (commands projected and tessellated) this frame.
    pub batches_built: usize,
    /// Nodes whose batches were carried over untouched.
    pub batches_kept: usize,
    /// Nodes this frame damaged because a *resource* changed under them (§16), counted by
    /// [`Renderer::fold_resource_damage`]: an image whose content moved, text whose face was replaced, a batch whose
    /// texture was destroyed. Scene edits are not in this number, and a frame that owed nothing reports zero.
    pub resource_damage: usize,
}

/// Drives change detection, caching, scheduling and incremental presentation for one renderer.
pub struct IncrementalPipeline {
    cfg: IncrementalConfig,
    cache: RenderCache,
    scheduler: Scheduler,
    prev: SceneSnapshot,
    frame: u64,
    totals: CumulativeStats,
    fallbacks: u64,
}

impl IncrementalPipeline {
    pub fn new(cfg: IncrementalConfig) -> Self {
        IncrementalPipeline {
            cache: RenderCache::new(cfg.cache_budget),
            scheduler: Scheduler::new(cfg.scheduler),
            cfg,
            prev: SceneSnapshot::default(),
            frame: 0,
            totals: CumulativeStats::default(),
            fallbacks: 0,
        }
    }

    pub fn config(&self) -> &IncrementalConfig {
        &self.cfg
    }

    /// Change the no-op/partial/full thresholds. The target is untouched: existing pixels stay reusable.
    pub fn set_scheduler(&mut self, cfg: SchedulerConfig) {
        self.cfg.scheduler = cfg;
        self.scheduler = Scheduler::new(cfg);
    }

    /// Change the coordinate scale damage is measured at. Cached geometry is expressed in the old scale, so
    /// this invalidates the planning cache and forces a full repaint.
    pub fn set_scale(&mut self, renderer: &mut Renderer, scale: f32) {
        if self.cfg.scale == scale {
            return;
        }
        self.cfg.scale = scale;
        self.invalidate(renderer);
    }

    pub fn cache_stats(&self) -> CacheStats {
        self.cache.stats()
    }

    pub fn totals(&self) -> CumulativeStats {
        self.totals
    }

    /// Frames where a partial or no-op plan could not be honoured because the target had no usable pixels.
    pub fn fallbacks(&self) -> u64 {
        self.fallbacks
    }

    pub fn frame_id(&self) -> u64 {
        self.frame
    }

    /// Adopt `snapshot` as the diff baseline without drawing.
    ///
    /// [`Self::render`] advances the baseline itself, so production frame loops never need this. It exists for
    /// callers that measure the CPU planning path in isolation ([`Self::decide`] does not mutate the baseline,
    /// which is what makes a retry after a failed frame safe) — see `examples/incremental_bench.rs`.
    pub fn set_baseline(&mut self, snapshot: SceneSnapshot) {
        self.prev = snapshot;
    }

    /// Forget every cached assumption: the next frame is compared against an empty scene and painted in full.
    pub fn invalidate(&mut self, renderer: &mut Renderer) {
        self.cache.invalidate_all();
        self.prev = SceneSnapshot::default();
        renderer.reset_node_batches();
    }

    /// The CPU half of a frame: diff the snapshots, let the damage tracker merge, then decide and measure.
    ///
    /// Split out because it needs no adapter — the decision tree is testable headless, while [`Self::render`]
    /// adds the GPU work. `target_valid` is [`Renderer::target_valid`]: whether pixels exist to patch.
    pub fn decide(
        &mut self,
        current: &SceneSnapshot,
        viewport: (u32, u32),
        target_valid: bool,
    ) -> (FrameChange, RenderPlan, RenderStats) {
        let (change, plan, stats, _) = self.plan(current, viewport, target_valid, None);
        (change, plan, stats)
    }

    /// Diff → fold the resource changes → decide → measure: the one sequence, so a headless measurement can never
    /// drift from what a real frame does.
    ///
    /// `renderer` is `Some` only for a frame that is actually being drawn: the fold reads this renderer's version
    /// record and its real textures, which a [`Self::decide`] call has no business claiming to consult.
    fn plan(
        &mut self,
        current: &SceneSnapshot,
        viewport: (u32, u32),
        target_valid: bool,
        renderer: Option<&mut Renderer>,
    ) -> (FrameChange, RenderPlan, RenderStats, usize) {
        self.frame += 1;
        let mut change = analyse(
            &self.prev,
            current,
            viewport,
            self.cfg.scale,
            &self.cfg.merge,
        );
        let mut resource_damage = 0usize;
        if let Some(renderer) = renderer {
            // Milestone 6 §16: the resource engine reports what moved; this frame's damage comes from the tracker
            // either way, and the scheduler below is the only thing that decides how much of it to repaint.
            resource_damage = renderer.fold_resource_damage(current, &mut change);
        }
        let plan = self
            .scheduler
            .plan(&change, current, self.cfg.scale, target_valid);
        let stats = RenderStats::measure(self.frame, &change, &plan, current.len(), viewport);
        (change, plan, stats, resource_damage)
    }

    /// Run one incremental frame.
    ///
    /// `renderer` must have incremental rendering switched on ([`Renderer::set_incremental`]); the pipeline
    /// does not flip that setting behind the caller's back.
    pub fn render(
        &mut self,
        renderer: &mut Renderer,
        current: &SceneSnapshot,
        images: &HashMap<ResourceId, ImageHandle>,
    ) -> Result<FrameOutcome> {
        if !renderer.is_incremental() {
            return Err(Error::Config(
                "incremental rendering is off on this renderer".into(),
            ));
        }
        let viewport = renderer.target_size();
        let valid = renderer.target_valid();

        // 1-2 + 4. Change detection, the resource fold, damage merging and the scheduling decision.
        let (change, plan, stats, resource_damage) =
            self.plan(current, viewport, valid, Some(renderer));

        // 3. Validate the planning cache and rebuild only what the diff says must change.
        self.cache.begin_frame();
        let (batches_built, batches_kept) =
            renderer.sync_scene_batches(current, &change, &mut self.cache, images);

        // 5-6. Incremental rendering, then composition to the surface.
        let report = renderer.present_incremental(&plan)?;
        if report.fell_back {
            self.fallbacks += 1;
        }

        self.prev = current.clone();
        self.totals.record(&stats);
        Ok(FrameOutcome {
            plan,
            stats,
            report,
            cache: self.cache.stats(),
            batches_built,
            batches_kept,
            resource_damage,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Color, Size, Vec2};
    use dvr_scene::{NodeKind, Scene, VisualState};

    const RED: Color = Color::rgb8(255, 0, 0);
    const BLUE: Color = Color::rgb8(0, 0, 255);

    fn state(x: f32, y: f32, w: f32, h: f32) -> VisualState {
        VisualState::at(Vec2::new(x, y), Size::new(w, h))
    }

    fn pipeline() -> IncrementalPipeline {
        IncrementalPipeline::new(IncrementalConfig {
            merge: MergeConfig {
                gap: 0,
                blowup: 1.0,
                max_regions: 64,
            },
            ..IncrementalConfig::default()
        })
    }

    #[test]
    fn config_defaults_are_conservative() {
        let cfg = IncrementalConfig::default();
        assert_eq!(cfg.scale, 1.0);
        assert!(cfg.scheduler.full_redraw_fraction > 0.0);
        assert!(cfg.cache_budget > 0);
    }

    #[test]
    fn first_frame_is_full_then_a_small_edit_is_partial() {
        let mut scene = Scene::new();
        let root = scene.root();
        scene
            .update_size(root, Size::new(200.0, 200.0))
            .expect("root resizes");
        scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 200.0, 200.0),
            )
            .expect("bg");
        let dot = scene
            .add(
                NodeKind::Rectangle { color: BLUE },
                state(150.0, 150.0, 10.0, 10.0),
            )
            .expect("dot");
        let snap = scene.snapshot();

        let mut pipe = pipeline();
        // No pixels yet: the very first frame can only be painted in full.
        let (_, plan, stats) = pipe.decide(&snap, (200, 200), false);
        assert_eq!(plan.kind, crate::composition::PlanKind::Full);
        assert_eq!(stats.nodes_redrawn, snap.len());

        // Baseline the pipeline on this frame, then nudge one small node.
        pipe.prev = snap.clone();
        scene
            .update_position(dot, Vec2::new(160.0, 150.0))
            .expect("move");
        let moved = scene.snapshot();
        let (change, plan, stats) = pipe.decide(&moved, (200, 200), true);
        assert_eq!(plan.kind, crate::composition::PlanKind::Partial);
        assert_eq!(change.added.len() + change.removed.len(), 0);
        assert_eq!(change.modified.len(), 1, "only the dot changed");
        assert!(stats.damage_ratio < 0.2, "a 10x10 dot is small damage");
        // The untouched nodes are reused; the region is still reconstructed from everything covering it, so
        // the full-screen background and root are re-emitted even though they did not change.
        assert_eq!(stats.nodes_changed, 1);
        assert!(change.reused > 0, "unchanged nodes are reused");
        let dot_idx = moved.nodes().iter().position(|n| n.id == dot).unwrap();
        // Damage covers both the vacated and the newly covered box (here as two edge-touching regions, since
        // this test merges with no gap), and the dot is re-emitted wherever it now sits.
        assert!(plan.regions.len() <= 2);
        assert!(
            plan.region_nodes.iter().any(|ns| ns.contains(&dot_idx)),
            "the moved node must contribute to at least one region"
        );
    }

    #[test]
    fn frame_ids_increase_and_reset_uses_a_new_baseline() {
        let mut scene = Scene::new();
        scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .expect("rect");
        let snap = scene.snapshot();
        let mut pipe = pipeline();
        let _ = pipe.decide(&snap, (100, 100), false);
        let first = pipe.frame_id();
        let _ = pipe.decide(&snap, (100, 100), true);
        assert_eq!(pipe.frame_id(), first + 1);
        // After a reset the next decision again treats every node as new.
        pipe.prev = SceneSnapshot::default();
        let (change, _, _) = pipe.decide(&snap, (100, 100), true);
        assert!(!change.added.is_empty());
    }
}
