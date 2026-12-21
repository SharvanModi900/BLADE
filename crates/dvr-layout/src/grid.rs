//! Grid math — track sizing and item placement, pure over prepared descriptors.
//!
//! Supports explicit fixed / `fr` / percentage / auto tracks on both axes, independent row and column gaps,
//! explicit item placement (0-based line + span) and row-major auto-placement into any cell left free, creating
//! implicit `Auto` tracks when items fall outside the declared lattice.
//!
//! Documented limits (see `DVR_MILESTONE_3.md`): `Auto` track sizing uses single-span items only — an item that
//! spans several `Auto` tracks contributes its size split evenly across them, which is a reasonable first pass
//! but not the full CSS algorithm. There is no dense packing, named lines, or `subgrid`. The goal is a
//! predictable, deterministic grid that covers real UI needs without turning DVR into a CSS clone.

use dvr_core::{Alignment, Edges, TrackSize};

/// One grid item, prepared by the engine: its measured intrinsic box and where it wants to sit.
#[derive(Clone, Copy, Debug)]
pub struct GridItemIn {
    pub intrinsic_w: f32,
    pub intrinsic_h: f32,
    pub min_w: f32,
    pub max_w: f32,
    pub min_h: f32,
    pub max_h: f32,
    pub margin: Edges,
    /// Explicit 0-based column line, or `None` to auto-place.
    pub col: Option<u16>,
    /// Explicit 0-based row line, or `None` to auto-place.
    pub row: Option<u16>,
    pub col_span: u16,
    pub row_span: u16,
    /// Horizontal fill behaviour within the cell.
    pub justify: Alignment,
    /// Vertical fill behaviour within the cell.
    pub align: Alignment,
}

/// A resolved item box: content-box-relative origin and border-box size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridItemOut {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

fn clamp(v: f32, min: f32, max: f32) -> f32 {
    if max < min { min } else { v.clamp(min, max) }
}

/// The intrinsic (content-box) size a grid needs to hold its items — sum of non-`fr` track bases plus gaps.
///
/// Used when the grid's own width/height is `Auto`. `fr` tracks contribute nothing intrinsic.
pub fn grid_intrinsic(
    cols: &[TrackSize],
    rows: &[TrackSize],
    items: &[GridItemIn],
    column_gap: f32,
    row_gap: f32,
) -> dvr_core::Size {
    let (placements, n_cols, n_rows) = resolve_placements(items, cols.len(), rows.len());
    let col_base = |t: &TrackSize| match t {
        TrackSize::Fixed(v) => *v,
        TrackSize::Percent(_) => 0.0, // not intrinsic (needs a resolved container)
        TrackSize::Auto | TrackSize::Fr(_) => 0.0,
    };
    // Auto tracks take the largest single-span item that lands in them.
    let mut col_sizes = vec![0.0f32; n_cols];
    let mut row_sizes = vec![0.0f32; n_rows];
    for (i, p) in placements.iter().enumerate() {
        let it = &items[i];
        let w = it.intrinsic_w + it.margin.horizontal();
        let h = it.intrinsic_h + it.margin.vertical();
        if p.col_span == 1
            && (p.col as usize) < n_cols
            && matches!(cols.get(p.col as usize), Some(TrackSize::Auto) | None)
        {
            col_sizes[p.col as usize] = col_sizes[p.col as usize].max(w);
        }
        if p.row_span == 1
            && (p.row as usize) < n_rows
            && matches!(rows.get(p.row as usize), Some(TrackSize::Auto) | None)
        {
            row_sizes[p.row as usize] = row_sizes[p.row as usize].max(h);
        }
    }
    let width = (0..n_cols)
        .map(|c| col_base(cols.get(c).unwrap_or(&TrackSize::Auto)).max(col_sizes[c]))
        .sum::<f32>()
        + column_gap * (n_cols.saturating_sub(1)) as f32;
    let height = (0..n_rows)
        .map(|r| row_base(rows.get(r).unwrap_or(&TrackSize::Auto)).max(row_sizes[r]))
        .sum::<f32>()
        + row_gap * (n_rows.saturating_sub(1)) as f32;
    dvr_core::Size::new(width.max(0.0), height.max(0.0))
}

fn row_base(t: &TrackSize) -> f32 {
    match t {
        TrackSize::Fixed(v) => *v,
        _ => 0.0,
    }
}

/// Lay out a grid of content-box size `(box_w, box_h)`.
///
/// Returns one [`GridItemOut`] per input item (same order). Track sizing resolves fixed/percentage/auto bases,
/// then distributes the leftover among `fr` tracks; items are stretched to their cell (minus margins) when the
///ir `justify`/`align` is `Stretch`, else centred/aligned at their intrinsic size.
pub fn grid_arrange(
    cols: &[TrackSize],
    rows: &[TrackSize],
    items: &[GridItemIn],
    column_gap: f32,
    row_gap: f32,
    box_w: f32,
    box_h: f32,
) -> Vec<GridItemOut> {
    if items.is_empty() {
        return Vec::new();
    }
    let (placements, n_cols, n_rows) = resolve_placements(items, cols.len(), rows.len());
    let col_tracks = pad_tracks(cols, n_cols);
    let row_tracks = pad_tracks(rows, n_rows);

    let col_sizes = solve_axis(&col_tracks, items, &placements, true, box_w, column_gap);
    let row_sizes = solve_axis(&row_tracks, items, &placements, false, box_h, row_gap);

    // Track start offsets (prefix sums + gaps).
    let col_off = offsets(&col_sizes, column_gap);
    let row_off = offsets(&row_sizes, row_gap);

    let mut out = Vec::with_capacity(items.len());
    for (i, p) in placements.iter().enumerate() {
        let it = &items[i];
        let cell_w = span_extent(
            &col_sizes,
            &col_off,
            column_gap,
            p.col as usize,
            p.col_span as usize,
        );
        let cell_h = span_extent(
            &row_sizes,
            &row_off,
            row_gap,
            p.row as usize,
            p.row_span as usize,
        );
        let room_w = (cell_w - it.margin.horizontal()).max(0.0);
        let room_h = (cell_h - it.margin.vertical()).max(0.0);
        let w = match it.justify {
            Alignment::Stretch => clamp(room_w, it.min_w, it.max_w),
            _ => clamp(it.intrinsic_w, it.min_w, it.max_w),
        };
        let h = match it.align {
            Alignment::Stretch => clamp(room_h, it.min_h, it.max_h),
            _ => clamp(it.intrinsic_h, it.min_h, it.max_h),
        };
        let x = col_off[p.col as usize] + it.margin.left + align_offset(it.justify, room_w, w);
        let y = row_off[p.row as usize] + it.margin.top + align_offset(it.align, room_h, h);
        out.push(GridItemOut {
            x,
            y,
            width: w,
            height: h,
        });
    }
    out
}

/// Where an item sits inside its cell room once stretch has not already filled it.
fn align_offset(align: Alignment, room: f32, size: f32) -> f32 {
    match align {
        Alignment::Stretch | Alignment::Start => 0.0,
        Alignment::Center => (room - size) / 2.0,
        Alignment::End => room - size,
    }
}

fn pad_tracks(declared: &[TrackSize], count: usize) -> Vec<TrackSize> {
    let mut t = declared.to_vec();
    t.resize(count, TrackSize::Auto);
    t
}

/// Resolve one axis's track sizes to concrete pixels given the box size and gap.
fn solve_axis(
    tracks: &[TrackSize],
    items: &[GridItemIn],
    placements: &[Cell],
    horizontal: bool,
    box_size: f32,
    gap: f32,
) -> Vec<f32> {
    let n = tracks.len();
    let gap_total = gap * (n.saturating_sub(1)) as f32;
    let mut sizes = vec![0.0f32; n];
    let mut fr_total = 0.0f32;

    // Non-fr bases: fixed / percent now; auto from single-span items; fr deferred.
    for (idx, t) in tracks.iter().enumerate() {
        match t {
            TrackSize::Fixed(v) => sizes[idx] = *v,
            TrackSize::Percent(p) => sizes[idx] = box_size * p / 100.0,
            TrackSize::Fr(f) => fr_total += f,
            TrackSize::Auto => {
                let mut best = 0.0f32;
                for (i, p) in placements.iter().enumerate() {
                    let line = if horizontal { p.col } else { p.row } as usize;
                    let span = if horizontal { p.col_span } else { p.row_span } as usize;
                    let outer = {
                        let it = &items[i];
                        if horizontal {
                            it.intrinsic_w + it.margin.horizontal()
                        } else {
                            it.intrinsic_h + it.margin.vertical()
                        }
                    };
                    if span == 1 && line == idx {
                        best = best.max(outer);
                    }
                }
                sizes[idx] = best;
            }
        }
    }

    if fr_total > 0.0 {
        let used: f32 = sizes.iter().sum::<f32>() + gap_total;
        let leftover = (box_size - used).max(0.0);
        for (idx, t) in tracks.iter().enumerate() {
            if let TrackSize::Fr(f) = t {
                sizes[idx] = leftover * (f / fr_total);
            }
        }
    }
    sizes
}

fn offsets(sizes: &[f32], gap: f32) -> Vec<f32> {
    let mut off = Vec::with_capacity(sizes.len());
    let mut acc = 0.0f32;
    for s in sizes {
        off.push(acc);
        acc += s + gap;
    }
    off
}

/// The distance across `span` tracks starting at `start`. `offs` already encodes the gaps between tracks, so a
/// span is simply the last track's far edge minus the first track's start.
fn span_extent(sizes: &[f32], offs: &[f32], _gap: f32, start: usize, span: usize) -> f32 {
    let last = (start + span)
        .saturating_sub(1)
        .min(sizes.len().saturating_sub(1));
    let from = offs.get(start).copied().unwrap_or(0.0);
    let to_end = offs.get(last).copied().unwrap_or(0.0) + sizes.get(last).copied().unwrap_or(0.0);
    (to_end - from).max(0.0)
}

/// A resolved cell assignment for one item.
#[derive(Clone, Copy, Debug)]
struct Cell {
    row: u16,
    col: u16,
    row_span: u16,
    col_span: u16,
}

/// Assign every item a `(row, col)` cell.
///
/// Explicitly placed items (row and/or col given) are honoured first; the rest auto-place row-major into the
/// next free cell that fits their span. The lattice grows to fit. Returns the cells plus the resulting column
/// and row counts.
fn resolve_placements(
    items: &[GridItemIn],
    decl_cols: usize,
    decl_rows: usize,
) -> (Vec<Cell>, usize, usize) {
    let mut occupied: std::collections::HashSet<(u16, u16)> = std::collections::HashSet::new();
    let mut cells = vec![
        Cell {
            row: 0,
            col: 0,
            row_span: 1,
            col_span: 1
        };
        items.len()
    ];
    let mut max_col = decl_cols as i32 - 1;
    let mut max_row = decl_rows as i32 - 1;

    // Pass 1: fully explicit items.
    let mut cursor_row: u16 = 0;
    for (i, it) in items.iter().enumerate() {
        let cspan = it.col_span.max(1);
        let rspan = it.row_span.max(1);
        if let (Some(r), Some(c)) = (it.row, it.col) {
            cells[i] = Cell {
                row: r,
                col: c,
                row_span: rspan,
                col_span: cspan,
            };
            mark(&mut occupied, r, c, rspan, cspan);
            max_col = max_col.max(c as i32 + cspan as i32 - 1);
            max_row = max_row.max(r as i32 + rspan as i32 - 1);
        }
    }

    // Pass 2: everything else auto-places row-major from the cursor.
    let cols_hint = if decl_cols == 0 {
        items.len().max(1)
    } else {
        decl_cols
    };
    for (i, it) in items.iter().enumerate() {
        if it.row.is_some() && it.col.is_some() {
            continue; // already placed
        }
        let cspan = it.col_span.max(1);
        let rspan = it.row_span.max(1);
        let (r, c) = if let Some(r) = it.row {
            // fixed row, find first free column in that row
            let mut c = 0u16;
            while collides(&occupied, r, c, rspan, cspan) {
                c += 1;
            }
            (r, c)
        } else {
            // free cursor scan
            let mut r = cursor_row;
            let mut c = 0u16;
            loop {
                if !collides(&occupied, r, c, rspan, cspan)
                    && (c as usize) + cspan as usize <= cols_hint.max(c as usize + cspan as usize)
                {
                    break;
                }
                c += 1;
                if c as usize + cspan as usize > cols_hint
                    && !collides(&occupied, r, c, rspan, cspan)
                {
                    break;
                }
                if c >= cols_hint as u16 + 4 {
                    // wrap to next row to guarantee progress on sparse lattices
                    r += 1;
                    c = 0;
                }
            }
            cursor_row = r;
            (r, c)
        };
        cells[i] = Cell {
            row: r,
            col: c,
            row_span: rspan,
            col_span: cspan,
        };
        mark(&mut occupied, r, c, rspan, cspan);
        max_col = max_col.max(c as i32 + cspan as i32 - 1);
        max_row = max_row.max(r as i32 + rspan as i32 - 1);
    }

    (
        cells,
        (max_col + 1).max(1) as usize,
        (max_row + 1).max(1) as usize,
    )
}

fn mark(
    set: &mut std::collections::HashSet<(u16, u16)>,
    row: u16,
    col: u16,
    rspan: u16,
    cspan: u16,
) {
    for r in row..row + rspan {
        for c in col..col + cspan {
            set.insert((r, c));
        }
    }
}

fn collides(
    set: &std::collections::HashSet<(u16, u16)>,
    row: u16,
    col: u16,
    rspan: u16,
    cspan: u16,
) -> bool {
    (row..row + rspan).any(|r| (col..col + cspan).any(|c| set.contains(&(r, c))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gi(col: Option<u16>, row: Option<u16>, cw: u16, rh: u16) -> GridItemIn {
        GridItemIn {
            intrinsic_w: 10.0,
            intrinsic_h: 10.0,
            min_w: 0.0,
            max_w: f32::MAX,
            min_h: 0.0,
            max_h: f32::MAX,
            margin: Edges::ZERO,
            col,
            row,
            col_span: cw,
            row_span: rh,
            justify: Alignment::Stretch,
            align: Alignment::Stretch,
        }
    }

    #[test]
    fn equal_fr_columns_fill_the_box() {
        let cols = vec![TrackSize::Fr(1.0), TrackSize::Fr(1.0)];
        let items = vec![gi(None, None, 1, 1), gi(None, None, 1, 1)];
        let out = grid_arrange(&cols, &[TrackSize::Auto], &items, 0.0, 0.0, 200.0, 50.0);
        assert!((out[0].width - 100.0).abs() < 1e-3);
        assert!((out[1].x - 100.0).abs() < 1e-3);
        assert!((out[1].width - 100.0).abs() < 1e-3);
    }

    #[test]
    fn fixed_and_fr_mix_leaves_fr_the_remainder() {
        let cols = vec![TrackSize::Fixed(50.0), TrackSize::Fr(1.0)];
        let items = vec![gi(None, None, 1, 1), gi(None, None, 1, 1)];
        let out = grid_arrange(&cols, &[TrackSize::Auto], &items, 0.0, 0.0, 250.0, 50.0);
        assert!((out[0].width - 50.0).abs() < 1e-3);
        assert!((out[1].width - 200.0).abs() < 1e-3);
    }

    #[test]
    fn gaps_shift_offsets() {
        let cols = vec![TrackSize::Fixed(100.0), TrackSize::Fixed(100.0)];
        let items = vec![gi(None, None, 1, 1), gi(None, None, 1, 1)];
        let out = grid_arrange(&cols, &[TrackSize::Auto], &items, 20.0, 0.0, 220.0, 50.0);
        assert!((out[1].x - 120.0).abs() < 1e-3); // 100 + 20 gap
    }

    #[test]
    fn column_span_widens_across_tracks_and_gaps() {
        let cols = vec![TrackSize::Fixed(100.0), TrackSize::Fixed(100.0)];
        let items = vec![gi(Some(0), Some(0), 2, 1)]; // spans both columns
        let out = grid_arrange(&cols, &[TrackSize::Auto], &items, 20.0, 0.0, 220.0, 50.0);
        assert!((out[0].width - 220.0).abs() < 1e-3); // 100 + 20 + 100
    }

    #[test]
    fn explicit_placement_wins_over_order() {
        let cols = vec![TrackSize::Fixed(50.0), TrackSize::Fixed(50.0)];
        let rows = vec![TrackSize::Fixed(30.0), TrackSize::Fixed(30.0)];
        // Put an item at (row 1, col 0) explicitly, then auto-place the rest.
        let items = vec![gi(Some(0), Some(1), 1, 1), gi(None, None, 1, 1)];
        let out = grid_arrange(&cols, &rows, &items, 0.0, 0.0, 100.0, 60.0);
        // explicit item is at col0,row1 => x=0,y=30
        assert!((out[0].x - 0.0).abs() < 1e-3 && (out[0].y - 30.0).abs() < 1e-3);
        // auto item lands at the first free cell (row0,col0)
        assert!((out[1].x - 0.0).abs() < 1e-3 && (out[1].y - 0.0).abs() < 1e-3);
    }

    #[test]
    fn intrinsic_sums_fixed_tracks() {
        let cols = vec![TrackSize::Fixed(80.0), TrackSize::Fixed(20.0)];
        let items = vec![gi(None, None, 1, 1), gi(None, None, 1, 1)];
        let s = grid_intrinsic(&cols, &[TrackSize::Auto], &items, 10.0, 0.0);
        assert_eq!(s.width, 80.0 + 20.0 + 10.0);
    }
}
