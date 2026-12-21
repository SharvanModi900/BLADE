//! The scene: an arena of nodes, the hierarchy that orders them, and the validated mutation engine.
//!
//! Storage is a flat [`Vec<Slot>`] arena plus a free list — chosen over `Box`/`Rc` graphs so that (a) nodes
//! are contiguous and cheap to iterate for snapshots, (b) ownership stays in one owner (the `Scene`) with no
//! reference cycles or `RefCell` aliasing, and (c) `NodeId` generation counts make stale handles detectable.
//! The hierarchy (parent + ordered children) is stored inside each node; every edge operation is validated
//! against cycles, staleness and duplicates before it commits.
//!
//! Mutations follow **validate-then-commit**: an operation either fully applies (bumping the target's
//! `version`, the scene `revision`, and the relevant [`DirtyFlags`]) or returns a [`SceneError`] having
//! changed nothing.

use std::collections::HashSet;

use dvr_core::{Color, LayoutStyle, Rect, Size, Vec2};

use crate::dirty::DirtyFlags;
use crate::error::{SceneError, SceneResult};
use crate::id::NodeId;
use crate::node::Interaction;
use crate::node::{Node, NodeKind, ResolvedGeom, ResourceId, Transform, VisualState, new_node};
use crate::snapshot::{Paint, SceneSnapshot, SnapshotNode};

/// One arena cell: a node or, after removal, a vacancy with a bumped generation.
#[derive(Debug)]
struct Slot {
    generation: u32,
    node: Option<Node>,
}

/// The persistent semantic scene.
#[derive(Debug)]
pub struct Scene {
    slots: Vec<Slot>,
    free: Vec<u32>,
    root: NodeId,
    revision: u64,
    /// Indices of live nodes with outstanding dirty flags. Kept so change retrieval is proportional to what
    /// changed, not to the whole scene.
    dirty: HashSet<u32>,
}

impl Scene {
    /// A scene whose root is an invisible-content-free [`NodeKind::Container`] filling no area. The root always
    /// exists and can never be removed or re-parented; applications hang their nodes off it.
    pub fn new() -> Self {
        let root_id = NodeId::new(0, 0);
        let root = new_node(root_id, NodeKind::Container, VisualState::default());
        Scene {
            slots: vec![Slot {
                generation: 0,
                node: Some(root),
            }],
            free: Vec::new(),
            root: root_id,
            revision: 0,
            dirty: HashSet::new(),
        }
    }

    pub fn root(&self) -> NodeId {
        self.root
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Number of live nodes (including the root).
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|s| s.node.is_some()).count()
    }
    pub fn is_empty(&self) -> bool {
        // Never truly empty — the root always lives. Kept for API symmetry with `len`.
        false
    }

    // ---- Identity & lookup ----

    /// Whether `id` currently addresses a live node: its slot is in range, occupied, and still at the
    /// generation the id carries. This is the stale-reference detector.
    pub fn is_live(&self, id: NodeId) -> bool {
        match self.slots.get(id.index() as usize) {
            Some(s) => s.node.is_some() && s.generation == id.generation(),
            None => false,
        }
    }

    /// Borrow a live node, or [`SceneError::Stale`] if the handle no longer resolves.
    pub fn get(&self, id: NodeId) -> SceneResult<&Node> {
        self.slots
            .get(id.index() as usize)
            .and_then(|s| {
                if s.generation == id.generation() {
                    s.node.as_ref()
                } else {
                    None
                }
            })
            .ok_or(SceneError::Stale(id))
    }

    fn get_mut(&mut self, id: NodeId) -> SceneResult<&mut Node> {
        let slot = self
            .slots
            .get_mut(id.index() as usize)
            .ok_or(SceneError::Stale(id))?;
        if slot.generation != id.generation() {
            return Err(SceneError::Stale(id));
        }
        slot.node.as_mut().ok_or(SceneError::Stale(id))
    }

    /// A read-only iterator over every live node's id (unordered; for scans, not traversal).
    pub fn live_ids(&self) -> Vec<NodeId> {
        (0..self.slots.len() as u32)
            .filter_map(|i| {
                let s = &self.slots[i as usize];
                s.node.as_ref().map(|_| NodeId::new(i, s.generation))
            })
            .collect()
    }

    // ---- Slot allocation ----

    fn alloc_slot(&mut self) -> NodeId {
        if let Some(index) = self.free.pop() {
            let generation = self.slots[index as usize].generation;
            NodeId::new(index, generation)
        } else {
            let index = self.slots.len() as u32;
            self.slots.push(Slot {
                generation: 0,
                node: None,
            });
            NodeId::new(index, 0)
        }
    }

    /// Free a slot: drop the node, bump the generation so any lingering id goes stale, and recycle the index.
    fn free_slot(&mut self, id: NodeId) {
        let slot = &mut self.slots[id.index() as usize];
        slot.node = None;
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(id.index());
        self.dirty.remove(&id.index());
    }

    // ---- Dirty bookkeeping ----

    fn mark(&mut self, id: NodeId, flags: DirtyFlags) {
        if flags.is_empty() {
            return;
        }
        let index = id.index() as usize;
        if let Some(node) = self.slots[index].node.as_mut() {
            if node.id != id {
                return;
            }
            node.dirty |= flags;
            self.dirty.insert(id.index());
        }
    }

    /// Set `flags` on `id` and every node in its subtree (a geometry change moves everything below it).
    fn mark_subtree(&mut self, id: NodeId, flags: DirtyFlags) {
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            let index = cur.index() as usize;
            if let Some(node) = self.slots.get(index).and_then(|s| s.node.as_ref()) {
                if node.id != cur {
                    continue; // stale edge; ignore
                }
                stack.extend(node.children.iter().copied());
            }
            self.mark(cur, flags);
        }
    }

    fn bump(&mut self, id: NodeId) {
        if let Some(node) = self.slots[id.index() as usize].node.as_mut() {
            node.version += 1;
        }
    }

    // ---- Mutation engine ----

    /// Create `kind` in `state` as a child of `parent`, returning its fresh id.
    ///
    /// Validates the parent is live and the state/kind are well-formed **before** allocating, so a refused
    /// create leaves the arena untouched. The new node starts fully dirty (never yet rendered); the parent is
    /// marked hierarchy-dirty.
    pub fn create_node(
        &mut self,
        parent: NodeId,
        kind: NodeKind,
        state: VisualState,
    ) -> SceneResult<NodeId> {
        if !self.is_live(parent) {
            return Err(SceneError::InvalidParent(parent));
        }
        state
            .validate()
            .map_err(SceneError::Invalid)
            .and_then(|_| kind.validate().map_err(SceneError::Invalid))?;

        let id = self.alloc_slot();
        let node = new_node(id, kind, state);
        self.slots[id.index() as usize].node = Some(node);
        // Attach and mark. Parent is live (checked above).
        let pindex = parent.index() as usize;
        self.slots[pindex]
            .node
            .as_mut()
            .expect("parent live")
            .children
            .push(id);
        self.slots[id.index() as usize]
            .node
            .as_mut()
            .expect("just set")
            .parent = Some(parent);
        self.mark(parent, DirtyFlags::HIERARCHY | DirtyFlags::PAINT);
        self.mark(id, DirtyFlags::all());
        self.revision += 1;
        Ok(id)
    }

    /// Convenience: create directly under the root.
    pub fn add(&mut self, kind: NodeKind, state: VisualState) -> SceneResult<NodeId> {
        let root = self.root;
        self.create_node(root, kind, state)
    }

    /// Create `kind` with a declared [`LayoutStyle`] under `parent`. Validating the style alongside the state
    /// and kind means an ill-formed layout is refused before any slot is allocated.
    pub fn create_node_with_layout(
        &mut self,
        parent: NodeId,
        kind: NodeKind,
        state: VisualState,
        layout: LayoutStyle,
    ) -> SceneResult<NodeId> {
        if !self.is_live(parent) {
            return Err(SceneError::InvalidParent(parent));
        }
        state
            .validate()
            .map_err(SceneError::Invalid)
            .and_then(|_| kind.validate().map_err(SceneError::Invalid))
            .and_then(|_| layout.validate().map_err(SceneError::Invalid))?;

        let id = self.alloc_slot();
        let mut node = new_node(id, kind, state);
        node.layout = layout;
        self.slots[id.index() as usize].node = Some(node);
        let pindex = parent.index() as usize;
        self.slots[pindex]
            .node
            .as_mut()
            .expect("parent live")
            .children
            .push(id);
        self.slots[id.index() as usize]
            .node
            .as_mut()
            .expect("just set")
            .parent = Some(parent);
        self.mark(parent, DirtyFlags::HIERARCHY | DirtyFlags::PAINT);
        self.mark(id, DirtyFlags::all());
        self.revision += 1;
        Ok(id)
    }

    /// Remove `id` and its whole subtree. The root cannot be removed. Detaches from the parent (marking it
    /// hierarchy-dirty) then frees every slot in the subtree, bumping each generation so outstanding handles
    /// to any removed node become stale.
    pub fn remove_node(&mut self, id: NodeId) -> SceneResult<()> {
        if id == self.root {
            return Err(SceneError::CannotRemoveRoot);
        }
        let node = self.get(id)?.clone();
        // Detach from parent's ordered children.
        if let Some(parent) = node.parent {
            let pindex = parent.index() as usize;
            if let Some(p) = self.slots[pindex].node.as_mut() {
                p.children.retain(|c| *c != id);
            }
            self.mark(parent, DirtyFlags::HIERARCHY | DirtyFlags::PAINT);
        }
        // Free the subtree (self then descendants) without recursion.
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            let index = cur.index() as usize;
            if let Some(node) = self.slots[index].node.as_ref() {
                if node.id != cur {
                    continue;
                }
                stack.extend(node.children.iter().copied());
            }
            // Only free if this exact generation is still the occupant (guards against a shared edge).
            if self.is_live(cur) {
                self.free_slot(cur);
            }
        }
        self.revision += 1;
        Ok(())
    }

    /// Re-parent `id` under `new_parent`, inserting at `index` (or appending when `None`).
    ///
    /// Rejects re-parenting the root, a stale id/parent, self-parenting and any move that would make
    /// `new_parent` a descendant of `id` (a cycle). A move to the *same* parent is a reorder. The moved node's
    /// world placement changes, so its subtree is marked layout/paint/hit dirty; both parents are marked
    /// hierarchy dirty.
    pub fn set_parent(
        &mut self,
        id: NodeId,
        new_parent: NodeId,
        index: Option<usize>,
    ) -> SceneResult<()> {
        if id == self.root {
            return Err(SceneError::CannotRemoveRoot);
        }
        if !self.is_live(id) {
            return Err(SceneError::Stale(id));
        }
        if !self.is_live(new_parent) {
            return Err(SceneError::InvalidParent(new_parent));
        }
        if id == new_parent {
            return Err(SceneError::Cycle);
        }
        // A cycle would form if new_parent is id itself or lives beneath id.
        let mut anc = Some(new_parent);
        while let Some(a) = anc {
            if a == id {
                return Err(SceneError::Cycle);
            }
            anc = self.get(a)?.parent;
        }

        let old_parent = self.get(id)?.parent;
        // Detach from the old parent (if any and different).
        if let Some(op) = old_parent {
            let oi = op.index() as usize;
            if let Some(n) = self.slots[oi].node.as_mut() {
                n.children.retain(|c| *c != id);
            }
            self.mark(op, DirtyFlags::HIERARCHY);
        }
        // Insert into the new parent at the requested position.
        let ni = new_parent.index() as usize;
        let children_len = self.slots[ni]
            .node
            .as_ref()
            .map(|n| n.children.len())
            .unwrap_or(0);
        let at = index.unwrap_or(children_len).min(children_len);
        self.slots[ni]
            .node
            .as_mut()
            .expect("new parent live")
            .children
            .insert(at, id);
        self.get_mut(id)?.parent = Some(new_parent);
        self.mark(new_parent, DirtyFlags::HIERARCHY | DirtyFlags::PAINT);
        self.mark_subtree(id, DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT);
        self.bump(id);
        self.revision += 1;
        Ok(())
    }

    /// Move `id` to a new position within its current parent's child list (pure reorder).
    pub fn reorder(&mut self, id: NodeId, index: usize) -> SceneResult<()> {
        let parent = self.get(id)?.parent.ok_or(SceneError::CannotRemoveRoot)?;
        let siblings: Vec<NodeId> = self.get(parent)?.children.clone();
        let from = siblings
            .iter()
            .position(|c| *c == id)
            .ok_or(SceneError::NotFound)?;
        let mut without = siblings.clone();
        without.remove(from);
        let at = index.min(without.len());
        // Reuse set_parent's insert path by detaching then re-inserting under the same parent.
        {
            let pi = parent.index() as usize;
            self.slots[pi].node.as_mut().expect("parent live").children = without;
        }
        let pi = parent.index() as usize;
        let len = self.slots[pi]
            .node
            .as_ref()
            .map(|n| n.children.len())
            .unwrap_or(0);
        self.slots[pi]
            .node
            .as_mut()
            .expect("parent live")
            .children
            .insert(at.min(len), id);
        self.mark(parent, DirtyFlags::HIERARCHY | DirtyFlags::PAINT);
        self.mark_subtree(id, DirtyFlags::PAINT | DirtyFlags::HIT);
        self.bump(id);
        self.revision += 1;
        Ok(())
    }

    // ---- Typed property updates (validate → apply → version → notify) ----

    fn update_state(
        &mut self,
        id: NodeId,
        flags: DirtyFlags,
        subtree_flags: DirtyFlags,
        apply: impl FnOnce(&mut VisualState),
    ) -> SceneResult<()> {
        // Liveness check first (Stale otherwise).
        self.get(id)?;
        // Apply to a copy and validate before committing, so a rejected update leaves the node untouched.
        {
            let node = self.get_mut(id)?;
            let mut candidate = node.state;
            apply(&mut candidate);
            candidate.validate().map_err(SceneError::Invalid)?;
            node.state = candidate;
            node.version += 1;
        }
        self.mark(id, flags);
        if !subtree_flags.is_empty() {
            self.mark_subtree(id, subtree_flags);
        }
        self.revision += 1;
        Ok(())
    }

    pub fn update_position(&mut self, id: NodeId, position: Vec2) -> SceneResult<()> {
        self.update_state(
            id,
            DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT,
            // Descendants ride along: their world rects depend on this node's origin.
            DirtyFlags::LAYOUT | DirtyFlags::HIT,
            move |s| s.position = position,
        )
    }

    pub fn update_size(&mut self, id: NodeId, size: Size) -> SceneResult<()> {
        self.update_state(
            id,
            DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT,
            DirtyFlags::LAYOUT | DirtyFlags::HIT,
            move |s| s.size = size,
        )
    }

    pub fn update_transform(&mut self, id: NodeId, transform: Transform) -> SceneResult<()> {
        self.update_state(
            id,
            DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT,
            DirtyFlags::LAYOUT | DirtyFlags::HIT,
            move |s| s.transform = transform,
        )
    }

    /// Visibility gates the whole subtree, so descendants are re-painted and re-tested too.
    pub fn update_visibility(&mut self, id: NodeId, visible: bool) -> SceneResult<()> {
        self.update_state(
            id,
            DirtyFlags::PAINT | DirtyFlags::HIT,
            DirtyFlags::PAINT | DirtyFlags::HIT,
            move |s| s.visible = visible,
        )
    }

    pub fn update_opacity(&mut self, id: NodeId, opacity: f32) -> SceneResult<()> {
        self.update_state(id, DirtyFlags::PAINT, DirtyFlags::PAINT, move |s| {
            s.opacity = opacity
        })
    }

    /// Change the node's fill colour. Valid for rectangle / rounded-rectangle / button backgrounds.
    pub fn update_appearance(&mut self, id: NodeId, color: Color) -> SceneResult<()> {
        self.get(id)?;
        {
            let node = self.get_mut(id)?;
            match &mut node.kind {
                NodeKind::Rectangle { color: c } | NodeKind::RoundedRectangle { color: c, .. } => {
                    *c = color
                }
                NodeKind::Button { bg, .. } => *bg = color,
                other => {
                    return Err(SceneError::WrongKind {
                        id,
                        wanted: other.kind_name(),
                    });
                }
            }
            node.version += 1;
        }
        self.mark(id, DirtyFlags::PAINT);
        self.revision += 1;
        Ok(())
    }

    /// Change a text node's string or a button's label.
    pub fn update_text(&mut self, id: NodeId, text: String) -> SceneResult<()> {
        self.get(id)?;
        {
            let node = self.get_mut(id)?;
            match &mut node.kind {
                NodeKind::Text { text: t, .. } | NodeKind::Button { label: t, .. } => *t = text,
                other => {
                    return Err(SceneError::WrongKind {
                        id,
                        wanted: other.kind_name(),
                    });
                }
            }
            node.version += 1;
        }
        self.mark(id, DirtyFlags::PAINT);
        self.revision += 1;
        Ok(())
    }

    /// Point an image node at a different resource id (the renderer uploads it on the RESOURCE dirty flag).
    pub fn update_image(&mut self, id: NodeId, resource: ResourceId) -> SceneResult<()> {
        self.get(id)?;
        {
            let node = self.get_mut(id)?;
            match &mut node.kind {
                NodeKind::Image { resource: r } => *r = resource,
                other => {
                    return Err(SceneError::WrongKind {
                        id,
                        wanted: other.kind_name(),
                    });
                }
            }
            node.version += 1;
        }
        self.mark(id, DirtyFlags::RESOURCE | DirtyFlags::PAINT);
        self.revision += 1;
        Ok(())
    }

    /// Declare (or change) a node's [`LayoutStyle`]. A layout edit marks the node and its subtree layout-dirty
    /// — a container resizing moves what is inside it — and bumps version/revision like any other mutation. A
    /// no-op change (identical style) commits nothing, so re-declaring the same style never spuriously
    /// invalidates layout. Validated first, so an illegal style leaves the node untouched.
    pub fn set_layout(&mut self, id: NodeId, layout: LayoutStyle) -> SceneResult<()> {
        layout.validate().map_err(SceneError::Invalid)?;
        {
            let node = self.get_mut(id)?;
            if node.layout == layout {
                return Ok(());
            }
            node.layout = layout;
            node.version += 1;
        }
        self.mark_subtree(id, DirtyFlags::LAYOUT);
        self.revision += 1;
        Ok(())
    }

    /// Commit a layout-engine-resolved box onto `id`, so subsequent snapshots carry the computed geometry.
    ///
    /// This writes only [`Node::resolved`] — never the authored [`VisualState`] — so a layout pass reading the
    /// authored size as its content hint is unaffected by its own commit (no oscillation). It bumps `version`
    /// and marks paint/hit dirty (the box moved, so it must redraw and re-test) but leaves the scene `LAYOUT`
    /// flag alone: whether the *next* layout is needed is the engine's decision, not a scene mutation.
    pub fn set_resolved(&mut self, id: NodeId, position: Vec2, size: Size) -> SceneResult<()> {
        if !position.x.is_finite()
            || !position.y.is_finite()
            || !size.width.is_finite()
            || !size.height.is_finite()
        {
            return Err(SceneError::Invalid(
                "resolved geometry must be finite".into(),
            ));
        }
        {
            let node = self.get_mut(id)?;
            let next = ResolvedGeom { position, size };
            if node.resolved == Some(next) {
                return Ok(());
            }
            node.resolved = Some(next);
            node.version += 1;
        }
        self.mark(id, DirtyFlags::PAINT | DirtyFlags::HIT);
        self.revision += 1;
        Ok(())
    }

    /// Set the whole authored [`Interaction`] record at once.
    ///
    /// Same validate-then-commit rule as [`Scene::set_layout`]: writing an identical value commits nothing (so
    /// re-declaring the same metadata never spuriously invalidates), while any real change bumps `version`,
    /// marks the node hit-dirty (pointer eligibility may have changed), and — when `disabled` toggles — also
    /// paint-dirty, since a disabled node is conventionally drawn greyed-out. This edits only authored metadata;
    /// it never touches transient interaction state (which lives in `dvr-interaction`) or visual/layout state.
    pub fn set_interaction(&mut self, id: NodeId, interaction: Interaction) -> SceneResult<()> {
        let paint_changed = self.get(id)?.interaction.disabled != interaction.disabled;
        {
            let node = self.get_mut(id)?;
            if node.interaction == interaction {
                return Ok(());
            }
            node.interaction = interaction;
            node.version += 1;
        }
        let flags = if paint_changed {
            DirtyFlags::HIT | DirtyFlags::PAINT
        } else {
            DirtyFlags::HIT
        };
        self.mark(id, flags);
        self.revision += 1;
        Ok(())
    }

    /// Declare a node's pointer [`HitTestPolicy`](crate::node::HitTestPolicy).
    pub fn set_hit_test(
        &mut self,
        id: NodeId,
        hit_test: crate::node::HitTestPolicy,
    ) -> SceneResult<()> {
        let cur = self.get(id)?.interaction;
        self.set_interaction(id, Interaction { hit_test, ..cur })
    }

    /// Mark whether a node takes part in keyboard focus traversal.
    pub fn set_focusable(&mut self, id: NodeId, focusable: bool) -> SceneResult<()> {
        let cur = self.get(id)?.interaction;
        self.set_interaction(id, Interaction { focusable, ..cur })
    }

    /// Mark a node inert (disabled) or live. Also repaints, since a disabled node reads as greyed-out.
    pub fn set_disabled(&mut self, id: NodeId, disabled: bool) -> SceneResult<()> {
        let cur = self.get(id)?.interaction;
        self.set_interaction(id, Interaction { disabled, ..cur })
    }

    /// Set a node's relative focus-traversal weight.
    pub fn set_focus_order(&mut self, id: NodeId, focus_order: i32) -> SceneResult<()> {
        let cur = self.get(id)?.interaction;
        self.set_interaction(id, Interaction { focus_order, ..cur })
    }

    // ---- Change tracking ----

    /// Live nodes with outstanding dirty flags, sorted by slot index for a deterministic retrieval order.
    pub fn changed_nodes(&mut self) -> Vec<NodeId> {
        // Prune any index that has gone stale/empty, then emit the rest as fresh ids.
        let stale: Vec<u32> = self
            .dirty
            .iter()
            .copied()
            .filter(|&i| {
                !matches!(
                    self.slots.get(i as usize).and_then(|s| s.node.as_ref()),
                    Some(n) if !n.dirty.is_empty()
                )
            })
            .collect();
        for i in stale {
            self.dirty.remove(&i);
        }
        let mut ids: Vec<u32> = self.dirty.iter().copied().collect();
        ids.sort_unstable();
        ids.into_iter()
            .map(|i| {
                let g = self.slots[i as usize].generation;
                NodeId::new(i, g)
            })
            .collect()
    }

    /// The dirty categories outstanding for a node (empty if none / stale).
    pub fn dirty_of(&self, id: NodeId) -> DirtyFlags {
        self.get(id).map(|n| n.dirty).unwrap_or(DirtyFlags::NONE)
    }

    /// Clear the dirty flags of every snapshot node whose live version still matches the version captured.
    ///
    /// This is the "acknowledge without losing updates" rule: a node edited *after* the snapshot was taken has
    /// advanced its `version`, so its flags survive and it reappears in [`Scene::changed_nodes`]; a node whose
    /// `version` is unchanged really has been rendered, so it is acknowledged clean.
    pub fn acknowledge(&mut self, snapshot: &SceneSnapshot) {
        for sn in snapshot.nodes() {
            let index = sn.id.index() as usize;
            let rendered_unchanged = self
                .slots
                .get(index)
                .map(|s| {
                    s.generation == sn.id.generation()
                        && s.node
                            .as_ref()
                            .is_some_and(|n| n.id == sn.id && n.version == sn.version)
                })
                .unwrap_or(false);
            if rendered_unchanged {
                if let Some(node) = self.slots[index].node.as_mut() {
                    node.dirty = DirtyFlags::NONE;
                }
                self.dirty.remove(&sn.id.index());
            }
        }
    }

    // ---- Snapshot ----

    /// Produce an immutable, deterministically ordered view of the visible scene at the current revision.
    ///
    /// Walks the tree depth-first in child order from the root, resolving each node's world rect (accumulating
    /// ancestor translations) and effective opacity (multiplying ancestor opacities), and skipping invisible
    /// subtrees (they contribute nothing to a frame). The result borrows nothing from `self`.
    pub fn snapshot(&self) -> SceneSnapshot {
        let mut out = Vec::with_capacity(self.len());
        // (node id, parent world origin, parent effective opacity, parent visible, depth)
        let mut stack = vec![(self.root, Vec2::ZERO, 1.0f32, true, 0u32)];
        // Safety bound: a valid tree visits each live node at most once.
        let mut budget = self.slots.len() + 1;
        while let Some((id, origin, parent_opacity, parent_visible, depth)) = stack.pop() {
            if budget == 0 {
                break;
            }
            budget -= 1;
            let Some(node) = self.get(id).ok() else {
                continue;
            };
            if node.id != id {
                continue;
            }
            let base_pos = node
                .resolved
                .map(|r| r.position)
                .unwrap_or(node.state.position);
            let base_size = node.resolved.map(|r| r.size).unwrap_or(node.state.size);
            let local_origin = base_pos + node.state.transform.offset;
            let world_origin = origin + local_origin;
            let w = (base_size.width * node.state.transform.scale).max(0.0);
            let h = (base_size.height * node.state.transform.scale).max(0.0);
            let world = Rect::new(world_origin.x, world_origin.y, w, h);
            let eff_opacity = (parent_opacity * node.state.opacity).clamp(0.0, 1.0);
            let visible = parent_visible && node.state.visible;
            if !visible {
                continue; // invisible subtrees draw nothing; their children inherit invisibility
            }

            let paint = Self::paint_for(node, eff_opacity);
            out.push(SnapshotNode {
                id,
                version: node.version,
                depth,
                parent: node.parent,
                world,
                opacity: eff_opacity,
                interaction: node.interaction,
                paint,
            });

            // Push children reversed so the first child is processed (and thus drawn) first.
            for c in node.children.iter().rev() {
                stack.push((*c, world_origin, eff_opacity, true, depth + 1));
            }
        }
        SceneSnapshot::new(self.revision, out)
    }

    /// Bake the node's kind into a [`Paint`] with effective opacity folded into every colour's alpha.
    fn paint_for(node: &Node, opacity: f32) -> Paint {
        let faded = |c: Color| Color::rgba(c.r, c.g, c.b, (c.a * opacity).clamp(0.0, 1.0));
        match &node.kind {
            NodeKind::Container => Paint::None,
            NodeKind::Rectangle { color } => Paint::Solid {
                color: faded(*color),
            },
            NodeKind::RoundedRectangle { color, corners } => Paint::Rounded {
                color: faded(*color),
                corners: *corners,
            },
            NodeKind::Image { resource } => Paint::Image {
                resource: *resource,
            },
            NodeKind::Text {
                font,
                text,
                size,
                color,
            } => Paint::Text {
                font: *font,
                text: text.clone(),
                size: *size,
                color: faded(*color),
            },
            NodeKind::Button {
                label,
                font,
                size,
                bg,
                fg,
                corners,
            } => Paint::Button {
                label: label.clone(),
                font: *font,
                size: *size,
                bg: faded(*bg),
                fg: faded(*fg),
                corners: *corners,
            },
        }
    }

    // ---- Queries used by tests and callers ----

    pub fn position(&self, id: NodeId) -> Option<Vec2> {
        self.get(id).ok().map(|n| n.state.position)
    }
    pub fn size(&self, id: NodeId) -> Option<Size> {
        self.get(id).ok().map(|n| n.state.size)
    }
    pub fn visible(&self, id: NodeId) -> Option<bool> {
        self.get(id).ok().map(|n| n.state.visible)
    }
    pub fn kind(&self, id: NodeId) -> Option<NodeKind> {
        self.get(id).ok().map(|n| n.kind.clone())
    }
    /// The node's declared layout style (cloned), or `None` if stale.
    pub fn layout(&self, id: NodeId) -> Option<LayoutStyle> {
        self.get(id).ok().map(|n| n.layout.clone())
    }
    /// The node's authored interaction metadata, or `None` if stale.
    pub fn interaction(&self, id: NodeId) -> Option<Interaction> {
        self.get(id).ok().map(|n| n.interaction)
    }
    /// The world rect a node would resolve to right now (used to assert snapshot maths without building one).
    pub fn world_rect(&self, id: NodeId) -> Option<Rect> {
        self.snapshot()
            .nodes()
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.world)
    }
}

impl Default for Scene {
    fn default() -> Self {
        Scene::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Corners, Size, Vec2};

    fn vstate(x: f32, y: f32, w: f32, h: f32) -> VisualState {
        VisualState::at(Vec2::new(x, y), Size::new(w, h))
    }

    fn rect_scene() -> (Scene, NodeId) {
        let mut s = Scene::new();
        let r = s
            .add(
                NodeKind::Rectangle {
                    color: Color::rgb8(255, 0, 0),
                },
                vstate(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        (s, r)
    }

    #[test]
    fn new_scene_has_only_a_root() {
        let s = Scene::new();
        assert_eq!(s.len(), 1);
        assert!(s.is_live(s.root()));
        assert_eq!(s.kind(s.root()), Some(NodeKind::Container));
        assert_eq!(s.revision(), 0);
    }

    #[test]
    fn create_and_retrieve() {
        let (s, r) = rect_scene();
        assert!(s.is_live(r));
        assert_eq!(s.len(), 2);
        assert_eq!(s.position(r), Some(Vec2::new(0.0, 0.0)));
        assert_eq!(s.size(r), Some(Size::new(10.0, 10.0)));
        // Child of the root.
        assert_eq!(s.get(r).unwrap().parent(), Some(s.root()));
        assert!(s.get(s.root()).unwrap().children().contains(&r));
    }

    #[test]
    fn create_rejects_stale_parent() {
        let (mut s, r) = rect_scene();
        let root = s.root();
        s.remove_node(r).unwrap();
        // r is now stale; creating under it must fail without touching the arena.
        assert_eq!(
            s.create_node(r, NodeKind::Container, VisualState::default()),
            Err(SceneError::InvalidParent(r))
        );
        assert_eq!(s.len(), 1);
        let _ = root;
    }

    #[test]
    fn create_validates_state_and_kind() {
        let mut s = Scene::new();
        let root = s.root();
        let bad_pos = vstate(f32::NAN, 0.0, 10.0, 10.0);
        assert!(matches!(
            s.create_node(root, NodeKind::Container, bad_pos),
            Err(SceneError::Invalid(_))
        ));
        let bad_text = NodeKind::Text {
            font: 0,
            text: "x".into(),
            size: 0.0,
            color: Color::BLACK,
        };
        assert!(matches!(
            s.create_node(root, bad_text, vstate(0.0, 0.0, 10.0, 10.0)),
            Err(SceneError::Invalid(_))
        ));
        assert_eq!(s.len(), 1); // nothing committed
    }

    #[test]
    fn remove_makes_ids_stale() {
        let (mut s, r) = rect_scene();
        assert!(s.remove_node(r).is_ok());
        assert!(!s.is_live(r));
        assert_eq!(s.get(r), Err(SceneError::Stale(r)));
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn cannot_remove_root() {
        let mut s = Scene::new();
        let root = s.root();
        assert_eq!(s.remove_node(root), Err(SceneError::CannotRemoveRoot));
        assert_eq!(
            s.set_parent(root, root, None),
            Err(SceneError::CannotRemoveRoot)
        );
    }

    #[test]
    fn slot_reuse_bumps_generation_so_old_ids_are_stale() {
        let (mut s, a) = rect_scene();
        assert_eq!(a.generation(), 0);
        s.remove_node(a).unwrap();
        let b = s
            .add(
                NodeKind::Rectangle {
                    color: Color::rgb8(0, 0, 255),
                },
                vstate(0.0, 0.0, 5.0, 5.0),
            )
            .unwrap();
        // Reuses the freed slot index but with a new generation.
        assert_eq!(a.index(), b.index());
        assert_eq!(b.generation(), a.generation() + 1);
        assert_ne!(a, b);
        assert!(
            !s.is_live(a),
            "old handle must not resolve to the new occupant"
        );
        assert!(s.is_live(b));
    }

    #[test]
    fn subtree_removal_frees_every_descendant() {
        let mut s = Scene::new();
        let root = s.root();
        let a = s
            .add(NodeKind::Container, vstate(0.0, 0.0, 100.0, 100.0))
            .unwrap();
        let _ = root;
        let b = s
            .create_node(a, NodeKind::Container, vstate(0.0, 0.0, 10.0, 10.0))
            .unwrap();
        let c = s
            .create_node(
                b,
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 4.0, 4.0),
            )
            .unwrap();
        assert_eq!(s.len(), 4);
        s.remove_node(a).unwrap();
        assert!(!s.is_live(a) && !s.is_live(b) && !s.is_live(c));
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn reparent_moves_edges_and_blocks_cycles() {
        let mut s = Scene::new();
        let a = s
            .add(NodeKind::Container, vstate(0.0, 0.0, 10.0, 10.0))
            .unwrap();
        let b = s
            .create_node(a, NodeKind::Container, vstate(0.0, 0.0, 5.0, 5.0))
            .unwrap();
        let d = s
            .add(NodeKind::Container, vstate(0.0, 0.0, 8.0, 8.0))
            .unwrap();
        // While b still hangs from a, moving a under b (or under itself) would cycle.
        assert_eq!(s.set_parent(a, b, None), Err(SceneError::Cycle));
        assert_eq!(s.set_parent(a, a, None), Err(SceneError::Cycle));
        // Move b under d: it leaves a's children and joins d's.
        s.set_parent(b, d, None).unwrap();
        assert!(!s.get(a).unwrap().children().contains(&b));
        assert!(s.get(d).unwrap().children().contains(&b));
        assert_eq!(s.get(b).unwrap().parent(), Some(d));
        // Stale parent rejected.
        assert_eq!(
            s.set_parent(b, NodeId::new(999, 0), None),
            Err(SceneError::InvalidParent(NodeId::new(999, 0)))
        );
    }

    #[test]
    fn no_duplicate_child_reference_after_reorder() {
        let mut s = Scene::new();
        let a = s
            .add(NodeKind::Container, vstate(0.0, 0.0, 10.0, 10.0))
            .unwrap();
        let c1 = s
            .create_node(
                a,
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 1.0, 1.0),
            )
            .unwrap();
        let _c2 = s
            .create_node(
                a,
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 1.0, 1.0),
            )
            .unwrap();
        // Reordering within the same parent must not duplicate the reference.
        s.reorder(c1, 1).unwrap();
        let kids = s.get(a).unwrap().children();
        assert_eq!(kids.iter().filter(|k| **k == c1).count(), 1);
        assert_eq!(kids.len(), 2);
    }

    #[test]
    fn mutations_bump_version_and_revision_only_on_success() {
        let (mut s, r) = rect_scene();
        let rev0 = s.revision();
        let v0 = s.get(r).unwrap().version();
        // A failed update (non-finite) changes neither version, revision, nor position.
        assert!(s.update_position(r, Vec2::new(f32::NAN, 0.0)).is_err());
        assert_eq!(s.get(r).unwrap().version(), v0);
        assert_eq!(s.revision(), rev0);
        // A successful update bumps both.
        s.update_position(r, Vec2::new(4.0, 6.0)).unwrap();
        assert_eq!(s.get(r).unwrap().version(), v0 + 1);
        assert_eq!(s.revision(), rev0 + 1);
        assert_eq!(s.position(r), Some(Vec2::new(4.0, 6.0)));
    }

    #[test]
    fn dirty_tracking_is_local_not_global() {
        let mut s = Scene::new();
        let a = s
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let b = s
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        // Clear all initial dirt.
        let snap = s.snapshot();
        s.acknowledge(&snap);
        assert!(s.changed_nodes().is_empty());
        // Move only a; b must stay clean.
        s.update_position(a, Vec2::new(1.0, 1.0)).unwrap();
        let changed = s.changed_nodes();
        assert!(changed.contains(&a));
        assert!(!changed.contains(&b), "a sibling must not be dirtied");
        assert!(s.dirty_of(a).contains(DirtyFlags::LAYOUT));
        assert!(s.dirty_of(b).is_empty());
    }

    #[test]
    fn geometry_change_dirties_the_subtree_only() {
        let mut s = Scene::new();
        let parent = s
            .add(NodeKind::Container, vstate(0.0, 0.0, 100.0, 100.0))
            .unwrap();
        let kid = s
            .create_node(
                parent,
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(1.0, 1.0, 10.0, 10.0),
            )
            .unwrap();
        let outsider = s
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 5.0, 5.0),
            )
            .unwrap();
        let snap = s.snapshot();
        s.acknowledge(&snap);
        s.update_size(parent, Size::new(200.0, 200.0)).unwrap();
        // parent (LAYOUT) and kid (descendant) dirty; outsider untouched.
        assert!(s.dirty_of(parent).contains(DirtyFlags::LAYOUT));
        assert!(s.dirty_of(kid).contains(DirtyFlags::LAYOUT));
        assert!(s.dirty_of(outsider).is_empty());
    }

    #[test]
    fn snapshot_resolves_world_rects_and_opacity() {
        let mut s = Scene::new();
        let container = s
            .add(NodeKind::Container, vstate(10.0, 20.0, 100.0, 100.0))
            .unwrap();
        s.update_opacity(container, 0.5).unwrap();
        let kid = s
            .create_node(
                container,
                NodeKind::Rectangle {
                    color: Color::rgba(1.0, 0.0, 0.0, 1.0),
                },
                vstate(5.0, 5.0, 20.0, 20.0),
            )
            .unwrap();
        let snap = s.snapshot();
        let kn = snap.nodes().iter().find(|n| n.id == kid).unwrap();
        // World origin = container (10,20) + kid (5,5) = (15,25).
        assert_eq!(kn.world, Rect::new(15.0, 25.0, 20.0, 20.0));
        // Effective opacity 0.5 folded into the fill colour's alpha.
        assert!((kn.opacity - 0.5).abs() < 1e-6);
        match kn.paint {
            Paint::Solid { color } => assert!((color.a - 0.5).abs() < 1e-6),
            ref other => panic!("expected solid paint, got {other:?}"),
        }
    }

    #[test]
    fn snapshot_skips_invisible_subtrees_in_deterministic_order() {
        let mut s = Scene::new();
        let root = s.root();
        let a = s
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let hidden = s
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let hidden_kid = s
            .create_node(
                hidden,
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 5.0, 5.0),
            )
            .unwrap();
        let c = s
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        s.update_visibility(hidden, false).unwrap();
        let snap = s.snapshot();
        let ids: Vec<NodeId> = snap.nodes().iter().map(|n| n.id).collect();
        // Root first, then visible children a, c in order; hidden subtree entirely absent.
        assert_eq!(ids[0], root);
        assert!(ids.contains(&a) && ids.contains(&c));
        assert!(!ids.contains(&hidden) && !ids.contains(&hidden_kid));
        // Order among visible children preserved (a before c).
        assert!(ids.iter().position(|x| *x == a) < ids.iter().position(|x| *x == c));
    }

    #[test]
    fn acknowledge_clears_rendered_but_keeps_concurrent_edits() {
        let mut s = Scene::new();
        let a = s
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let b = s
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        // Capture a snapshot; the renderer works from it while the scene keeps living.
        let snap = s.snapshot();
        s.acknowledge(&snap);
        assert!(
            s.changed_nodes().is_empty(),
            "everything captured and unchanged is clean"
        );
        // An edit lands *after* the snapshot was captured (as if during rendering).
        s.update_position(b, Vec2::new(9.0, 9.0)).unwrap();
        let captured_b = snap.nodes().iter().find(|n| n.id == b).unwrap().version;
        assert!(
            s.get(b).unwrap().version() > captured_b,
            "b advanced past the capture"
        );
        // Re-acknowledging the same (stale) snapshot must NOT wipe b's pending change...
        s.acknowledge(&snap);
        assert!(
            s.dirty_of(b).contains(DirtyFlags::LAYOUT),
            "an edit made during rendering survives acknowledge"
        );
        // ...while a, untouched since the capture, stays clean.
        assert!(s.dirty_of(a).is_empty());
    }

    #[test]
    fn snapshot_is_an_independent_owned_copy() {
        let (mut s, r) = rect_scene();
        let snap = s.snapshot();
        let before = snap.clone();
        // Mutate the live scene after capture.
        s.update_position(r, Vec2::new(50.0, 50.0)).unwrap();
        s.update_appearance(r, Color::BLACK).unwrap();
        // The captured snapshot is unaffected.
        assert_eq!(snap, before);
        let old_world = snap.nodes().iter().find(|n| n.id == r).unwrap().world;
        assert_eq!(old_world, Rect::new(0.0, 0.0, 10.0, 10.0));
    }

    #[test]
    fn wrong_kind_updates_are_refused() {
        let mut s = Scene::new();
        let r = s
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let t = s
            .add(
                NodeKind::Text {
                    font: 0,
                    text: "hi".into(),
                    size: 12.0,
                    color: Color::BLACK,
                },
                vstate(0.0, 0.0, 30.0, 12.0),
            )
            .unwrap();
        let img = s
            .add(
                NodeKind::Image { resource: 7 },
                vstate(0.0, 0.0, 64.0, 64.0),
            )
            .unwrap();
        assert!(matches!(
            s.update_text(r, "x".into()),
            Err(SceneError::WrongKind { .. })
        ));
        assert!(matches!(
            s.update_image(t, 1),
            Err(SceneError::WrongKind { .. })
        ));
        assert!(matches!(
            s.update_appearance(t, Color::BLACK),
            Err(SceneError::WrongKind { .. })
        ));
        // Valid ones succeed and set the right flags.
        s.update_text(t, "bye".into()).unwrap();
        assert!(s.dirty_of(t).contains(DirtyFlags::PAINT));
        s.update_image(img, 42).unwrap();
        assert!(s.dirty_of(img).contains(DirtyFlags::RESOURCE));
        if let Some(NodeKind::Image { resource }) = s.kind(img) {
            assert_eq!(resource, 42);
        } else {
            panic!("image kind lost");
        }
    }

    #[test]
    fn buttons_carry_both_fill_and_label_updates() {
        let mut s = Scene::new();
        let btn = s
            .add(
                NodeKind::Button {
                    label: "Go".into(),
                    font: 0,
                    size: 18.0,
                    bg: Color::BLACK,
                    fg: Color::WHITE,
                    corners: Corners::uniform(6.0),
                },
                vstate(0.0, 0.0, 120.0, 40.0),
            )
            .unwrap();
        s.update_text(btn, "Stop".into()).unwrap();
        s.update_appearance(btn, Color::rgb8(0, 128, 0)).unwrap();
        match s.kind(btn).unwrap() {
            NodeKind::Button { label, bg, .. } => {
                assert_eq!(label, "Stop");
                assert_eq!(bg, Color::rgb8(0, 128, 0));
            }
            _ => panic!("button lost"),
        }
    }

    #[test]
    fn create_with_layout_and_set_layout_track_dirty() {
        let mut s = Scene::new();
        let root = s.root();
        let style = LayoutStyle::row();
        let n = s
            .create_node_with_layout(
                root,
                NodeKind::Container,
                vstate(0.0, 0.0, 100.0, 40.0),
                style.clone(),
            )
            .unwrap();
        assert_eq!(s.layout(n), Some(style.clone()));
        // Changing the layout dirties LAYOUT on the node and bumps version/revision.
        let v0 = s.get(n).unwrap().version();
        let rev0 = s.revision();
        s.set_layout(n, LayoutStyle::column()).unwrap();
        assert_eq!(s.layout(n), Some(LayoutStyle::column()));
        assert!(s.dirty_of(n).contains(DirtyFlags::LAYOUT));
        assert_eq!(s.get(n).unwrap().version(), v0 + 1);
        assert_eq!(s.revision(), rev0 + 1);
    }

    #[test]
    fn set_layout_noop_changes_nothing_and_invalid_is_refused() {
        let mut s = Scene::new();
        let n = s
            .create_node_with_layout(
                s.root(),
                NodeKind::Container,
                vstate(0.0, 0.0, 10.0, 10.0),
                LayoutStyle::row(),
            )
            .unwrap();
        let v0 = s.get(n).unwrap().version();
        let rev0 = s.revision();
        // Re-declaring the identical style is a no-op: no version/revision churn.
        s.set_layout(n, LayoutStyle::row()).unwrap();
        assert_eq!(s.get(n).unwrap().version(), v0);
        assert_eq!(s.revision(), rev0);
        // An illegal style (negative padding) is refused and leaves the node as it was.
        let mut bad = LayoutStyle::row();
        bad.padding.left = -1.0;
        assert!(matches!(s.set_layout(n, bad), Err(SceneError::Invalid(_))));
        assert_eq!(s.layout(n), Some(LayoutStyle::row()));
    }

    #[test]
    fn resolved_geometry_overrides_authored_in_snapshot() {
        let mut s = Scene::new();
        let root = s.root();
        let n = s
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                vstate(100.0, 100.0, 10.0, 10.0), // authored, ignored once resolved is set
            )
            .unwrap();
        // Before any layout: snapshot uses authored placement.
        let pre = s.snapshot();
        assert_eq!(
            pre.nodes().iter().find(|x| x.id == n).unwrap().world,
            Rect::new(100.0, 100.0, 10.0, 10.0)
        );
        // Commit a resolved box; the snapshot now carries resolved geometry.
        s.set_resolved(n, Vec2::new(20.0, 30.0), Size::new(64.0, 48.0))
            .unwrap();
        let post = s.snapshot();
        assert_eq!(
            post.nodes().iter().find(|x| x.id == n).unwrap().world,
            Rect::new(20.0, 30.0, 64.0, 48.0)
        );
        // set_resolved marks paint/hit but not layout, and re-committing the same box is a no-op.
        assert!(s.dirty_of(n).contains(DirtyFlags::PAINT));
        let rev = s.revision();
        s.set_resolved(n, Vec2::new(20.0, 30.0), Size::new(64.0, 48.0))
            .unwrap();
        assert_eq!(s.revision(), rev);
        let _ = root;
    }

    #[test]
    fn interaction_metadata_commits_and_marks_appropriately() {
        use crate::node::{HitTestPolicy, Interaction};
        let (mut s, n) = rect_scene();
        // Fresh default: hit-testable by BoundsAndChildren, not focusable, not disabled.
        assert_eq!(s.interaction(n), Some(Interaction::default()));

        // Clear the initial all-dirty so we can observe exactly what each edit invalidates.
        let snap = s.snapshot();
        s.acknowledge(&snap);
        assert!(s.dirty_of(n).is_empty());

        // Re-declaring the current value commits nothing (revision unchanged).
        let rev = s.revision();
        s.set_hit_test(n, HitTestPolicy::BoundsAndChildren).unwrap();
        assert_eq!(s.revision(), rev);

        // Enabling focus marks HIT only — pointer eligibility may change, appearance does not.
        s.set_focusable(n, true).unwrap();
        assert!(s.dirty_of(n).contains(DirtyFlags::HIT));
        assert!(!s.dirty_of(n).contains(DirtyFlags::PAINT));
        assert!(s.interaction(n).unwrap().focusable);

        // Acknowledge, then disabling marks BOTH HIT and PAINT (a disabled node reads as greyed-out).
        let snap = s.snapshot();
        s.acknowledge(&snap);
        s.set_disabled(n, true).unwrap();
        assert!(s.dirty_of(n).contains(DirtyFlags::HIT | DirtyFlags::PAINT));
        assert!(s.interaction(n).unwrap().disabled);

        // The snapshot carries parent + interaction so dispatch and hit testing read from it alone.
        s.set_focus_order(n, -5).unwrap();
        let snap = s.snapshot();
        let sn = snap.nodes().iter().find(|x| x.id == n).unwrap();
        assert_eq!(sn.parent, Some(s.root()));
        assert!(sn.interaction.focusable && sn.interaction.disabled);
        assert_eq!(sn.interaction.focus_order, -5);
    }
}
