//! Scene → damage bridge: turn two snapshots into the set of changed nodes and their damaged boxes.
//!
//! The semantic scene already tracks change (per-node `version`, [`dvr_scene::Scene::changed_nodes`],
//! revision). This module does **not** duplicate that system — it *reads* it, in the only form the renderer
//! is allowed to see: immutable [`SceneSnapshot`]s. Given the snapshot rendered last frame (`prev`) and the
//! one about to render (`cur`), [`analyse`] classifies every difference and feeds a [`DamageTracker`].
//!
//! The subtlety that makes this correctness-critical: a node's `version` only bumps when *that* node is
//! mutated. Move a container and its children's `version`s are untouched, yet their resolved [`Rect`]s (and
//! inherited opacity) change — and the snapshot carries those resolved values. So the analyser compares the
//! composed fields (`world`, `opacity`, `paint`) directly, never `version` alone. Identity is the full
//! generational [`NodeId`], so a recycled arena slot is a remove plus an add, never a "modified" node.
//!
//! Milestone 6 adds one more input the scene diff structurally cannot see: a node that still names the same
//! resource whose *content* moved. [`FrameChange::damage_external`] folds that in as the paint change it is, so a
//! resource change pays for itself through this tracker and the scheduler rather than around them.

use dvr_scene::{NodeId, SceneSnapshot, SnapshotNode};

use crate::damage::{DamageTracker, MergeConfig};
use crate::slots::SlotIndex;

/// What kind of visual change a surviving node underwent (for reporting and cache invalidation granularity).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    /// Geometry changed — the resolved world `Rect` differs (a move, a resize, or an ancestor translating it).
    Geometry,
    /// The draw payload changed — colour, corner radii, text content or image resource.
    Paint,
    /// Effective opacity changed (its own or an ancestor's).
    Opacity,
}

/// The result of comparing one frame's snapshot to the last.
#[derive(Clone, Debug)]
pub struct FrameChange {
    /// Nodes present now but not before (their new bounds are damaged).
    pub added: Vec<NodeId>,
    /// Nodes present before but not now (their old bounds are damaged so the vacated pixels are restored).
    pub removed: Vec<NodeId>,
    /// Surviving nodes whose geometry, paint or opacity changed, with the reason.
    pub modified: Vec<(NodeId, Vec<ChangeKind>)>,
    /// Draw order or tree shape changed for surviving nodes; forces a full redraw (see [`analyse`]).
    pub structural: bool,
    /// Every node whose pixels or ordering changed — the cache invalidation set.
    pub changed: Vec<NodeId>,
    /// The damaged regions accumulated from the geometry/paint diffs (empty when [`FrameChange::structural`]
    /// or when nothing changed).
    pub damage: DamageTracker,
    /// Surviving, unchanged nodes — the reuse signal.
    pub reused: usize,
    /// Nodes in `cur`.
    pub total: usize,
}

impl FrameChange {
    /// Nothing changed: the frame can be a no-op.
    pub fn is_clean(&self) -> bool {
        !self.structural
            && self.added.is_empty()
            && self.removed.is_empty()
            && self.modified.is_empty()
    }

    /// Every node that must be re-drawn or re-validated (added + removed + modified). Removed ids no longer
    /// exist in `cur`, but their cache entries still need dropping.
    pub fn invalidate_set(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.added
            .iter()
            .chain(self.removed.iter())
            .chain(self.modified.iter().map(|(id, _)| id))
            .copied()
    }

    /// Damage a node the *scene* diff cannot see changing: a resource whose content version moved, a font face
    /// that was replaced, a texture that is no longer there. The node's identity, geometry and `version` are all
    /// untouched — only what it draws changed, which is precisely a paint change, so it goes through the same
    /// damage tracker, the same invalidation set and the same scheduler decision as any scene edit.
    ///
    /// A node the diff already damaged returns `false` and adds nothing: its box is already damage and its batch is
    /// already being rebuilt. That makes this safe to call with a superset of what really moved.
    pub fn damage_external(&mut self, node: &SnapshotNode) -> bool {
        if self.changed.contains(&node.id) {
            return false;
        }
        self.damage.add_rect(node.world);
        self.modified.push((node.id, vec![ChangeKind::Paint]));
        self.changed.push(node.id);
        // It was counted as reusable a moment ago; now it is not.
        self.reused = self.reused.saturating_sub(1);
        true
    }
}

/// Diff `prev` against `cur`, filling a [`DamageTracker`] clipped to `viewport` (physical px) at `scale`.
///
/// * A node only in `cur` → [`FrameChange::added`] (damage = new box).
/// * A node only in `prev` → [`FrameChange::removed`] (damage = old box).
/// * A surviving node → damage covers the **union** of old and new `world` when geometry changed (both the
///   vacated and newly-covered pixels), and the current box for a pure paint/opacity change.
/// * A relative-order change among surviving nodes → [`FrameChange::structural`], so the scheduler can
///   conservatively full-redraw rather than reason about which overlaps a reorder altered.
pub fn analyse(
    prev: &SceneSnapshot,
    cur: &SceneSnapshot,
    viewport: (u32, u32),
    scale: f32,
    cfg: &MergeConfig,
) -> FrameChange {
    let mut damage = DamageTracker::new(viewport, scale, *cfg);
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    let mut changed = Vec::new();
    let mut reused = 0usize;

    let cur_nodes = cur.nodes();
    let prev_nodes = prev.nodes();
    // Index both frames by generational id. Slot indexing rather than hashing is deliberate: this runs once
    // per node per frame, and the difference is milliseconds on a 10 000-node scene (see `crate::slots`).
    let prev_pos = SlotIndex::new(prev_nodes);
    let cur_pos = SlotIndex::new(cur_nodes);

    // Removed / recycled: in prev, no live match in cur (a slot reused at a new generation lands here too,
    // because its full id is absent from cur).
    for node in prev_nodes {
        if cur_pos.get(node.id).is_none() {
            damage.add_rect(node.world);
            removed.push(node.id);
            changed.push(node.id);
        }
    }

    for node in cur_nodes {
        let Some(pi) = prev_pos.get(node.id) else {
            // Added, or a fresh generation reusing an old slot — either way it is new content.
            damage.add_rect(node.world);
            added.push(node.id);
            changed.push(node.id);
            continue;
        };
        let p = &prev_nodes[pi];
        let mut kinds = Vec::new();
        if p.world != node.world {
            kinds.push(ChangeKind::Geometry);
            // Invalidate both the old and new placement so nothing stale survives where it used to be.
            damage.add_geometry_change(p.world, node.world);
        }
        if p.paint != node.paint {
            kinds.push(ChangeKind::Paint);
            // A repaint does not move the box; its current bounds are already damaged by a geometry change.
            damage.add_rect(node.world);
        }
        if p.opacity != node.opacity {
            kinds.push(ChangeKind::Opacity);
            damage.add_rect(node.world);
        }
        if kinds.is_empty() {
            reused += 1;
        } else {
            modified.push((node.id, kinds));
            changed.push(node.id);
        }
    }

    // Structural: surviving nodes appear in a different relative draw order than before.
    let mut structural = false;
    let mut last_pos = 0usize;
    let mut first = true;
    for node in prev_nodes {
        if let Some(pos) = cur_pos.get(node.id) {
            if !first && pos < last_pos {
                structural = true;
                break;
            }
            last_pos = pos;
            first = false;
        }
    }

    FrameChange {
        added,
        removed,
        modified,
        structural,
        changed,
        damage,
        reused,
        total: cur_nodes.len(),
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

    fn cfg() -> MergeConfig {
        MergeConfig {
            gap: 0,
            blowup: 1.0,
            max_regions: 64,
        }
    }

    fn run(prev: &SceneSnapshot, cur: &SceneSnapshot) -> FrameChange {
        analyse(prev, cur, (2000, 2000), 1.0, &cfg())
    }

    #[test]
    fn identical_snapshots_are_clean() {
        let mut scene = Scene::new();
        scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let snap = scene.snapshot();
        let fc = run(&snap, &snap);
        assert!(fc.is_clean());
        assert!(fc.damage.is_empty());
        assert_eq!(fc.reused, snap.len());
    }

    #[test]
    fn added_node_damages_only_its_new_box() {
        let mut scene = Scene::new();
        let prev = scene.snapshot();
        let id = scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(50.0, 50.0, 20.0, 10.0),
            )
            .unwrap();
        let cur = scene.snapshot();
        let fc = run(&prev, &cur);
        assert_eq!(fc.added, vec![id]);
        assert_eq!(fc.damage.total_area(), 200);
    }

    #[test]
    fn removed_node_damages_its_old_box() {
        let mut scene = Scene::new();
        let id = scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 40.0),
            )
            .unwrap();
        let prev = scene.snapshot();
        scene.remove_node(id).unwrap();
        let cur = scene.snapshot();
        let fc = run(&prev, &cur);
        assert_eq!(fc.removed, vec![id]);
        assert_eq!(fc.damage.total_area(), 400);
    }

    #[test]
    fn move_damages_both_old_and_new_positions() {
        let mut scene = Scene::new();
        let id = scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let prev = scene.snapshot();
        scene.update_position(id, Vec2::new(100.0, 0.0)).unwrap();
        let cur = scene.snapshot();
        let fc = run(&prev, &cur);
        assert!(
            fc.modified
                .iter()
                .any(|(n, k)| *n == id && k.contains(&ChangeKind::Geometry))
        );
        let regions = fc.damage.regions();
        assert_eq!(regions.len(), 2, "old and new positions are far apart");
        assert_eq!(fc.damage.total_area(), 200);
    }

    #[test]
    fn colour_change_damages_the_current_box_once() {
        let mut scene = Scene::new();
        let id = scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(10.0, 10.0, 20.0, 20.0),
            )
            .unwrap();
        let prev = scene.snapshot();
        scene.update_appearance(id, BLUE).unwrap();
        let cur = scene.snapshot();
        let fc = run(&prev, &cur);
        assert!(
            fc.modified
                .iter()
                .any(|(n, k)| *n == id && k == &vec![ChangeKind::Paint])
        );
        // Paint change does not move geometry: one 400-px region, not two.
        assert_eq!(fc.damage.regions().len(), 1);
        assert_eq!(fc.damage.total_area(), 400);
    }

    #[test]
    fn an_external_change_damages_the_box_and_ends_the_reuse() {
        let mut scene = Scene::new();
        let img = scene
            .add(
                NodeKind::Image { resource: 7 },
                state(10.0, 10.0, 20.0, 20.0),
            )
            .unwrap();
        scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(60.0, 60.0, 10.0, 10.0),
            )
            .unwrap();
        let snap = scene.snapshot();
        // Two identical snapshots: the scene changed nothing, and yet the image must be repainted.
        let mut fc = run(&snap, &snap);
        assert!(
            fc.is_clean() && fc.damage.is_empty(),
            "the diff cannot see it"
        );
        let node = snap.nodes().iter().find(|n| n.id == img).unwrap();
        assert!(fc.damage_external(node), "the fold is what catches it");
        assert_eq!(fc.damage.total_area(), 400, "its box, and only its box");
        assert_eq!(fc.damage.regions().len(), 1);
        assert_eq!(fc.changed, vec![img]);
        assert_eq!(fc.modified[0].1, vec![ChangeKind::Paint]);
        assert_eq!(
            fc.reused,
            snap.len() - 1,
            "the other nodes are still reusable"
        );
        assert!(
            !fc.damage_external(node),
            "folding the same node twice changes nothing"
        );
        assert_eq!(fc.changed.len(), 1);
        assert_eq!(
            fc.reused,
            snap.len() - 1,
            "a repeated fold takes nothing further away"
        );
    }

    #[test]
    fn a_node_the_diff_already_caught_is_not_damaged_twice() {
        let mut scene = Scene::new();
        let id = scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(10.0, 10.0, 20.0, 20.0),
            )
            .unwrap();
        let prev = scene.snapshot();
        scene.update_appearance(id, BLUE).unwrap();
        let cur = scene.snapshot();
        let mut fc = run(&prev, &cur);
        let node = cur.nodes().iter().find(|n| n.id == id).unwrap();
        assert!(
            !fc.damage_external(node),
            "a node already damaged needs no second box"
        );
        assert_eq!(fc.damage.total_area(), 400);
        assert_eq!(fc.modified.len(), 1);
        assert_eq!(fc.reused, cur.len() - 1, "the root was never in question");
    }

    #[test]
    fn text_and_opacity_changes_are_detected() {
        let mut scene = Scene::new();
        let txt = scene
            .add(
                NodeKind::Text {
                    font: 0,
                    text: "hi".into(),
                    size: 16.0,
                    color: RED,
                },
                state(0.0, 0.0, 40.0, 20.0),
            )
            .unwrap();
        let prev = scene.snapshot();
        scene.update_text(txt, "bye".into()).unwrap();
        scene.update_opacity(txt, 0.5).unwrap();
        let cur = scene.snapshot();
        let fc = run(&prev, &cur);
        let kinds = fc
            .modified
            .iter()
            .find(|(n, _)| *n == txt)
            .map(|(_, k)| k.clone())
            .unwrap();
        assert!(kinds.contains(&ChangeKind::Paint));
        assert!(kinds.contains(&ChangeKind::Opacity));
    }

    #[test]
    fn ancestor_move_moves_the_descendant_world() {
        // The decisive case: a child's own version never changes, yet translating its parent changes the
        // child's resolved world rect. Diffing composed `world` (not version) must still flag the child.
        let mut scene = Scene::new();
        let root = scene.root();
        let group = scene
            .create_node(root, NodeKind::Container, state(0.0, 0.0, 100.0, 100.0))
            .unwrap();
        let child = scene
            .create_node(
                group,
                NodeKind::Rectangle { color: BLUE },
                state(10.0, 10.0, 10.0, 10.0),
            )
            .unwrap();
        let prev = scene.snapshot();
        let child_prev_world = prev.nodes().iter().find(|n| n.id == child).unwrap().world;
        scene.update_position(group, Vec2::new(200.0, 0.0)).unwrap();
        let cur = scene.snapshot();
        let child_cur_world = cur.nodes().iter().find(|n| n.id == child).unwrap().world;
        assert_ne!(
            child_prev_world, child_cur_world,
            "precondition: world moved"
        );
        let fc = run(&prev, &cur);
        assert!(
            fc.modified
                .iter()
                .any(|(n, k)| *n == child && k.contains(&ChangeKind::Geometry)),
            "descendant must be damaged by an ancestor move"
        );
    }

    #[test]
    fn generational_reuse_is_remove_plus_add_not_modify() {
        let mut scene = Scene::new();
        let a = scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let prev = scene.snapshot();
        scene.remove_node(a).unwrap();
        // The freed slot is handed back for a brand-new node at the same place.
        let b = scene
            .add(
                NodeKind::Rectangle { color: BLUE },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let cur = scene.snapshot();
        assert_eq!(a.index(), b.index());
        assert_eq!(a.generation(), b.generation() - 1);
        let fc = run(&prev, &cur);
        assert!(fc.removed.contains(&a));
        assert!(fc.added.contains(&b));
        assert!(!fc.modified.iter().any(|(n, _)| *n == b));
    }

    #[test]
    fn reorder_of_surviving_nodes_is_structural() {
        let mut scene = Scene::new();
        let root = scene.root();
        let x = scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 5.0, 5.0),
            )
            .unwrap();
        let _y = scene
            .add(
                NodeKind::Rectangle { color: BLUE },
                state(20.0, 0.0, 5.0, 5.0),
            )
            .unwrap();
        let prev = scene.snapshot();
        // Move the first node to the end of the root's children: same set, same places, new draw order.
        let n = scene.get(root).unwrap().children().len();
        scene.set_parent(x, root, Some(n)).unwrap();
        let cur = scene.snapshot();
        let fc = run(&prev, &cur);
        assert!(fc.structural, "a pure reorder must flag structural change");
    }
}
