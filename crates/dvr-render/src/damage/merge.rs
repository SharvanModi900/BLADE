//! Turning a raw pile of damaged boxes into a compact, non-fragmented list.
//!
//! Every changed node contributes a box (see [`crate::change`]); naively that is one scissor per change, and
//! a frame with fifty edits would issue fifty tiny draws. Merging pays for itself only up to a point — glue
//! two distant regions together and you redraw the whole strip between them, which is *more* work, not less.
//! So the strategy here is deliberately cost-aware:
//!
//! 1. **Proximity merge** — combine two regions when, after growing each by `gap` pixels, they touch, *and*
//!    the union's area stays within `blowup × (sum of the two areas)`. The area guard is what stops two
//!    diagonally-offset boxes from being fused into one large rectangle full of untouched, empty centre.
//! 2. **Bounded coalescing** — if the surviving count still exceeds `max_regions`, fuse neighbouring pairs
//!    until the list fits. Because the list is kept sorted by position, an adjacent pair is already a
//!    spatially cheap merge, and halving the list each pass costs linear total work.
//!
//! The result is sorted and idempotent: merging an already-merged list changes nothing.
//!
//! Both passes run over a list bounded by [`crate::damage::DamageTracker`]'s raw-box ceiling, which exists
//! because a whole-scene invalidation produces one box per node — `examples/incremental_bench.rs` moves 400
//! tiles at 1 000 nodes and the tracker converts that into a single viewport region rather than letting the
//! merger chew through thousands of boxes. Past that ceiling the frame becomes a full redraw, which is both
//! faster and identical in output.

use crate::damage::region::DamageRegion;

/// Tuning knobs for [`merge`]. The defaults are conservative: merge obvious neighbours, never a giant box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MergeConfig {
    /// Two regions merge when, grown outward by `gap` pixels, they touch. `0` merges only true overlaps.
    pub gap: i32,
    /// Reject a merge whose union area exceeds `sum_of_areas × blowup`. `>= 1.0`; larger merges more eagerly.
    pub blowup: f64,
    /// Ceiling on surviving region count. Past it, spatially adjacent pairs are force-merged until the list fits.
    pub max_regions: usize,
}

impl Default for MergeConfig {
    fn default() -> Self {
        MergeConfig {
            gap: 8,
            blowup: 1.6,
            max_regions: 32,
        }
    }
}

/// The area a merge would produce, used by the blow-up guard.
fn union_area(a: DamageRegion, b: DamageRegion) -> u64 {
    a.union(b).area()
}

/// Whether two regions should be fused under `cfg`: they must be within `gap` *and* the union must not blow
/// up the covered area beyond the budget.
fn want_merge(a: DamageRegion, b: DamageRegion, cfg: MergeConfig) -> bool {
    if !a.expanded(cfg.gap).intersects(b) {
        return false;
    }
    let sum = a.area() + b.area();
    // Two boxes that overlap contribute little new area; the guard only bites on diagonal/near misses.
    union_area(a, b) as f64 <= sum as f64 * cfg.blowup
}

/// Merge `input` into a compact list per [`MergeConfig`]. Empties are dropped; output is sorted and stable.
pub fn merge(input: &[DamageRegion], cfg: &MergeConfig) -> Vec<DamageRegion> {
    let mut rs: Vec<DamageRegion> = input.iter().copied().filter(|r| !r.is_empty()).collect();
    if rs.len() <= 1 {
        return rs;
    }

    // Normalise order first so both the greedy pass and the final list are deterministic for equal inputs.
    rs.sort_by_key(|r| (r.y, r.x, r.width, r.height));
    rs.dedup();

    // Pass 1 — cost-aware proximity merging, in sweeps. Each sweep fuses every absorbable pair into its
    // lower-indexed partner; sweeping repeats until a whole pass changes nothing, which is the same fixed
    // point as restarting after every single fuse but costs a handful of O(n²) passes instead of O(n³).
    loop {
        let mut fused = false;
        let mut i = 0;
        while i < rs.len() {
            let mut j = i + 1;
            while j < rs.len() {
                if want_merge(rs[i], rs[j], *cfg) {
                    let merged = rs[i].union(rs[j]);
                    rs[i] = merged;
                    rs.remove(j);
                    fused = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
        if !fused {
            break;
        }
    }

    // Pass 2 — hard bound: coalesce adjacent (i.e. spatially neighbouring, since the list is sorted) pairs
    // until the count fits. Halving per pass keeps this linear in the input, where repeatedly searching for
    // the globally cheapest pair would be quadratic per fusion. `max_regions` is clamped to >= 1 so a caller
    // that passes 0 still gets one merged box rather than an infinite loop.
    let cap = cfg.max_regions.max(1);
    while rs.len() > cap {
        let mut next = Vec::with_capacity(rs.len().div_ceil(2));
        let mut i = 0;
        while i < rs.len() {
            if i + 1 < rs.len() {
                next.push(rs[i].union(rs[i + 1]));
                i += 2;
            } else {
                next.push(rs[i]);
                i += 1;
            }
        }
        rs = next;
        // Re-normalise so the next pass still pairs spatial neighbours and the result stays deterministic.
        rs.sort_by_key(|r| (r.y, r.x, r.width, r.height));
    }

    rs.sort_by_key(|r| (r.y, r.x));
    rs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: u32, h: u32) -> DamageRegion {
        DamageRegion {
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn empties_are_dropped() {
        let out = merge(
            &[r(0, 0, 0, 0), r(5, 5, 10, 10), DamageRegion::EMPTY],
            &MergeConfig::default(),
        );
        assert_eq!(out, vec![r(5, 5, 10, 10)]);
    }

    #[test]
    fn overlapping_regions_become_one_union() {
        let out = merge(&[r(0, 0, 10, 10), r(5, 5, 10, 10)], &MergeConfig::default());
        assert_eq!(out, vec![r(0, 0, 15, 15)]);
    }

    #[test]
    fn nearby_regions_merge_within_gap() {
        // Two 10x10 boxes 2px apart horizontally; gap default is 8, so they fuse.
        let cfg = MergeConfig {
            gap: 8,
            blowup: 3.0,
            max_regions: 32,
        };
        let out = merge(&[r(0, 0, 10, 10), r(12, 0, 10, 10)], &cfg);
        assert_eq!(out.len(), 1, "2px gap < 8px merge gap");
    }

    #[test]
    fn far_apart_regions_stay_separate() {
        let out = merge(
            &[r(0, 0, 10, 10), r(500, 500, 10, 10)],
            &MergeConfig::default(),
        );
        assert_eq!(out, vec![r(0, 0, 10, 10), r(500, 500, 10, 10)]);
    }

    #[test]
    fn blowup_guard_blocks_diagonal_merge() {
        // Two small boxes sit diagonally so they are within a large gap of each other, but their union would
        // cover a big empty centre (area 1600 vs 200 combined): the blowup guard vetoes the merge.
        let cfg = MergeConfig {
            gap: 25,
            blowup: 1.6,
            max_regions: 32,
        };
        let out = merge(&[r(0, 0, 10, 10), r(30, 30, 10, 10)], &cfg);
        assert_eq!(
            out.len(),
            2,
            "union would cover a large empty centre; blowup vetoes it"
        );
    }

    #[test]
    fn count_is_capped_by_coalescing_neighbours() {
        // Six scattered 1x1 dots, none within gap; cap of 2 forces coalescing down to 2 boxes.
        let cfg = MergeConfig {
            gap: 0,
            blowup: 1.0,
            max_regions: 2,
        };
        let dots = [
            r(0, 0, 1, 1),
            r(1000, 0, 1, 1),
            r(0, 1000, 1, 1),
            r(1000, 1000, 1, 1),
            r(500, 500, 1, 1),
            r(2000, 2000, 1, 1),
        ];
        let out = merge(&dots, &cfg);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn merge_is_idempotent() {
        let input = [r(0, 0, 10, 10), r(6, 6, 10, 10), r(400, 400, 8, 8)];
        let once = merge(&input, &MergeConfig::default());
        let twice = merge(&once, &MergeConfig::default());
        assert_eq!(once, twice);
    }

    #[test]
    fn output_is_sorted_reading_order() {
        let out = merge(
            &[r(200, 10, 5, 5), r(0, 20, 5, 5), r(0, 0, 5, 5)],
            &MergeConfig::default(),
        );
        // sorted by (y, x): (0,0), (200,10), (0,20)
        assert_eq!(out, vec![r(0, 0, 5, 5), r(200, 10, 5, 5), r(0, 20, 5, 5)]);
    }
}
