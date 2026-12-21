//! Per-frame damage accumulation: collect damaged boxes, clip them to the viewport, merge them on read.
//!
//! The tracker is the object a change analysis (and any direct caller) feeds damaged rectangles to across one
//! frame. It keeps two ideas separate: *geometry* changes (a node that moved dirties both its old and new
//! box — [`DamageTracker::add_geometry_change`]) and *whole-frame* invalidation (a resize, a DPI change or a
//! structural reorder — [`DamageTracker::invalidate_full`], which is sticky: once full, adding more is a
//! no-op and the consumer is told to redraw everything). Regions are stored raw and merged lazily in
//! [`DamageTracker::regions`] so the merge configuration is applied once, against the viewport, at query time.

use std::cell::RefCell;

use dvr_core::Rect;

use crate::damage::merge::{MergeConfig, merge};
use crate::damage::region::DamageRegion;

/// How many times larger the raw intake ceiling is than `max_regions`. Merging is quadratic in the raw count,
/// so the ceiling is what keeps a frame with thousands of changed nodes bounded; see [`DamageTracker::add`].
const RAW_LIMIT_FACTOR: usize = 8;

/// Accumulates the damaged rectangles discovered while building one frame.
#[derive(Clone, Debug)]
pub struct DamageTracker {
    regions: Vec<DamageRegion>,
    /// Memoised result of [`DamageTracker::regions`]; dropped by every mutation. Merging is the one expensive
    /// query, and `coverage`, `total_area` and the scheduler all ask for the merged list in the same frame.
    merged: RefCell<Option<Vec<DamageRegion>>>,
    /// Raw boxes accepted before the tracker declares the frame fully damaged.
    raw_limit: usize,
    full: bool,
    viewport: (u32, u32),
    scale: f32,
    cfg: MergeConfig,
}

impl DamageTracker {
    /// A fresh tracker for a `viewport` (physical px) at `scale` (logical→physical), merging per `cfg`.
    pub fn new(viewport: (u32, u32), scale: f32, cfg: MergeConfig) -> Self {
        DamageTracker {
            regions: Vec::new(),
            merged: RefCell::new(None),
            raw_limit: (cfg.max_regions.max(1) * RAW_LIMIT_FACTOR).clamp(64, 512),
            full: false,
            viewport,
            scale,
            cfg,
        }
    }

    /// Replace the viewport (e.g. after a resize). Does *not* itself mark full — the caller decides whether a
    /// resize damages everything (it usually does) and calls [`DamageTracker::invalidate_full`] accordingly.
    pub fn set_viewport(&mut self, width: u32, height: u32, scale: f32) {
        self.viewport = (width, height);
        self.scale = scale;
    }

    pub fn viewport(&self) -> (u32, u32) {
        self.viewport
    }

    /// The whole viewport as one region (used for the full-invalidation report and area maths).
    fn viewport_region(&self) -> DamageRegion {
        DamageRegion::new(0, 0, self.viewport.0 as i64, self.viewport.1 as i64)
    }

    /// How many raw boxes this tracker accepts before it gives up on granularity (for reporting/tests).
    pub fn raw_limit(&self) -> usize {
        self.raw_limit
    }

    /// Raw boxes recorded so far, before merging.
    pub fn raw_count(&self) -> usize {
        self.regions.len()
    }

    pub fn viewport_area(&self) -> u64 {
        self.viewport_region().area()
    }

    /// Invalidate the entire viewport. Sticky: the tracker reports full until [`DamageTracker::reset`].
    pub fn invalidate_full(&mut self) {
        self.full = true;
        self.regions.clear();
        self.merged.borrow_mut().take();
    }

    pub fn is_full(&self) -> bool {
        self.full
    }

    /// Nothing damaged — no pixels changed, so a frame may be a no-op.
    pub fn is_empty(&self) -> bool {
        !self.full && self.regions.iter().all(|r| r.is_empty())
    }

    /// Add one already-physical-pixel region, clipped to the viewport. Off-screen boxes are dropped. Once the
    /// tracker is full the call is a no-op.
    ///
    /// There is also an intake ceiling: past `raw_limit` boxes the damage is so fragmented that no partial
    /// plan could win, and merging that many boxes would cost more than the frame it is planning. The tracker
    /// then switches to [`DamageTracker::invalidate_full`], which is *always* correct — the scheduler simply
    /// answers [`crate::composition::PlanKind::Full`].
    pub fn add(&mut self, region: DamageRegion) {
        if self.full || region.is_empty() {
            return;
        }
        if let Some(clipped) = region.clip(self.viewport.0, self.viewport.1) {
            if !clipped.is_empty() {
                self.regions.push(clipped);
                self.merged.borrow_mut().take();
                if self.regions.len() >= self.raw_limit {
                    self.invalidate_full();
                }
            }
        }
    }

    /// Damage the physical box covered by a logical-pixel `rect` (a colour/text/resource change that keeps the
    /// node in place).
    pub fn add_rect(&mut self, rect: Rect) {
        self.add(DamageRegion::from_rect(rect, self.scale));
    }

    /// Damage *both* the old and new placement of a node that moved or resized: `A ∪ B` as two candidate
    /// boxes, so the vacated pixels are restored and the newly-covered pixels are drawn. Whether they end up
    /// one region or two is the merge step's decision, based on proximity and area blowup.
    pub fn add_geometry_change(&mut self, old: Rect, new: Rect) {
        self.add_rect(old);
        self.add_rect(new);
    }

    /// The merged, viewport-clipped damage list. When full, returns exactly the single viewport box.
    pub fn regions(&self) -> Vec<DamageRegion> {
        if self.full {
            return vec![self.viewport_region()];
        }
        let mut cache = self.merged.borrow_mut();
        if cache.is_none() {
            *cache = Some(merge(&self.regions, &self.cfg));
        }
        cache.as_deref().expect("merge result just stored").to_vec()
    }

    /// Total damaged area. For a full tracker this is the viewport area; otherwise it is the sum of merged
    /// region areas (merged regions are disjoint by construction, so this does not double-count).
    pub fn total_area(&self) -> u64 {
        if self.full {
            return self.viewport_area();
        }
        self.regions().iter().map(|r| r.area()).sum()
    }

    /// Damaged area as a fraction of the viewport (`0.0..=1.0`). A full tracker is `1.0`. Clamped so rounding
    /// in the summed-area path cannot report more than the whole screen.
    pub fn coverage(&self) -> f32 {
        let vp = self.viewport_area();
        if self.full {
            return 1.0;
        }
        if vp == 0 {
            return 0.0;
        }
        ((self.total_area() as f64 / vp as f64) as f32).clamp(0.0, 1.0)
    }

    /// Forget everything and return to the un-damaged state (call after the frame is presented).
    pub fn reset(&mut self) {
        self.regions.clear();
        self.merged.borrow_mut().take();
        self.full = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Rect, Size};

    fn tracker() -> DamageTracker {
        DamageTracker::new((200, 100), 1.0, MergeConfig::default())
    }

    #[test]
    fn a_fresh_tracker_is_empty() {
        let t = tracker();
        assert!(t.is_empty());
        assert!(!t.is_full());
        assert!(t.regions().is_empty());
        assert_eq!(t.total_area(), 0);
        assert_eq!(t.coverage(), 0.0);
    }

    #[test]
    fn adding_a_rect_registers_damage_and_coverage() {
        let mut t = tracker();
        t.add_rect(Rect::new(0.0, 0.0, 20.0, 10.0)); // 200 px at scale 1
        assert!(!t.is_empty());
        assert_eq!(t.total_area(), 200);
        // viewport is 200*100 = 20000
        assert!((t.coverage() - 200.0 / 20000.0).abs() < 1e-6);
    }

    #[test]
    fn offscreen_damage_is_clipped_away() {
        let mut t = tracker();
        t.add_rect(Rect::new(500.0, 500.0, 50.0, 50.0)); // beyond the 200x100 viewport
        assert!(t.is_empty(), "fully off-screen box must not register");
    }

    #[test]
    fn partial_offscreen_box_is_trimmed_to_viewport() {
        let mut t = tracker();
        // logical 190..240 in x → clipped to 190..200 = width 10, height 20 => 200 px
        t.add_rect(Rect::new(190.0, 10.0, 50.0, 20.0));
        assert_eq!(t.total_area(), 10 * 20);
        let regions = t.regions();
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].right(), 200);
    }

    #[test]
    fn geometry_change_damages_both_old_and_new() {
        let mut t = tracker();
        // Two 10x10 boxes far apart: both must be damaged (the vacated box included).
        t.add_geometry_change(
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Rect::new(100.0, 0.0, 10.0, 10.0),
        );
        let regions = t.regions();
        assert_eq!(regions.len(), 2, "distant old/new stay separate");
        assert_eq!(t.total_area(), 200);
    }

    #[test]
    fn full_invalidation_is_sticky_and_reports_viewport() {
        let mut t = tracker();
        t.add_rect(Rect::new(0.0, 0.0, 5.0, 5.0));
        t.invalidate_full();
        assert!(t.is_full());
        assert!(!t.is_empty());
        assert_eq!(t.coverage(), 1.0);
        assert_eq!(t.total_area(), 200 * 100);
        // Adding after full is a no-op.
        t.add_rect(Rect::new(0.0, 0.0, 100.0, 100.0));
        let regions = t.regions();
        assert_eq!(regions, vec![DamageRegion::new(0, 0, 200, 100)]);
    }

    #[test]
    fn reset_clears_state() {
        let mut t = tracker();
        t.add_rect(Rect::new(0.0, 0.0, 10.0, 10.0));
        t.invalidate_full();
        t.reset();
        assert!(t.is_empty());
        assert!(!t.is_full());
    }

    #[test]
    fn merged_answer_is_refreshed_after_each_mutation() {
        // The merged list is memoised for cheap repeated queries, so a new box must be visible on the next one.
        let mut t = tracker();
        t.add_rect(Rect::new(0.0, 0.0, 10.0, 10.0));
        assert_eq!(t.regions().len(), 1);
        assert_eq!(t.regions().len(), 1, "repeated queries agree");
        t.add_rect(Rect::new(100.0, 50.0, 10.0, 10.0));
        assert_eq!(
            t.regions().len(),
            2,
            "a later box must not be hidden by the cache"
        );
    }

    #[test]
    fn fragmented_damage_becomes_a_full_invalidation() {
        // Bounded work beats precision: once damage is too fragmented to merge economically the tracker
        // declares the whole frame dirty. The plan is coarser but still correct, and never quadratic.
        let cfg = MergeConfig {
            gap: 0,
            blowup: 1.0,
            max_regions: 8,
        };
        let mut t = DamageTracker::new((1000, 1000), 1.0, cfg);
        let limit = t.raw_limit();
        assert_eq!(limit, 64, "the ceiling is clamped to at least 64 boxes");
        for i in 0..limit {
            t.add_rect(Rect::new(i as f32 * 12.0, 0.0, 5.0, 5.0));
        }
        assert!(t.is_full(), "intake past the ceiling invalidates the frame");
        assert_eq!(t.raw_count(), 0);
        assert_eq!(t.coverage(), 1.0);
        assert_eq!(t.regions(), vec![DamageRegion::new(0, 0, 1000, 1000)]);
    }

    #[test]
    fn coverage_never_exceeds_one() {
        let mut t = DamageTracker::new((10, 10), 1.0, MergeConfig::default());
        // Flood many overlapping boxes; summed merged area is bounded by the viewport via disjoint merge.
        for i in 0..20 {
            t.add_rect(Rect::from_origin_size(
                dvr_core::Vec2::new(i as f32, i as f32),
                Size::new(10.0, 10.0),
            ));
        }
        assert!(t.coverage() <= 1.0);
    }
}
