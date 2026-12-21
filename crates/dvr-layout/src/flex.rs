//! Flexbox math — pure functions over prepared item descriptors.
//!
//! The engine ([`crate::LayoutEngine`]) measures children first, then hands their border-box base sizes and
//! resolved flex coefficients here; this module does only the axis arithmetic (free-space distribution,
//! justification, alignment, margins, gaps, min/max clamping) and returns positions relative to the container's
//! **content box**. Keeping it free of the scene/wgpu lets every rule be unit-tested in isolation.
//!
//! Model: border-box sizing, single line (no wrap), no `margin:auto`. Grow/shrink use a single proportional
//! pass with per-item clamping — deterministic and oscillation-free (leftover from a clamped item is not
//! re-spread, a deliberate, documented simplification).

use dvr_core::{Alignment, Justification, Size};

/// One flex item, expressed in the container's main/cross axes with base sizes already measured.
#[derive(Clone, Copy, Debug)]
pub struct FlexItemIn {
    /// Base border-box main size (flex-basis resolved, else intrinsic), before grow/shrink.
    pub base_main: f32,
    /// Base border-box cross size (intrinsic), before stretch.
    pub base_cross: f32,
    pub grow: f32,
    pub shrink: f32,
    pub min_main: f32,
    pub max_main: f32,
    pub min_cross: f32,
    pub max_cross: f32,
    pub margin_main_start: f32,
    pub margin_main_end: f32,
    pub margin_cross_start: f32,
    pub margin_cross_end: f32,
    /// Resolved cross alignment for this item (`align_self` fallen back to the container's `align`).
    pub align: Alignment,
}

/// A solved item: its final border-box sizes and its content-box-relative position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlexItemOut {
    pub main: f32,
    pub cross: f32,
    pub main_pos: f32,
    pub cross_pos: f32,
}

fn clamp(v: f32, min: f32, max: f32) -> f32 {
    if max < min { min } else { v.clamp(min, max) }
}

/// The container's content-box intrinsic size for `items` laid along main, given `gap`.
///
/// Main is the sum of outer base sizes plus gaps; cross is the largest outer base size (single line). Used by
/// the measure phase when the container's own main/cross size is `Auto`.
pub fn flex_intrinsic(items: &[FlexItemIn], gap: f32) -> Size {
    if items.is_empty() {
        return Size::ZERO;
    }
    let mut main = gap * (items.len() as f32 - 1.0);
    let mut cross = 0.0f32;
    for it in items {
        let outer_main = it.base_main + it.margin_main_start + it.margin_main_end;
        let outer_cross = it.base_cross + it.margin_cross_start + it.margin_cross_end;
        main += outer_main;
        cross = cross.max(outer_cross);
    }
    Size::new(main.max(0.0), cross.max(0.0))
}

/// Lay out `items` inside a container of the given content-box `area`.
///
/// `content_main` / `content_cross` are the inner (padding-subtracted) dimensions the items may fill. Returns
/// one [`FlexItemOut`] per input, in order, with content-box-relative positions. `rtl` reverses the main-axis
/// cursor so a row reads right-to-left.
pub fn flex_arrange(
    items: &[FlexItemIn],
    content_main: f32,
    content_cross: f32,
    gap: f32,
    justify: Justification,
    rtl: bool,
) -> Vec<FlexItemOut> {
    let n = items.len();
    if n == 0 {
        return Vec::new();
    }

    // 1. Resolve each item's main size: start from base, then absorb or shed free space.
    let mut mains: Vec<f32> = items
        .iter()
        .map(|it| clamp(it.base_main, it.min_main, it.max_main))
        .collect();
    let outer_sum = |mains: &[f32]| -> f32 {
        (0..n)
            .map(|i| mains[i] + items[i].margin_main_start + items[i].margin_main_end)
            .sum()
    };
    let gap_total = gap * (n as f32 - 1.0);
    let mut used: f32 = outer_sum(&mains) + gap_total;
    let free = content_main - used;

    if free > 0.0 {
        let grow_sum: f32 = items
            .iter()
            .map(|it| if it.grow > 0.0 { it.grow } else { 0.0 })
            .sum();
        if grow_sum > 0.0 {
            for i in 0..n {
                if items[i].grow > 0.0 {
                    let share = free * (items[i].grow / grow_sum);
                    mains[i] = clamp(mains[i] + share, items[i].min_main, items[i].max_main);
                }
            }
            used = outer_sum(&mains) + gap_total;
        }
    } else if free < 0.0 {
        let shrink_sum: f32 = items
            .iter()
            .map(|it| {
                if it.shrink > 0.0 {
                    it.shrink * it.base_main
                } else {
                    0.0
                }
            })
            .sum();
        if shrink_sum > 0.0 {
            let deficit = -free;
            for i in 0..n {
                let w = items[i].shrink * items[i].base_main;
                if w > 0.0 {
                    let reduce = deficit * (w / shrink_sum);
                    mains[i] = clamp(mains[i] - reduce, items[i].min_main, items[i].max_main);
                }
            }
            used = outer_sum(&mains) + gap_total;
        }
    }

    // 2. Justify: place the (possibly shorter) run along the main axis.
    let remaining = (content_main - used).max(0.0);
    let (start, extra) = match justify {
        Justification::Start => (0.0, 0.0),
        Justification::Center => (remaining / 2.0, 0.0),
        Justification::End => (remaining, 0.0),
        Justification::SpaceBetween => (
            0.0,
            if n > 1 {
                remaining / (n as f32 - 1.0)
            } else {
                0.0
            },
        ),
        Justification::SpaceAround => {
            let pad = remaining / n as f32;
            (pad, pad)
        }
        Justification::SpaceEvenly => {
            let sep = remaining / (n as f32 + 1.0);
            (sep, sep)
        }
    };

    // 3. Cross size/position, honouring stretch and per-item alignment.
    let mut cross_of = Vec::with_capacity(n);
    for it in items {
        let outer_cross_room =
            (content_cross - it.margin_cross_start - it.margin_cross_end).max(0.0);
        let cross = match it.align {
            Alignment::Stretch => clamp(outer_cross_room, it.min_cross, it.max_cross),
            _ => clamp(it.base_cross, it.min_cross, it.max_cross),
        };
        cross_of.push(cross);
    }

    let cross_pos = |i: usize| match items[i].align {
        Alignment::Stretch => items[i].margin_cross_start,
        Alignment::Start => items[i].margin_cross_start,
        Alignment::Center => {
            items[i].margin_cross_start
                + (content_cross
                    - cross_of[i]
                    - items[i].margin_cross_start
                    - items[i].margin_cross_end)
                    / 2.0
        }
        Alignment::End => content_cross - cross_of[i] - items[i].margin_cross_end,
    };

    // 4. Walk the main axis in logical order, then mirror the whole run for `rtl`.
    //
    // Laying out left-to-right and flipping coordinates is clearer (and margin-correct) than iterating in
    // reverse: an `rtl` line is the same run anchored to the far edge, so a `Start` line reads right-to-left.
    let mut outs = vec![
        FlexItemOut {
            main: 0.0,
            cross: 0.0,
            main_pos: 0.0,
            cross_pos: 0.0,
        };
        n
    ];
    let mut cursor = start;
    for i in 0..n {
        let it = &items[i];
        let left = cursor + it.margin_main_start;
        let main_pos = if rtl {
            (content_main - left - mains[i] - it.margin_main_end) + it.margin_main_end
        } else {
            left
        };
        outs[i] = FlexItemOut {
            main: mains[i],
            cross: cross_of[i],
            main_pos,
            cross_pos: cross_pos(i),
        };
        cursor += mains[i] + it.margin_main_start + it.margin_main_end + gap + extra;
    }
    outs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(base: f32) -> FlexItemIn {
        FlexItemIn {
            base_main: base,
            base_cross: 10.0,
            grow: 0.0,
            shrink: 1.0,
            min_main: 0.0,
            max_main: f32::MAX,
            min_cross: 0.0,
            max_cross: f32::MAX,
            margin_main_start: 0.0,
            margin_main_end: 0.0,
            margin_cross_start: 0.0,
            margin_cross_end: 0.0,
            align: Alignment::Start,
        }
    }

    #[test]
    fn intrinsic_sums_main_and_maxes_cross() {
        let items = vec![item(30.0), item(50.0)];
        let s = flex_intrinsic(&items, 10.0);
        assert_eq!(s.width, 30.0 + 50.0 + 10.0); // main sum + one gap
        assert_eq!(s.height, 10.0); // max cross
    }

    #[test]
    fn empty_items_yield_nothing() {
        assert_eq!(flex_intrinsic(&[], 8.0), Size::ZERO);
        assert!(flex_arrange(&[], 100.0, 40.0, 8.0, Justification::Start, false).is_empty());
    }

    #[test]
    fn grow_distributes_free_space_proportionally() {
        let mut a = item(0.0);
        a.grow = 1.0;
        let mut b = item(0.0);
        b.grow = 3.0;
        let out = flex_arrange(&[a, b], 400.0, 20.0, 0.0, Justification::Start, false);
        assert!((out[0].main - 100.0).abs() < 1e-3);
        assert!((out[1].main - 300.0).abs() < 1e-3);
        assert!((out[1].main_pos - 100.0).abs() < 1e-3);
    }

    #[test]
    fn shrink_respects_min() {
        let a = item(300.0); // base
        let mut b = item(300.0);
        b.shrink = 1.0;
        b.min_main = 250.0;
        // 600 base into 400 => shrink 200 total. Single proportional pass: each wants -100, but b clamps at 250.
        // The un-spread 50 (b could not give more) means the run overflows to 450 — the documented, oscillation-
        // free simplification. Assert min is honoured and a took its share rather than an exact-fit total.
        let out = flex_arrange(&[a, b], 400.0, 20.0, 0.0, Justification::Start, false);
        assert!(
            out[1].main >= 250.0 - 1e-3,
            "b must not go below its min: {}",
            out[1].main
        );
        assert!(
            (out[0].main - 200.0).abs() < 1e-3,
            "a absorbs its proportional share"
        );
        let total = out[0].main + out[1].main;
        assert!(
            (total - 450.0).abs() < 1e-3,
            "run overflows by the clamped remainder"
        );
    }

    #[test]
    fn justify_center_offsets_the_run() {
        let out = flex_arrange(
            &[item(100.0)],
            400.0,
            20.0,
            0.0,
            Justification::Center,
            false,
        );
        assert!((out[0].main_pos - 150.0).abs() < 1e-3);
    }

    #[test]
    fn space_between_pins_ends_and_spreads_middle() {
        let out = flex_arrange(
            &[item(50.0), item(50.0), item(50.0)],
            200.0,
            20.0,
            0.0,
            Justification::SpaceBetween,
            false,
        );
        assert!((out[0].main_pos - 0.0).abs() < 1e-3);
        // free = 200 - 150 = 50; two gaps of 25.
        assert!((out[1].main_pos - 75.0).abs() < 1e-3);
        assert!((out[2].main_pos - 150.0).abs() < 1e-3);
    }

    #[test]
    fn stretch_fills_cross_and_start_aligns_top() {
        let mut it = item(40.0);
        it.align = Alignment::Stretch;
        let out = flex_arrange(&[it], 200.0, 100.0, 0.0, Justification::Start, false);
        assert!((out[0].cross - 100.0).abs() < 1e-3);
        assert!((out[0].cross_pos - 0.0).abs() < 1e-3);
    }

    #[test]
    fn margins_offsets_and_rtl_reverses() {
        let mut it = item(50.0);
        it.margin_main_start = 10.0;
        let ltr = flex_arrange(
            &[item(50.0), it],
            200.0,
            20.0,
            0.0,
            Justification::Start,
            false,
        );
        assert!((ltr[1].main_pos - 60.0).abs() < 1e-3); // 50 + 10 margin
        let rtl = flex_arrange(
            &[item(50.0), item(80.0)],
            200.0,
            20.0,
            0.0,
            Justification::Start,
            true,
        );
        // In rtl the same run is anchored right: item0 (50) at 150, item1 (80) immediately left of it at 70.
        assert!((rtl[0].main_pos - 150.0).abs() < 1e-3);
        assert!((rtl[1].main_pos - 70.0).abs() < 1e-3);
    }
}
