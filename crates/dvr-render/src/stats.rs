//! Rendering statistics that prove incremental rendering is actually working.
//!
//! Every number here is *measured* from a [`FrameChange`] and a [`RenderPlan`] - the real damage the analysis
//! found and the real decision the scheduler made - never an estimate passed in from outside. `nodes_redrawn`
//! for a partial plan is the count of *distinct* contributing nodes across all regions (so a node shared by
//! two regions counts once), which is exactly what the compositor will replay; for a full plan it is every
//! node; for a no-op it is zero. The cumulative view ([`CumulativeStats`]) lets a benchmark report reuse over
//! a run rather than a single lucky frame.

use crate::change::FrameChange;
use crate::composition::{PlanKind, RenderPlan};
use crate::damage::DamageRegion;

/// One frame's rendering measurements.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderStats {
    pub frame_id: u64,
    pub plan: PlanKind,
    pub damaged_region_count: usize,
    pub damaged_area: u64,
    pub viewport_area: u64,
    pub damage_ratio: f32,
    pub nodes_total: usize,
    /// Nodes the analysis flagged as added/removed/modified.
    pub nodes_changed: usize,
    /// Surviving nodes that needed no work at all.
    pub nodes_reused: usize,
    /// Nodes the compositor will actually (re-)emit this frame.
    pub nodes_redrawn: usize,
}

impl RenderStats {
    /// Derive this frame's stats from the change report, the chosen plan and the snapshot size.
    pub fn measure(
        frame_id: u64,
        change: &FrameChange,
        plan: &RenderPlan,
        nodes_total: usize,
        viewport: (u32, u32),
    ) -> Self {
        let viewport_area = DamageRegion::new(0, 0, viewport.0 as i64, viewport.1 as i64).area();
        let nodes_redrawn = match plan.kind {
            PlanKind::NoOp => 0,
            PlanKind::Full => nodes_total,
            PlanKind::Partial => {
                let mut idx: Vec<usize> = plan.region_nodes.iter().flatten().copied().collect();
                idx.sort_unstable();
                idx.dedup();
                idx.len()
            }
        };
        let damaged_area = match plan.kind {
            PlanKind::Full => viewport_area,
            PlanKind::NoOp => 0,
            PlanKind::Partial => plan.regions.iter().map(|r| r.area()).sum(),
        };
        RenderStats {
            frame_id,
            plan: plan.kind,
            damaged_region_count: plan.regions.len(),
            damaged_area,
            viewport_area,
            damage_ratio: change.damage.coverage(),
            nodes_total,
            nodes_changed: change.changed.len(),
            nodes_reused: change.reused,
            nodes_redrawn,
        }
    }

    /// Fraction of nodes this frame did *not* redraw (`0.0..=1.0`); the headline reuse signal.
    pub fn reuse_fraction(&self) -> f32 {
        if self.nodes_total == 0 {
            0.0
        } else {
            1.0 - (self.nodes_redrawn as f32 / self.nodes_total as f32)
        }
    }
}

/// Tallies accumulated across a run (a benchmark loop or a live demo session).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CumulativeStats {
    pub frames: u64,
    pub noops: u64,
    pub partials: u64,
    pub fulls: u64,
    pub total_redrawn: u64,
    pub total_reused: u64,
    pub total_nodes: u64,
}

impl CumulativeStats {
    /// Fold one measured frame into the totals.
    pub fn record(&mut self, s: &RenderStats) {
        self.frames += 1;
        match s.plan {
            PlanKind::NoOp => self.noops += 1,
            PlanKind::Partial => self.partials += 1,
            PlanKind::Full => self.fulls += 1,
        }
        self.total_redrawn += s.nodes_redrawn as u64;
        self.total_reused += s.nodes_reused as u64;
        self.total_nodes += s.nodes_total as u64;
    }

    /// Share of all node-slots across all frames that were reused rather than redrawn.
    pub fn reuse_ratio(&self) -> f32 {
        if self.total_nodes == 0 {
            0.0
        } else {
            1.0 - (self.total_redrawn as f32 / self.total_nodes as f32)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change::analyse;
    use crate::composition::{Scheduler, SchedulerConfig};
    use crate::damage::MergeConfig;
    use dvr_core::{Color, Size, Vec2};
    use dvr_scene::{NodeKind, Scene, VisualState};

    const RED: Color = Color::rgb8(255, 0, 0);
    const BLUE: Color = Color::rgb8(0, 0, 255);

    fn mc() -> MergeConfig {
        MergeConfig {
            gap: 0,
            blowup: 1.0,
            max_regions: 64,
        }
    }
    fn state(x: f32, y: f32, w: f32, h: f32) -> VisualState {
        VisualState::at(Vec2::new(x, y), Size::new(w, h))
    }

    #[test]
    fn noop_frame_redraws_nothing() {
        let mut scene = Scene::new();
        scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let snap = scene.snapshot();
        let change = analyse(&snap, &snap, (100, 100), 1.0, &mc());
        let plan = Scheduler::new(SchedulerConfig::default()).plan(&change, &snap, 1.0, true);
        let s = RenderStats::measure(1, &change, &plan, snap.len(), (100, 100));
        assert_eq!(s.plan, PlanKind::NoOp);
        assert_eq!(s.nodes_redrawn, 0);
        assert_eq!(s.damaged_area, 0);
        assert_eq!(s.reuse_fraction(), 1.0);
    }

    #[test]
    fn full_frame_redraws_every_node() {
        let mut scene = Scene::new();
        scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let snap = scene.snapshot();
        let change = analyse(&snap, &snap, (100, 100), 1.0, &mc());
        let plan = Scheduler::new(SchedulerConfig::default()).plan(&change, &snap, 1.0, false);
        let s = RenderStats::measure(1, &change, &plan, snap.len(), (100, 100));
        assert_eq!(plan.kind, PlanKind::Full);
        assert_eq!(s.nodes_redrawn, snap.len());
        assert_eq!(s.damaged_area, 100 * 100);
    }

    #[test]
    fn partial_dedups_shared_contributing_nodes() {
        // Two nodes both under one region: contributing lists them twice across regions but the unique count
        // is what nodes_redrawn reports.
        let mut scene = Scene::new();
        let root = scene.root();
        scene.update_size(root, Size::new(100.0, 100.0)).unwrap();
        let _bg = scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 100.0, 100.0),
            )
            .unwrap();
        let txt = scene
            .add(
                NodeKind::Text {
                    font: 0,
                    text: "a".into(),
                    size: 10.0,
                    color: BLUE,
                },
                state(10.0, 10.0, 20.0, 20.0),
            )
            .unwrap();
        let prev = scene.snapshot();
        scene.update_text(txt, "b".into()).unwrap();
        let cur = scene.snapshot();
        let change = analyse(&prev, &cur, (100, 100), 1.0, &mc());
        let plan = Scheduler::new(SchedulerConfig::default()).plan(&change, &cur, 1.0, true);
        assert_eq!(plan.kind, PlanKind::Partial);
        let s = RenderStats::measure(1, &change, &plan, cur.len(), (100, 100));
        // root + bg + txt all have boxes touching the single text region; deduped count is 3.
        assert_eq!(s.nodes_redrawn, 3);
        assert_eq!(s.damaged_region_count, 1);
    }

    #[test]
    fn cumulative_tallies_decisions() {
        let mut c = CumulativeStats::default();
        let base = RenderStats {
            frame_id: 0,
            plan: PlanKind::Partial,
            damaged_region_count: 1,
            damaged_area: 100,
            viewport_area: 1000,
            damage_ratio: 0.1,
            nodes_total: 10,
            nodes_changed: 1,
            nodes_reused: 8,
            nodes_redrawn: 2,
        };
        c.record(&base);
        c.record(&RenderStats {
            plan: PlanKind::NoOp,
            nodes_redrawn: 0,
            ..base
        });
        c.record(&RenderStats {
            plan: PlanKind::Full,
            nodes_redrawn: 10,
            ..base
        });
        assert_eq!(c.frames, 3);
        assert_eq!((c.partials, c.noops, c.fulls), (1, 1, 1));
        // total_nodes 30, redrawn 2+0+10 = 12 → reuse 18/30 = 0.6.
        assert!((c.reuse_ratio() - 0.6).abs() < 1e-6);
    }
}
