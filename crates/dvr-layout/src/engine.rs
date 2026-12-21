//! The layout engine — a two-phase, GPU-independent measure/arrange pass over a [`dvr_scene::Scene`].
//!
//! This turns the declarative [`dvr_core::LayoutStyle`] vocabulary (which lives in `dvr-core` and is carried by
//! scene nodes) into concrete geometry. The engine keeps a private *mirror* of the scene — one [`FNode`] per
//! live node, recording the inputs it reads plus cached results — and advances it incrementally:
//!
//! * **measure** (top-down): resolve each node's border-box size against the space its parent offers, deriving
//!   `Auto` sizes from content (via the display algorithm; leaves fall back to their authored box).
//! * **arrange** (top-down again, with now-definite boxes): place every child, dispatching on the container's
//!   `display` — [`crate::flex`] line solving, [`crate::grid`] track solving, and out-of-flow
//!   [`PositionMode::Absolute`] inset placement. Block containers keep authored placement (see below).
//!
//! Neither phase names a GPU type; the whole pass runs headless and is unit-tested without a window.
//!
//! ## Backward compatibility with Milestone 2
//!
//! Flow positions are assigned *only* inside `Flex`/`Grid` containers and to `Absolute` children. A plain block
//! tree keeps every node's authored geometry (the engine emits no frame for it, so nothing is committed), so a
//! scene that declares no layout renders byte-for-byte as in Milestone 2. A flex/grid panel placed inside a
//! block still lays its children out relative to its own authored box.
//!
//! ## Incremental invalidation
//!
//! A node's fingerprint folds exactly the inputs the engine reads: its declared style, its authored content
//! size, its visibility, and its child id-set. When any change, the node is `self_dirty`, and dirtiness is
//! propagated *upward* as `subtree_dirty` so every ancestor re-arranges. A purely visual edit (colour, text,
//! opacity) changes none of those, so it triggers zero measure/arrange work — a re-run after such an edit
//! registers as cache hits. Resizing a child marks the ancestor chain dirty but leaves unrelated sibling
//! subtrees cache-hit, so only the path from the changed node to the root is recomputed.

use std::collections::{HashMap, HashSet};

use dvr_core::{
    Alignment, Dimension, Display, LayoutDirection, LayoutStyle, MainAxis, PositionMode, Size, Vec2,
};
use dvr_scene::{Node, NodeId, Scene};

use crate::flex::{self, FlexItemIn, FlexItemOut};
use crate::frame::ComputedLayout;
use crate::grid::{self, GridItemIn};
use crate::measurer::Measurer;

/// Why a layout pass did the work it did. Reported through [`LayoutStats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecalcReason {
    /// Nothing layout-relevant changed and the viewport is unchanged — the pass was served entirely from cache.
    #[default]
    Clean,
    /// The viewport (available root size) changed, so the whole tree could shift.
    Viewport,
    /// At least one node's declared [`LayoutStyle`] changed.
    Style,
    /// The tree's parent/child structure changed (add, remove, re-parent or reorder).
    Structure,
    /// A node's authored content size changed (an intrinsic-size signal).
    Content,
    /// A node's visibility changed.
    Visibility,
    /// The first layout of a scene (no prior mirror to diff against).
    Initial,
}

/// Instrumentation for a single [`LayoutEngine::layout`] pass.
///
/// `nodes_measured` / `nodes_arranged` count only *actual* work (a cache hit does not increment them), so the
/// numbers are honest evidence for the incremental claim rather than a restatement of the node count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutStats {
    pub nodes_measured: usize,
    pub nodes_arranged: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub passes: u64,
    pub reason: RecalcReason,
}

/// The engine's result: a parent-relative computed box per laid-out node, tagged with the scene revision and
/// per-node input fingerprints it was derived from, so [`commit`] can detect concurrent authored edits.
#[derive(Clone, Debug)]
pub struct LayoutOutput {
    frames: HashMap<NodeId, ComputedLayout>,
    /// Fingerprint of each node's layout *inputs* as read during the pass, keyed by id.
    inputs: HashMap<NodeId, u64>,
    scene_revision: u64,
    stats: LayoutStats,
}

impl LayoutOutput {
    /// The frame resolved for `id`, if the pass placed it.
    pub fn frame(&self, id: NodeId) -> Option<ComputedLayout> {
        self.frames.get(&id).copied()
    }
    /// All placed frames.
    pub fn frames(&self) -> &HashMap<NodeId, ComputedLayout> {
        &self.frames
    }
    pub fn stats(&self) -> LayoutStats {
        self.stats
    }
    pub fn scene_revision(&self) -> u64 {
        self.scene_revision
    }
}

/// The outcome of a [`commit`]: how many boxes were written and why any were skipped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommitReport {
    /// Nodes whose resolved box was written (assigned frames whose authored inputs were unchanged since measure).
    pub written: usize,
    /// Frames that were `assigned == false` (plain-block nodes keeping authored geometry), so skipped.
    pub skipped_unassigned: usize,
    /// Nodes skipped because they went stale or their authored layout inputs changed after the pass — a
    /// concurrent edit that the next pass will pick up correctly.
    pub skipped_stale: usize,
    /// Whether the scene revision still matched the pass (no mutations at all since [`LayoutEngine::layout`]).
    pub revision_matched: bool,
}

/// One mirrored node: the inputs the engine reads (so it can detect changes without touching the scene) plus the
/// cached outputs that make a re-run incremental.
struct FNode {
    style: LayoutStyle,
    /// Authored border-box size — the content hint for leaves and the box for pass-through placement.
    content: Size,
    visible: bool,
    children: Vec<NodeId>,
    /// Fingerprint over (style, content, visible, children) — the change detector.
    fp: u64,
    self_dirty: bool,
    subtree_dirty: bool,
    /// (available size the measurement used, resulting border-box size).
    measured: Option<(Size, Size)>,
    /// Border box at which children were last arranged (positions valid while the subtree stays clean).
    arranged: Option<Size>,
}

/// The persistent layout engine. Owns a mirror of the scene across passes so it can lay out incrementally.
pub struct LayoutEngine<M: Measurer = crate::measurer::AuthoredMeasurer> {
    nodes: HashMap<NodeId, FNode>,
    root: NodeId,
    /// Post-order node list (children before parents), rebuilt when the structure changes.
    order: Vec<NodeId>,
    order_valid: bool,
    viewport: Size,
    passes: u64,
    measurer: M,
    /// Scratch frames for the current pass (handed to the recursive helpers explicitly).
    frames: HashMap<NodeId, ComputedLayout>,
}

impl Default for LayoutEngine<crate::measurer::AuthoredMeasurer> {
    fn default() -> Self {
        LayoutEngine::new(crate::measurer::AuthoredMeasurer)
    }
}

impl LayoutEngine<crate::measurer::AuthoredMeasurer> {
    /// The default engine: leaves measure to their authored box (no text/GPU dependency).
    pub fn with_authored_sizes() -> LayoutEngine<crate::measurer::AuthoredMeasurer> {
        LayoutEngine::new(crate::measurer::AuthoredMeasurer)
    }
}

impl<M: Measurer> LayoutEngine<M> {
    /// A fresh engine with an injected intrinsic-size [`Measurer`].
    pub fn new(measurer: M) -> Self {
        LayoutEngine {
            nodes: HashMap::new(),
            root: NodeId::new(0, 0),
            order: Vec::new(),
            order_valid: false,
            viewport: Size::ZERO,
            passes: 0,
            measurer,
            frames: HashMap::new(),
        }
    }

    /// Run a layout pass over `scene` at `viewport`, returning the resolved frames and stats.
    ///
    /// This never mutates the scene; call [`commit`] to write the results back.
    pub fn layout(&mut self, scene: &Scene, viewport: Size) -> LayoutOutput {
        self.passes += 1;
        let mut stats = LayoutStats {
            passes: self.passes,
            ..Default::default()
        };
        let viewport_changed = viewport != self.viewport;
        self.viewport = viewport;
        stats.reason = self.sync(scene, viewport_changed);

        self.frames.clear();
        let root = scene.root();
        self.root = root;

        // Snapshot each node's input fingerprint *before* the pass so `commit` can detect authored edits.
        let inputs: HashMap<NodeId, u64> = self.nodes.iter().map(|(id, n)| (*id, n.fp)).collect();

        // Two phases, rooted at the scene root filling the exact viewport box (so a top-level container spans
        // the window). `arrange` drives `measure` over the descendants, so no separate root measure is needed.
        self.arrange(root, viewport, &mut stats);

        LayoutOutput {
            frames: std::mem::take(&mut self.frames),
            inputs,
            scene_revision: scene.revision(),
            stats,
        }
    }

    // ---- mirror synchronisation ----

    /// Refresh the mirror from the scene, classify what changed, and recompute `subtree_dirty`.
    fn sync(&mut self, scene: &Scene, viewport_changed: bool) -> RecalcReason {
        let first = self.nodes.is_empty();
        let mut changed_style = false;
        let mut changed_content = false;
        let mut changed_visible = false;
        let mut changed_structure = false;
        let mut seen: HashSet<NodeId> = HashSet::new();

        // Pre-order walk from the root (mirrors paint order) updating each visited node.
        let mut stack = vec![scene.root()];
        while let Some(id) = stack.pop() {
            let Ok(node) = scene.get(id) else { continue };
            seen.insert(id);
            let fp = fingerprint(node);
            match self.nodes.get_mut(&id) {
                Some(prev) => {
                    changed_style |= prev.style != node.layout;
                    changed_content |= prev.content != node.state.size;
                    changed_visible |= prev.visible != node.state.visible;
                    changed_structure |= prev.children.as_slice() != node.children();
                    prev.self_dirty = fp != prev.fp;
                    prev.fp = fp;
                    prev.style = node.layout.clone();
                    prev.content = node.state.size;
                    prev.visible = node.state.visible;
                    prev.children = node.children().to_vec();
                }
                None => {
                    changed_structure = true;
                    self.nodes.insert(
                        id,
                        FNode {
                            style: node.layout.clone(),
                            content: node.state.size,
                            visible: node.state.visible,
                            children: node.children().to_vec(),
                            fp,
                            self_dirty: true,
                            subtree_dirty: true,
                            measured: None,
                            arranged: None,
                        },
                    );
                }
            }
            for c in node.children().iter().rev() {
                stack.push(*c);
            }
        }

        // Drop mirrored nodes no longer reachable (removals); their parent already shows a children-set change.
        let stale: Vec<NodeId> = self
            .nodes
            .keys()
            .copied()
            .filter(|k| !seen.contains(k))
            .collect();
        if !stale.is_empty() {
            changed_structure = true;
            for k in stale {
                self.nodes.remove(&k);
            }
            self.order_valid = false;
        }

        if !self.order_valid || changed_structure || self.order.len() != self.nodes.len() {
            self.rebuild_order(scene);
            self.order_valid = true;
        }

        // Propagate dirtiness bottom-up over the post-order list (children precede parents).
        for id in self.order.iter() {
            let mut sub = self.nodes.get(id).map(|n| n.self_dirty).unwrap_or(false);
            if let Some(node) = self.nodes.get(id) {
                for c in &node.children {
                    if self.nodes.get(c).is_some_and(|n| n.subtree_dirty) {
                        sub = true;
                    }
                }
            }
            if let Some(n) = self.nodes.get_mut(id) {
                n.subtree_dirty = sub;
            }
        }

        if first {
            RecalcReason::Initial
        } else if viewport_changed {
            RecalcReason::Viewport
        } else if changed_structure {
            RecalcReason::Structure
        } else if changed_style {
            RecalcReason::Style
        } else if changed_content {
            RecalcReason::Content
        } else if changed_visible {
            RecalcReason::Visibility
        } else {
            RecalcReason::Clean
        }
    }

    /// Rebuild `order` as a post-order traversal (children before parents), rooted at the scene root.
    fn rebuild_order(&mut self, scene: &Scene) {
        let root = scene.root();
        self.root = root;
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut stack: Vec<(NodeId, bool)> = vec![(root, false)];
        let mut visited = HashSet::new();
        while let Some((id, entered)) = stack.pop() {
            if !self.nodes.contains_key(&id) {
                continue;
            }
            if entered {
                order.push(id);
                continue;
            }
            if !visited.insert(id) {
                continue; // guard against any unexpected cycle
            }
            stack.push((id, true));
            let children = self.nodes[&id].children.clone();
            for c in children.iter().rev() {
                stack.push((*c, false));
            }
        }
        self.order = order;
    }

    // ---- measure phase ----

    /// Compute and cache the border-box size of `id` given `avail` (the space offered to its border box).
    fn measure(&mut self, id: NodeId, avail: Size, stats: &mut LayoutStats) -> Size {
        let subtree_dirty = self.nodes.get(&id).is_some_and(|n| n.subtree_dirty);
        if !subtree_dirty {
            if let Some((a, s)) = self.nodes.get(&id).and_then(|n| n.measured) {
                if a == avail {
                    stats.cache_hits += 1;
                    return s;
                }
            }
        }
        stats.nodes_measured += 1;
        stats.cache_misses += 1;

        let (style, children, content) = {
            let node = &self.nodes[&id];
            (node.style.clone(), node.children.clone(), node.content)
        };

        if style.display == Display::None {
            self.nodes.get_mut(&id).unwrap().measured = Some((avail, Size::ZERO));
            return Size::ZERO;
        }

        let inner = content_area(&style, avail);
        let is_leaf = children.is_empty();

        // Measure each child within our content area.
        let mut child_size: HashMap<NodeId, Size> = HashMap::with_capacity(children.len());
        for c in &children {
            let cs = self.measure(*c, inner, stats);
            child_size.insert(*c, cs);
        }

        // Content-box intrinsic size (before our padding), per display.
        let (mut cw, mut ch) = if is_leaf {
            let m = self.measurer.measure(content, inner);
            (m.width, m.height)
        } else {
            match style.display {
                Display::Flex => {
                    let column = style.main_axis == MainAxis::Column;
                    let items = build_flex_items(
                        &children,
                        &child_size,
                        &self.nodes,
                        column,
                        0.0,
                        style.align,
                    );
                    let s = flex::flex_intrinsic(&items, style.gap);
                    orient(column, s)
                }
                Display::Grid => {
                    let items = build_grid_items(&children, &child_size, &self.nodes, style.align);
                    let s = grid::grid_intrinsic(
                        &style.template_cols,
                        &style.template_rows,
                        &items,
                        style.column_gap,
                        style.row_gap,
                    );
                    (s.width, s.height)
                }
                _ => {
                    // Block: width handled by the fill rule below; height stacks in-flow children.
                    let mut w = 0.0f32;
                    let mut h = 0.0f32;
                    for c in &children {
                        let st = &self.nodes[c].style;
                        if st.position == PositionMode::Absolute {
                            continue;
                        }
                        let cs = child_size[c];
                        w = w.max(cs.width + st.margin.horizontal());
                        h += cs.height + st.margin.vertical();
                    }
                    (w, h)
                }
            }
        };

        // Padding turns the content-box intrinsic into a border-box intrinsic.
        cw += style.padding.horizontal();
        ch += style.padding.vertical();

        // `Auto` width fills the offered width for block/grid containers (their children drive height).
        if matches!(style.width, Dimension::Auto)
            && !is_leaf
            && matches!(style.display, Display::Block | Display::Grid)
        {
            cw = avail.width;
        }

        let width = clamp_dim(
            style.width,
            avail.width,
            cw,
            style.min_width,
            style.max_width,
        );
        let height = clamp_dim(
            style.height,
            avail.height,
            ch,
            style.min_height,
            style.max_height,
        );
        let border = Size::new(width.max(0.0), height.max(0.0));
        self.nodes.get_mut(&id).unwrap().measured = Some((avail, border));
        border
    }

    // ---- arrange phase ----

    /// Arrange `id`'s children inside its definite `border` box, recursing. Skips clean, unchanged boxes.
    fn arrange(&mut self, id: NodeId, border: Size, stats: &mut LayoutStats) {
        let subtree_dirty = self.nodes.get(&id).is_some_and(|n| n.subtree_dirty);
        if !subtree_dirty && self.nodes.get(&id).and_then(|n| n.arranged) == Some(border) {
            stats.cache_hits += 1;
            return;
        }
        stats.nodes_arranged += 1;
        stats.cache_misses += 1;

        let style = self.nodes[&id].style.clone();
        let children = self.nodes[&id].children.clone();
        if style.display == Display::None {
            self.nodes.get_mut(&id).unwrap().arranged = Some(border);
            return;
        }
        let inner = content_area(&style, border);
        let content_origin = Vec2::new(style.padding.left, style.padding.top);

        // Re-measure children against the now-definite content area (cache-hits when unchanged).
        let mut child_size: HashMap<NodeId, Size> = HashMap::with_capacity(children.len());
        for c in &children {
            let cs = self.measure(*c, inner, stats);
            child_size.insert(*c, cs);
        }

        match style.display {
            Display::Flex => {
                self.arrange_flex(&style, &children, &child_size, inner, content_origin, stats)
            }
            Display::Grid => {
                self.arrange_grid(&style, &children, &child_size, inner, content_origin, stats)
            }
            _ => self.arrange_block(&children, &child_size, inner, content_origin, stats),
        }

        // Absolute children are placed the same way regardless of the parent's display.
        self.arrange_absolutes(&style, &children, inner, content_origin, stats);

        self.nodes.get_mut(&id).unwrap().arranged = Some(border);
    }

    /// Block container: in-flow children keep authored placement (no frame emitted → not committed), but we
    /// still recurse so a nested `Flex`/`Grid` inside one of them lays out within its authored box.
    fn arrange_block(
        &mut self,
        children: &[NodeId],
        child_size: &HashMap<NodeId, Size>,
        _inner: Size,
        _content_origin: Vec2,
        stats: &mut LayoutStats,
    ) {
        for c in children {
            let st = &self.nodes[c].style;
            if st.position == PositionMode::Absolute {
                continue; // placed by the absolutes pass
            }
            // Keep the authored box; the frame stays unassigned so nothing is committed.
            let box_size = child_size[c];
            self.arrange(*c, box_size, stats);
        }
    }

    fn arrange_flex(
        &mut self,
        style: &LayoutStyle,
        children: &[NodeId],
        child_size: &HashMap<NodeId, Size>,
        inner: Size,
        content_origin: Vec2,
        stats: &mut LayoutStats,
    ) {
        let column = style.main_axis == MainAxis::Column;
        let rtl = !column && style.direction == LayoutDirection::Rtl;
        let flow: Vec<NodeId> = children
            .iter()
            .copied()
            .filter(|c| self.nodes[c].style.position != PositionMode::Absolute)
            .collect();
        let content_main = if column { inner.height } else { inner.width };
        let items = build_flex_items(
            &flow,
            child_size,
            &self.nodes,
            column,
            content_main,
            style.align,
        );
        let content_cross = if column { inner.width } else { inner.height };
        let outs: Vec<FlexItemOut> = flex::flex_arrange(
            &items,
            content_main,
            content_cross,
            style.gap,
            style.justify,
            rtl,
        );

        for (i, c) in flow.iter().enumerate() {
            let o = outs[i];
            let size = if column {
                Size::new(o.cross, o.main)
            } else {
                Size::new(o.main, o.cross)
            };
            // flex_arrange already folds start-margins into main_pos / cross_pos.
            let origin = if column {
                Vec2::new(
                    content_origin.x + o.cross_pos,
                    content_origin.y + o.main_pos,
                )
            } else {
                Vec2::new(
                    content_origin.x + o.main_pos,
                    content_origin.y + o.cross_pos,
                )
            };
            self.set_frame(*c, origin, size);
            self.arrange(*c, size, stats);
        }
    }

    fn arrange_grid(
        &mut self,
        style: &LayoutStyle,
        children: &[NodeId],
        child_size: &HashMap<NodeId, Size>,
        inner: Size,
        content_origin: Vec2,
        stats: &mut LayoutStats,
    ) {
        let flow: Vec<NodeId> = children
            .iter()
            .copied()
            .filter(|c| self.nodes[c].style.position != PositionMode::Absolute)
            .collect();
        let items = build_grid_items(&flow, child_size, &self.nodes, style.align);
        let outs = grid::grid_arrange(
            &style.template_cols,
            &style.template_rows,
            &items,
            style.column_gap,
            style.row_gap,
            inner.width,
            inner.height,
        );
        for (i, c) in flow.iter().enumerate() {
            let o = outs[i];
            let size = Size::new(o.width, o.height);
            // grid_arrange already folds margins into x / y.
            let origin = content_origin + Vec2::new(o.x, o.y);
            self.set_frame(*c, origin, size);
            self.arrange(*c, size, stats);
        }
    }

    /// Place every `PositionMode::Absolute` child of `id` against `id`'s padding box by its insets.
    fn arrange_absolutes(
        &mut self,
        parent_style: &LayoutStyle,
        children: &[NodeId],
        inner: Size,
        content_origin: Vec2,
        stats: &mut LayoutStats,
    ) {
        let rtl = parent_style.direction == LayoutDirection::Rtl;
        for c in children {
            let st = self.nodes[c].style.clone();
            if st.position != PositionMode::Absolute {
                continue;
            }
            let hint = self.nodes[c].content;
            let mut w = clamp_dim(
                st.width,
                inner.width,
                hint.width,
                st.min_width,
                st.max_width,
            );
            let mut h = clamp_dim(
                st.height,
                inner.height,
                hint.height,
                st.min_height,
                st.max_height,
            );

            // Horizontal: left wins, then right (with rtl), then a left+right stretch on auto width.
            let mut x = content_origin.x + if rtl { st.margin.right } else { st.margin.left };
            match (st.inset_left, st.inset_right) {
                (Some(l), Some(r)) => {
                    x = content_origin.x + l;
                    if matches!(st.width, Dimension::Auto) {
                        w = (inner.width - l - r).max(0.0);
                    }
                }
                (Some(l), None) => x = content_origin.x + l,
                (None, Some(r)) => x = content_origin.x + (inner.width - r - w),
                (None, None) => {}
            }
            // Vertical: top wins, then bottom, then a top+bottom stretch on auto height.
            let mut y = content_origin.y + st.margin.top;
            match (st.inset_top, st.inset_bottom) {
                (Some(t), Some(b)) => {
                    y = content_origin.y + t;
                    if matches!(st.height, Dimension::Auto) {
                        h = (inner.height - t - b).max(0.0);
                    }
                }
                (Some(t), None) => y = content_origin.y + t,
                (None, Some(b)) => y = content_origin.y + (inner.height - b - h),
                (None, None) => {}
            }
            let size = Size::new(w.max(0.0), h.max(0.0));
            self.set_frame(*c, Vec2::new(x, y), size);
            self.arrange(*c, size, stats);
        }
    }

    /// Record a child's parent-relative, assigned frame.
    fn set_frame(&mut self, id: NodeId, origin: Vec2, size: Size) {
        self.frames.insert(id, ComputedLayout::placed(origin, size));
    }
}

/// Compute the padding-subtracted content area from a node's style and offered border size.
fn content_area(style: &LayoutStyle, border: Size) -> Size {
    Size::new(
        (border.width - style.padding.horizontal()).max(0.0),
        (border.height - style.padding.vertical()).max(0.0),
    )
}

/// Resolve one axis: explicit pixels/percent win; `Auto` uses the content-derived `auto_value`; then clamp.
fn clamp_dim(
    dim: Dimension,
    avail: f32,
    auto_value: f32,
    min: Option<f32>,
    max: Option<f32>,
) -> f32 {
    let base = match dim {
        Dimension::Pixels(p) => p,
        Dimension::Percent(x) => avail * x / 100.0,
        Dimension::Auto => auto_value,
    };
    let mut v = base.max(0.0);
    if let Some(mn) = min {
        v = v.max(mn);
    }
    if let Some(mx) = max {
        v = v.min(mx);
    }
    v
}

/// Map a flex result `(main, cross)` onto `(width, height)` for the container axis.
fn orient(column: bool, main_cross: Size) -> (f32, f32) {
    if column {
        (main_cross.height, main_cross.width)
    } else {
        (main_cross.width, main_cross.height)
    }
}

/// Build prepared flex items from mirrored nodes and their measured border sizes, oriented to the axis.
fn build_flex_items(
    flow: &[NodeId],
    sizes: &HashMap<NodeId, Size>,
    nodes: &HashMap<NodeId, FNode>,
    column: bool,
    content_main: f32,
    container_align: Alignment,
) -> Vec<FlexItemIn> {
    flow.iter()
        .map(|id| {
            let st = &nodes[id].style;
            let s = sizes[id];
            let measured_main = if column { s.height } else { s.width };
            let measured_cross = if column { s.width } else { s.height };
            // flex-basis, when definite, overrides the measured main size as the base.
            let base_main = match st.flex.basis {
                Dimension::Auto => measured_main,
                Dimension::Pixels(p) => p,
                Dimension::Percent(x) => content_main * x / 100.0,
            };
            FlexItemIn {
                base_main,
                base_cross: measured_cross,
                grow: st.flex.grow,
                shrink: st.flex.shrink,
                min_main: pick(st.min_width, st.min_height, column).unwrap_or(0.0),
                max_main: pick(st.max_width, st.max_height, column).unwrap_or(f32::MAX),
                min_cross: pick(st.min_height, st.min_width, column).unwrap_or(0.0),
                max_cross: pick(st.max_height, st.max_width, column).unwrap_or(f32::MAX),
                margin_main_start: if column {
                    st.margin.top
                } else {
                    st.margin.left
                },
                margin_main_end: if column {
                    st.margin.bottom
                } else {
                    st.margin.right
                },
                margin_cross_start: if column {
                    st.margin.left
                } else {
                    st.margin.top
                },
                margin_cross_end: if column {
                    st.margin.right
                } else {
                    st.margin.bottom
                },
                align: st.align_self.unwrap_or(container_align),
            }
        })
        .collect()
}

/// Choose the relevant min/max for an axis: `row` (column == false) uses width, else height.
fn pick(width: Option<f32>, height: Option<f32>, column: bool) -> Option<f32> {
    if column { height } else { width }
}

/// Build prepared grid items from mirrored nodes and their measured border sizes.
fn build_grid_items(
    flow: &[NodeId],
    sizes: &HashMap<NodeId, Size>,
    nodes: &HashMap<NodeId, FNode>,
    container_align: Alignment,
) -> Vec<GridItemIn> {
    flow.iter()
        .map(|id| {
            let st = &nodes[id].style;
            let s = sizes[id];
            GridItemIn {
                intrinsic_w: s.width,
                intrinsic_h: s.height,
                min_w: st.min_width.unwrap_or(0.0),
                max_w: st.max_width.unwrap_or(f32::MAX),
                min_h: st.min_height.unwrap_or(0.0),
                max_h: st.max_height.unwrap_or(f32::MAX),
                margin: st.margin,
                col: st.placement.col,
                row: st.placement.row,
                col_span: st.placement.col_span.max(1),
                row_span: st.placement.row_span.max(1),
                justify: st.align_self.unwrap_or(container_align),
                align: st.align_self.unwrap_or(container_align),
            }
        })
        .collect()
}

/// FNV-1a over the layout-relevant inputs of a node. Colour, text and opacity are deliberately *excluded* so a
/// purely visual edit never invalidates layout.
fn fingerprint(node: &Node) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |b: u64| {
        h ^= b;
        h = h.wrapping_mul(0x100_0000_01b3);
    };
    let f = |v: f32| v.to_bits() as u64;
    mix(f(node.state.size.width));
    mix(f(node.state.size.height));
    mix(node.state.visible as u64);
    for c in node.children() {
        mix(c.index() as u64);
        mix(c.generation() as u64);
    }
    mix(style_hash(&node.layout));
    h
}

/// A compact, allocation-free hash of a [`LayoutStyle`]'s numeric and enum fields.
fn style_hash(s: &LayoutStyle) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |b: u64| {
        h ^= b;
        h = h.wrapping_mul(0x100_0000_01b3);
    };
    let f = |v: f32| v.to_bits() as u64;
    let dim = |d: Dimension| match d {
        Dimension::Auto => 0u64,
        Dimension::Pixels(v) => 1 << 62 | (f(v) & 0x3fff_ffff_ffff_ffff),
        Dimension::Percent(v) => 2 << 62 | (f(v) & 0x3fff_ffff_ffff_ffff),
    };
    mix(dim(s.width));
    mix(dim(s.height));
    mix(f(s.min_width.unwrap_or(f32::NAN)));
    mix(f(s.max_width.unwrap_or(f32::NAN)));
    mix(f(s.min_height.unwrap_or(f32::NAN)));
    mix(f(s.max_height.unwrap_or(f32::NAN)));
    for e in [s.margin, s.padding] {
        mix(f(e.left));
        mix(f(e.top));
        mix(f(e.right));
        mix(f(e.bottom));
    }
    mix(f(s.gap));
    mix(f(s.row_gap));
    mix(f(s.column_gap));
    mix(f(s.flex.grow));
    mix(f(s.flex.shrink));
    mix(dim(s.flex.basis));
    for v in [s.inset_left, s.inset_top, s.inset_right, s.inset_bottom] {
        mix(f(v.unwrap_or(f32::NAN)));
    }
    let disp = match s.display {
        Display::Block => 0u64,
        Display::Flex => 1,
        Display::Grid => 2,
        Display::None => 3,
    };
    let align_self = s.align_self.map(|a| a as u64).unwrap_or(9);
    mix(disp
        | ((s.position as u64) << 8)
        | ((s.main_axis as u64) << 16)
        | ((s.justify as u64) << 24)
        | ((s.align as u64) << 32)
        | (align_self << 40)
        | ((s.direction as u64) << 48));
    use dvr_core::TrackSize;
    for t in s.template_cols.iter().chain(s.template_rows.iter()) {
        let track = match t {
            TrackSize::Auto => 0u64,
            TrackSize::Fixed(v) => 1 << 62 | (f(*v) & 0x3fff_ffff_ffff_ffff),
            TrackSize::Percent(v) => 2 << 62 | (f(*v) & 0x3fff_ffff_ffff_ffff),
            TrackSize::Fr(v) => 3 << 62 | (f(*v) & 0x3fff_ffff_ffff_ffff),
        };
        mix(track);
    }
    mix(s.placement.col.map(|v| v as u64).unwrap_or(u64::MAX));
    mix(s.placement.row.map(|v| v as u64).unwrap_or(u64::MAX));
    mix(s.placement.col_span as u64);
    mix(s.placement.row_span as u64);
    h
}

/// Write resolved boxes back into the scene so subsequent snapshots carry computed geometry.
///
/// **Safe-commit strategy.** Only `assigned` frames are written, and only for nodes whose *authored* layout
/// inputs still match what the pass measured (per-node fingerprint). A node edited between the layout pass and
/// this commit is skipped (`skipped_stale`) rather than clobbered — its authored fields are never touched here
/// (`Scene::set_resolved` writes only the separate `resolved` slot), so no authored mutation is ever lost.
/// `revision_matched` records whether the scene advanced at all in the interim.
pub fn commit(scene: &mut Scene, output: &LayoutOutput) -> CommitReport {
    let mut report = CommitReport {
        revision_matched: scene.revision() == output.scene_revision,
        ..Default::default()
    };
    // Deterministic iteration (by node index) for reproducible commit effects.
    let mut ids: Vec<NodeId> = output.frames.keys().copied().collect();
    ids.sort_by_key(|id| (id.index(), id.generation()));
    for id in ids {
        let frame = output.frames[&id];
        if !frame.assigned {
            report.skipped_unassigned += 1;
            continue;
        }
        let current_fp = match scene.get(id) {
            Ok(node) => fingerprint(node),
            Err(_) => {
                report.skipped_stale += 1;
                continue;
            }
        };
        if output.inputs.get(&id) != Some(&current_fp) {
            report.skipped_stale += 1;
            continue;
        }
        match scene.set_resolved(id, frame.origin, frame.size) {
            Ok(()) => report.written += 1,
            Err(_) => report.skipped_stale += 1,
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Alignment, Color, Edges, TrackSize, Vec2};
    use dvr_scene::{NodeKind, VisualState};

    fn vs(x: f32, y: f32, w: f32, h: f32) -> VisualState {
        VisualState::at(Vec2::new(x, y), Size::new(w, h))
    }
    fn blk() -> NodeKind {
        NodeKind::Rectangle {
            color: Color::BLACK,
        }
    }
    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-2
    }
    fn near_size(s: Size, w: f32, h: f32) -> bool {
        near(s.width, w) && near(s.height, h)
    }
    fn near_origin(o: Vec2, x: f32, y: f32) -> bool {
        near(o.x, x) && near(o.y, y)
    }

    fn eng() -> LayoutEngine<crate::measurer::AuthoredMeasurer> {
        LayoutEngine::with_authored_sizes()
    }

    #[test]
    fn absolute_places_by_insets() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut st = LayoutStyle::absolute();
        st.inset_left = Some(10.0);
        st.inset_top = Some(20.0);
        st.width = Dimension::px(100.0);
        st.height = Dimension::px(50.0);
        let a = scene
            .create_node_with_layout(root, blk(), vs(0.0, 0.0, 1.0, 1.0), st)
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        let f = out.frame(a).unwrap();
        assert!(f.assigned);
        assert!(near_origin(f.origin, 10.0, 20.0), "got {:?}", f.origin);
        assert!(near_size(f.size, 100.0, 50.0));
    }

    #[test]
    fn absolute_right_bottom_insets_anchor_to_far_edges() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut st = LayoutStyle::absolute();
        st.inset_right = Some(40.0);
        st.inset_bottom = Some(30.0);
        st.width = Dimension::px(100.0);
        st.height = Dimension::px(50.0);
        let a = scene
            .create_node_with_layout(root, blk(), vs(0.0, 0.0, 1.0, 1.0), st)
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        let f = out.frame(a).unwrap();
        // x = 400 - right(40) - width(100) = 260 ; y = 200 - 30 - 50 = 120
        assert!(near_origin(f.origin, 260.0, 120.0), "got {:?}", f.origin);
    }

    #[test]
    fn fixed_flex_row_lays_children_side_by_side() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut rs = LayoutStyle::row();
        rs.align = Alignment::Start; // no cross stretch, keep authored heights
        scene.set_layout(root, rs).unwrap();
        let c1 = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 100.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let c2 = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 100.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        assert!(near_origin(out.frame(c1).unwrap().origin, 0.0, 0.0));
        assert!(near_origin(out.frame(c2).unwrap().origin, 100.0, 0.0));
        assert!(near_size(out.frame(c1).unwrap().size, 100.0, 50.0));
    }

    #[test]
    fn flex_grow_distributes_free_space() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut rs = LayoutStyle::row();
        rs.align = Alignment::Start;
        scene.set_layout(root, rs).unwrap();
        let mut gs = LayoutStyle::default();
        gs.flex.grow = 1.0;
        let a = scene
            .create_node_with_layout(root, blk(), vs(0.0, 0.0, 0.0, 40.0), gs.clone())
            .unwrap();
        let b = scene
            .create_node_with_layout(root, blk(), vs(0.0, 0.0, 0.0, 40.0), gs)
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        assert!(near_size(out.frame(a).unwrap().size, 200.0, 40.0));
        assert!(near_origin(out.frame(b).unwrap().origin, 200.0, 0.0));
    }

    #[test]
    fn flex_justify_center_offsets_the_run() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut rs = LayoutStyle::row();
        rs.align = Alignment::Start;
        rs.justify = dvr_core::Justification::Center;
        scene.set_layout(root, rs).unwrap();
        let a = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 100.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        assert!(near_origin(out.frame(a).unwrap().origin, 150.0, 0.0));
    }

    #[test]
    fn flex_column_stacks_vertically() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut rs = LayoutStyle::column();
        rs.align = Alignment::Start;
        scene.set_layout(root, rs).unwrap();
        let a = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 50.0, 100.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let b = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 50.0, 100.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(200.0, 400.0));
        assert!(near_origin(out.frame(a).unwrap().origin, 0.0, 0.0));
        assert!(near_origin(out.frame(b).unwrap().origin, 0.0, 100.0));
        assert!(near_size(out.frame(a).unwrap().size, 50.0, 100.0));
    }

    #[test]
    fn padding_offsets_the_content_box() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut rs = LayoutStyle::row();
        rs.align = Alignment::Start;
        rs.padding = Edges::all(10.0);
        scene.set_layout(root, rs).unwrap();
        let a = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 50.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(200.0, 100.0));
        assert!(near_origin(out.frame(a).unwrap().origin, 10.0, 10.0));
    }

    #[test]
    fn grid_fr_columns_split_the_width() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut rs = LayoutStyle::grid();
        rs.template_cols = vec![TrackSize::Fr(1.0), TrackSize::Fr(1.0)];
        rs.template_rows = vec![TrackSize::Fr(1.0)];
        scene.set_layout(root, rs).unwrap();
        let a = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 10.0, 10.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let b = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 10.0, 10.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        assert!(near_size(out.frame(a).unwrap().size, 200.0, 200.0));
        assert!(near_origin(out.frame(b).unwrap().origin, 200.0, 0.0));
    }

    #[test]
    fn percentage_dimensions_resolve_against_the_container() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut rs = LayoutStyle::row();
        rs.align = Alignment::Start;
        scene.set_layout(root, rs).unwrap();
        let cs = LayoutStyle {
            width: Dimension::pct(50.0),
            height: Dimension::pct(50.0),
            align_self: Some(Alignment::Start), // do not stretch, keep the percentage height
            ..Default::default()
        };
        let a = scene
            .create_node_with_layout(root, blk(), vs(0.0, 0.0, 0.0, 0.0), cs)
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        assert!(
            near_size(out.frame(a).unwrap().size, 200.0, 100.0),
            "got {:?}",
            out.frame(a).unwrap().size
        );
    }

    #[test]
    fn max_width_clamps_a_grown_item() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut rs = LayoutStyle::row();
        rs.align = Alignment::Start;
        scene.set_layout(root, rs).unwrap();
        let cs = LayoutStyle {
            max_width: Some(150.0),
            ..Default::default()
        };
        let a = scene
            .create_node_with_layout(root, blk(), vs(0.0, 0.0, 300.0, 40.0), cs)
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        assert!(
            near(out.frame(a).unwrap().size.width, 150.0),
            "clamped width"
        );
    }

    #[test]
    fn empty_container_reports_zero_size_but_does_not_panic() {
        let mut scene = Scene::new();
        let root = scene.root();
        scene.set_layout(root, LayoutStyle::row()).unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        assert!(out.frames().is_empty());
    }

    #[test]
    fn invisible_child_still_occupies_flow() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut rs = LayoutStyle::row();
        rs.align = Alignment::Start;
        scene.set_layout(root, rs).unwrap();
        let a = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 100.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        scene.update_visibility(a, false).unwrap();
        let b = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 100.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        // `a` is hidden (display unchanged) so it still reserves its 100px slot; `b` starts at 100.
        assert!(out.frame(a).is_some());
        assert!(near_origin(out.frame(b).unwrap().origin, 100.0, 0.0));
    }

    #[test]
    fn nested_flex_lays_out_within_its_own_box() {
        let mut scene = Scene::new();
        let root = scene.root();
        let mut rs = LayoutStyle::row();
        rs.align = Alignment::Start;
        scene.set_layout(root, rs).unwrap();
        let mut inner = LayoutStyle::column();
        inner.align = Alignment::Start;
        let c = scene
            .create_node_with_layout(root, blk(), vs(0.0, 0.0, 60.0, 40.0), inner)
            .unwrap();
        let k1 = scene
            .create_node_with_layout(c, blk(), vs(0.0, 0.0, 60.0, 20.0), LayoutStyle::default())
            .unwrap();
        let k2 = scene
            .create_node_with_layout(c, blk(), vs(0.0, 0.0, 60.0, 20.0), LayoutStyle::default())
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        // Container `c` sits at the row origin; its children stack inside it relative to `c`.
        assert!(near_origin(out.frame(c).unwrap().origin, 0.0, 0.0));
        assert!(near_origin(out.frame(k1).unwrap().origin, 0.0, 0.0));
        assert!(near_origin(out.frame(k2).unwrap().origin, 0.0, 20.0));
    }

    #[test]
    fn block_tree_commits_nothing_and_matches_authored() {
        // Regression guard for Milestone 2: a plain block scene is laid out but nothing is committed, so the
        // snapshot keeps authored geometry exactly.
        let mut scene = Scene::new();
        let root = scene.root();
        let a = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(37.0, 11.0, 40.0, 25.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let before = scene.world_rect(a).unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        let report = commit(&mut scene, &out);
        assert_eq!(report.written, 0);
        let after = scene.world_rect(a).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn color_change_triggers_no_layout_work() {
        let mut scene = Scene::new();
        let root = scene.root();
        scene.set_layout(root, LayoutStyle::row()).unwrap();
        let a = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 100.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let mut e = eng();
        let first = e.layout(&scene, Size::new(400.0, 200.0));
        assert!(first.stats().nodes_arranged > 0);
        let _ = a;
        // A purely visual edit (colour) is not a layout input.
        scene.update_appearance(a, Color::WHITE).unwrap();
        let second = e.layout(&scene, Size::new(400.0, 200.0));
        assert_eq!(second.stats().reason, RecalcReason::Clean);
        assert_eq!(second.stats().nodes_measured, 0);
        assert_eq!(second.stats().nodes_arranged, 0);
        assert!(second.stats().cache_hits > 0);
    }

    #[test]
    fn clean_repass_is_fully_cached() {
        let mut scene = Scene::new();
        let root = scene.root();
        scene.set_layout(root, LayoutStyle::row()).unwrap();
        scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 100.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        commit(&mut scene, &out);
        let again = e.layout(&scene, Size::new(400.0, 200.0));
        assert_eq!(again.stats().reason, RecalcReason::Clean);
        assert_eq!(again.stats().nodes_measured, 0);
        assert_eq!(again.stats().nodes_arranged, 0);
    }

    #[test]
    fn resize_invalidates_the_ancestor_chain() {
        let mut scene = Scene::new();
        let root = scene.root();
        scene.set_layout(root, LayoutStyle::row()).unwrap();
        let a = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 100.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let b = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 100.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let mut e = eng();
        let first = e.layout(&scene, Size::new(400.0, 200.0));
        commit(&mut scene, &first);
        assert!(near_origin(first.frame(b).unwrap().origin, 100.0, 0.0));
        // Widen `a`; `b` must shift right, so the pass recomputes the row.
        scene.update_size(a, Size::new(150.0, 50.0)).unwrap();
        let second = e.layout(&scene, Size::new(400.0, 200.0));
        assert_eq!(second.stats().reason, RecalcReason::Content);
        assert!(second.stats().nodes_measured > 0);
        assert!(near_origin(second.frame(b).unwrap().origin, 150.0, 0.0));
    }

    #[test]
    fn viewport_change_reports_viewport_reason() {
        let mut scene = Scene::new();
        let root = scene.root();
        scene.set_layout(root, LayoutStyle::row()).unwrap();
        let a = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 100.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let mut e = eng();
        e.layout(&scene, Size::new(400.0, 200.0));
        let resized = e.layout(&scene, Size::new(800.0, 600.0));
        assert_eq!(resized.stats().reason, RecalcReason::Viewport);
        let _ = a;
    }

    #[test]
    fn scene_mutation_during_layout_is_not_clobbered() {
        let mut scene = Scene::new();
        let root = scene.root();
        scene.set_layout(root, LayoutStyle::row()).unwrap();
        let a = scene
            .create_node_with_layout(
                root,
                blk(),
                vs(0.0, 0.0, 100.0, 50.0),
                LayoutStyle::default(),
            )
            .unwrap();
        let mut e = eng();
        let out = e.layout(&scene, Size::new(400.0, 200.0));
        // An authored layout input changes after the pass but before commit.
        scene.update_size(a, Size::new(120.0, 50.0)).unwrap();
        let report = commit(&mut scene, &out);
        assert!(!report.revision_matched);
        assert!(
            report.skipped_stale >= 1,
            "the edited node is skipped, not clobbered"
        );
        // The authored size survives; the next pass sees the new size.
        assert!(near(scene.size(a).unwrap().width, 120.0));
    }
}
