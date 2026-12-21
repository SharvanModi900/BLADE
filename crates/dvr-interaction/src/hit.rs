//! Pointer hit testing over an immutable [`SceneSnapshot`].
//!
//! Hit testing reads the geometry Milestone 3 already resolved — each [`SnapshotNode::world`] is a screen-space
//! rect composed with every ancestor transform — so **layout is never recomputed here**. The snapshot is also a
//! deterministic pre-order (parent before children, children in draw order) with a `parent` link, which gives
//! us two things this module needs:
//!
//! * **Draw order = stack order.** A node at a later snapshot position paints on top of earlier ones, so the
//!   *first* candidate found scanning a subtree's children from the last backwards is the topmost hit.
//! * **Termination is structural.** A parent always occupies an earlier snapshot position than its children
//!   (pre-order), so any walk down `children` or up `parent` moves monotonically and cannot loop — no budget
//!   or visited-set is required, and a malformed cycle is impossible to build in a snapshot in the first place.
//!
//! [`HitTestPolicy`] decides whether a node is a self-target and whether its subtree is searched; a `disabled`
//! node is inert and unreachable. Invisible nodes never reach a snapshot at all, so they cannot be hit.

use dvr_core::Vec2;
use dvr_scene::node::HitTestPolicy;
use dvr_scene::{NodeId, SceneSnapshot, SnapshotNode};

/// A reusable hit tester bound to one snapshot, caching parent/child adjacency so a stream of pointer-move
/// events against the same frame costs O(1) build (amortised) instead of O(n) per query.
///
/// Build one per snapshot revision ([`HitTester::new`]) and call [`HitTester::hit`] for each point; the
/// snapshot is immutable, so results are stable for its lifetime.
pub struct HitTester<'s> {
    nodes: &'s [SnapshotNode],
    /// Child snapshot-positions per node position, in draw order (last = topmost).
    children: Vec<Vec<usize>>,
    /// Snapshot position of each node, keyed by arena slot index (`NodeId::index`).
    pos_by_index: Vec<usize>,
    /// Snapshot position of the root (`0`; the scene root is always first in pre-order when present).
    root: usize,
}

impl<'s> HitTester<'s> {
    /// Project the snapshot's `parent` links into child adjacency. O(n), allocation-proportional to node count.
    pub fn new(snapshot: &'s SceneSnapshot) -> Self {
        let nodes = snapshot.nodes();
        let n = nodes.len();
        let max_index = nodes
            .iter()
            .map(|nd| nd.id.index())
            .max()
            .map(|m| m as usize + 1)
            .unwrap_or(0);
        let mut pos_by_index = vec![usize::MAX; max_index];
        for (i, nd) in nodes.iter().enumerate() {
            pos_by_index[nd.id.index() as usize] = i;
        }
        let mut children = vec![Vec::new(); n];
        let mut root = 0usize;
        let mut seen_root = false;
        for (i, nd) in nodes.iter().enumerate() {
            let parent_pos = nd
                .parent
                .and_then(|p| pos_by_index.get(p.index() as usize).copied())
                .filter(|&pi| pi != usize::MAX);
            match parent_pos {
                // Pre-order guarantees a parent precedes its child, so `parent_pos < i` always holds here.
                Some(pi) => children[pi].push(i),
                None => {
                    if !seen_root {
                        root = i;
                        seen_root = true;
                    }
                }
            }
        }
        HitTester {
            nodes,
            children,
            pos_by_index,
            root,
        }
    }

    /// The topmost node under `point`, or `None` if nothing eligible is hit.
    pub fn hit(&self, point: Vec2) -> Option<NodeId> {
        self.hit_at(self.root, point).map(|i| self.nodes[i].id)
    }

    /// The full root→target dispatch route for the node under `point` (the topmost hit last), or `None`.
    pub fn hit_route(&self, point: Vec2) -> Option<Vec<NodeId>> {
        let target = self.hit_at(self.root, point)?;
        Some(
            self.route_positions(target)
                .into_iter()
                .map(|i| self.nodes[i].id)
                .collect(),
        )
    }

    /// The root→`target` route for an arbitrary node (used to re-dispatch to a captured target), or `None` if
    /// the node is not in this snapshot (removed / stale).
    pub fn route(&self, target: NodeId) -> Option<Vec<NodeId>> {
        let t = self.pos_of(target)?;
        Some(
            self.route_positions(t)
                .into_iter()
                .map(|i| self.nodes[i].id)
                .collect(),
        )
    }

    /// Whether `target` still appears in this snapshot (a cheap liveness check against the captured frame).
    pub fn contains(&self, target: NodeId) -> bool {
        self.pos_of(target).is_some()
    }

    fn pos_of(&self, id: NodeId) -> Option<usize> {
        self.pos_by_index
            .get(id.index() as usize)
            .copied()
            .filter(|&p| p != usize::MAX)
    }

    /// Resolve the highest-priority hit within the subtree at `i`, honouring its [`HitTestPolicy`].
    fn hit_at(&self, i: usize, point: Vec2) -> Option<usize> {
        let nd = &self.nodes[i];
        // A disabled node is inert: not a target, and its subtree is unreachable through it.
        if nd.interaction.disabled {
            return None;
        }
        match nd.interaction.hit_test {
            HitTestPolicy::None => None,
            HitTestPolicy::Bounds => {
                if nd.world.contains(point) {
                    Some(i)
                } else {
                    None
                }
            }
            HitTestPolicy::ChildrenOnly => self.hit_children(i, point),
            HitTestPolicy::BoundsAndChildren => match self.hit_children(i, point) {
                Some(child) => Some(child),
                None if nd.world.contains(point) => Some(i),
                None => None,
            },
        }
    }

    /// Search a node's children topmost-first (reverse draw order). Child rects are absolute, so a child that
    /// overflows its parent is still hit — clipping is not yet a scene feature and is not approximated here.
    fn hit_children(&self, i: usize, point: Vec2) -> Option<usize> {
        for &c in self.children[i].iter().rev() {
            if let Some(hit) = self.hit_at(c, point) {
                return Some(hit);
            }
        }
        None
    }

    /// Walk `parent` links from `target` to the root, then reverse. Pre-order makes every parent earlier than
    /// its child, so the `p < cur` guard turns a would-be cycle into a clean stop rather than a hang.
    fn route_positions(&self, target: usize) -> Vec<usize> {
        let mut chain = Vec::new();
        let mut cur = target;
        loop {
            chain.push(cur);
            match self.nodes[cur]
                .parent
                .and_then(|p| self.pos_of(p))
                .filter(|&p| p < cur)
            {
                Some(p) => cur = p,
                None => break,
            }
        }
        chain.reverse();
        chain
    }
}

/// One-shot hit test that builds its own adjacency. Prefer [`HitTester`] when querying the same snapshot more
/// than once; this is the ergonomic entry point for a single query.
pub fn hit_test(snapshot: &SceneSnapshot, point: Vec2) -> Option<NodeId> {
    if snapshot.is_empty() {
        return None;
    }
    HitTester::new(snapshot).hit(point)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Color, Size, Vec2};
    use dvr_scene::node::VisualState;
    use dvr_scene::{NodeKind, Scene};

    fn state(x: f32, y: f32, w: f32, h: f32) -> VisualState {
        VisualState::at(Vec2::new(x, y), Size::new(w, h))
    }

    fn rect_at(scene: &mut Scene, x: f32, y: f32, w: f32, h: f32) -> NodeId {
        scene
            .add(
                NodeKind::Rectangle {
                    color: Color::rgb8(10, 20, 30),
                },
                state(x, y, w, h),
            )
            .unwrap()
    }

    #[test]
    fn empty_snapshot_hits_nothing() {
        let scene = Scene::new();
        // A bare root has zero area, so no point is inside it.
        assert_eq!(hit_test(&scene.snapshot(), Vec2::ZERO), None);
    }

    #[test]
    fn point_inside_and_outside_a_single_rect() {
        let mut scene = Scene::new();
        let r = rect_at(&mut scene, 0.0, 0.0, 100.0, 50.0);
        let snap = scene.snapshot();
        assert_eq!(hit_test(&snap, Vec2::new(10.0, 10.0)), Some(r));
        // Half-open bounds: the far edge (x == right) is outside.
        assert_eq!(hit_test(&snap, Vec2::new(100.0, 10.0)), None);
        assert_eq!(hit_test(&snap, Vec2::new(-1.0, 10.0)), None);
    }

    #[test]
    fn topmost_sibling_wins_on_overlap() {
        let mut scene = Scene::new();
        let a = rect_at(&mut scene, 0.0, 0.0, 100.0, 100.0);
        let b = rect_at(&mut scene, 50.0, 50.0, 100.0, 100.0); // drawn later => on top
        let snap = scene.snapshot();
        // Over the overlap, the later node wins; over only `a`, `a` wins.
        assert_eq!(hit_test(&snap, Vec2::new(60.0, 60.0)), Some(b));
        assert_eq!(hit_test(&snap, Vec2::new(10.0, 10.0)), Some(a));
    }

    #[test]
    fn child_wins_over_parent_bounds_and_children() {
        let mut scene = Scene::new();
        let parent = scene
            .add(NodeKind::Container, state(0.0, 0.0, 200.0, 200.0))
            .unwrap();
        let child = rect_at(&mut scene, 50.0, 50.0, 20.0, 20.0);
        scene.set_parent(child, parent, None).unwrap();
        let snap = scene.snapshot();
        // Default BoundsAndChildren: over the child the child wins; elsewhere in the parent, the parent wins.
        assert_eq!(hit_test(&snap, Vec2::new(55.0, 55.0)), Some(child));
        assert_eq!(hit_test(&snap, Vec2::new(10.0, 10.0)), Some(parent));
    }

    #[test]
    fn policies_shape_the_search() {
        let mut scene = Scene::new();
        // Bounds container: its own box is the target; the child underneath is never reached.
        let opaque = scene
            .add(NodeKind::Container, state(0.0, 0.0, 100.0, 100.0))
            .unwrap();
        scene.set_hit_test(opaque, HitTestPolicy::Bounds).unwrap();
        let under_opaque = rect_at(&mut scene, 10.0, 10.0, 20.0, 20.0);
        scene.set_parent(under_opaque, opaque, None).unwrap();

        // ChildrenOnly container: its own area is pass-through; only the child can be hit.
        let group = scene
            .add(NodeKind::Container, state(200.0, 0.0, 100.0, 100.0))
            .unwrap();
        scene
            .set_hit_test(group, HitTestPolicy::ChildrenOnly)
            .unwrap();
        let kid = rect_at(&mut scene, 40.0, 40.0, 20.0, 20.0);
        scene.set_parent(kid, group, None).unwrap();

        // None: fully transparent subtree.
        let ghost = rect_at(&mut scene, 400.0, 0.0, 50.0, 50.0);
        scene.set_hit_test(ghost, HitTestPolicy::None).unwrap();

        let snap = scene.snapshot();
        assert_eq!(hit_test(&snap, Vec2::new(15.0, 15.0)), Some(opaque));
        assert_eq!(hit_test(&snap, Vec2::new(210.0, 10.0)), None);
        assert_eq!(hit_test(&snap, Vec2::new(245.0, 45.0)), Some(kid));
        assert_eq!(hit_test(&snap, Vec2::new(410.0, 10.0)), None);
    }

    #[test]
    fn disabled_node_is_inert() {
        let mut scene = Scene::new();
        let parent = scene
            .add(NodeKind::Container, state(0.0, 0.0, 100.0, 100.0))
            .unwrap();
        let child = rect_at(&mut scene, 10.0, 10.0, 20.0, 20.0);
        scene.set_parent(child, parent, None).unwrap();
        scene.set_disabled(child, true).unwrap();
        let snap = scene.snapshot();
        // Over the disabled child the parent shows through; the child is never a target.
        assert_eq!(hit_test(&snap, Vec2::new(15.0, 15.0)), Some(parent));
    }

    #[test]
    fn route_is_root_to_target() {
        let mut scene = Scene::new();
        let parent = scene
            .add(NodeKind::Container, state(0.0, 0.0, 200.0, 200.0))
            .unwrap();
        let child = rect_at(&mut scene, 50.0, 50.0, 20.0, 20.0);
        scene.set_parent(child, parent, None).unwrap();
        let snap = scene.snapshot();
        let tester = HitTester::new(&snap);
        let route = tester.hit_route(Vec2::new(55.0, 55.0)).unwrap();
        // root -> parent -> child
        assert_eq!(route.len(), 3);
        assert_eq!(route[0], scene.root());
        assert_eq!(route[1], parent);
        assert_eq!(*route.last().unwrap(), child);
    }

    #[test]
    fn stale_id_is_not_in_snapshot() {
        let mut scene = Scene::new();
        let r = rect_at(&mut scene, 0.0, 0.0, 10.0, 10.0);
        let snap = scene.snapshot();
        let tester = HitTester::new(&snap);
        assert!(tester.contains(r));
        scene.remove_node(r).unwrap();
        let snap2 = scene.snapshot();
        assert!(!HitTester::new(&snap2).contains(r));
    }
}
