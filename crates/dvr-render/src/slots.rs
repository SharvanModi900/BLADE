//! Dense arena-slot lookup for a snapshot's nodes.
//!
//! Per-frame work — change analysis and subtree fingerprinting — asks "where in the draw order is this
//! [`NodeId`]" once per node. A `HashMap<NodeId, usize>` answers it correctly but pays a SipHash per lookup,
//! which `examples/incremental_bench.rs` measured as several milliseconds per frame at 10 000 nodes: the bulk
//! of the planning budget for no reason. Ids are `(slot, generation)` pairs of `u32`s, so a `Vec` indexed by
//! slot answers the same question in one array read, and the generation keeps the answer honest for a recycled
//! slot — an id from an older generation reads as absent rather than as the node that took over its slot.
//!
//! This is a lookup structure, not a second source of truth: it is rebuilt from the snapshot each frame and
//! never tracks mutations of its own.

use dvr_scene::{NodeId, SnapshotNode};

/// `NodeId` → position in one snapshot's node list, indexed by arena slot.
pub(crate) struct SlotIndex {
    /// Slot → generation of the id that occupies it, or `EMPTY` when the snapshot has no node there.
    generations: Vec<u32>,
    /// Slot → 1-based draw position, so `0` can mean "not present".
    positions: Vec<u32>,
}

/// Sentinel for "this slot is not occupied in the snapshot". Real generations start at 0, so a distinct value
/// is needed; `u32::MAX` cannot collide with a live id in any practical session.
const EMPTY: u32 = u32::MAX;

impl SlotIndex {
    /// Build the index for one snapshot's nodes. O(n) with a single allocation pair, no hashing.
    pub fn new(nodes: &[SnapshotNode]) -> SlotIndex {
        let slots = nodes
            .iter()
            .map(|n| n.id.index() as usize)
            .max()
            .map_or(0, |max| max + 1);
        let mut generations = vec![EMPTY; slots];
        let mut positions = vec![0u32; slots];
        for (i, node) in nodes.iter().enumerate() {
            let slot = node.id.index() as usize;
            generations[slot] = node.id.generation();
            positions[slot] = i as u32 + 1;
        }
        SlotIndex {
            generations,
            positions,
        }
    }

    /// The draw position of `id`, or `None` if this snapshot does not contain that exact generational id.
    pub fn get(&self, id: NodeId) -> Option<usize> {
        let slot = id.index() as usize;
        match self.positions.get(slot) {
            Some(&p) if p != 0 && self.generations[slot] == id.generation() => Some(p as usize - 1),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Color, Size, Vec2};
    use dvr_scene::{NodeKind, Scene, VisualState};

    fn index_of(scene: &Scene) -> (SlotIndex, Vec<NodeId>) {
        let nodes = scene.snapshot();
        let ids = nodes.nodes().iter().map(|n| n.id).collect::<Vec<_>>();
        (SlotIndex::new(nodes.nodes()), ids)
    }

    #[test]
    fn positions_match_the_snapshot_order() {
        let mut scene = Scene::new();
        for i in 0..5u8 {
            scene
                .add(
                    NodeKind::Rectangle {
                        color: Color::rgb8(i, i, i),
                    },
                    VisualState::at(Vec2::new(i as f32 * 20.0, 0.0), Size::new(10.0, 10.0)),
                )
                .unwrap();
        }
        let (index, ids) = index_of(&scene);
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(index.get(*id), Some(i), "node {i} is at position {i}");
        }
        assert_eq!(index.get(NodeId::new(u32::MAX, 0)), None);
    }

    #[test]
    fn a_recycled_slot_does_not_answer_to_the_old_id() {
        let mut scene = Scene::new();
        let old = scene
            .add(
                NodeKind::Rectangle {
                    color: Color::rgb8(255, 0, 0),
                },
                VisualState::at(Vec2::ZERO, Size::new(4.0, 4.0)),
            )
            .unwrap();
        scene.remove_node(old).unwrap();
        let fresh = scene
            .add(
                NodeKind::Rectangle {
                    color: Color::rgb8(0, 0, 255),
                },
                VisualState::at(Vec2::ZERO, Size::new(4.0, 4.0)),
            )
            .unwrap();
        assert_eq!(old.index(), fresh.index());
        assert_ne!(old.generation(), fresh.generation());
        let (index, _) = index_of(&scene);
        assert_eq!(index.get(old), None, "the stale id must read as absent");
        assert!(index.get(fresh).is_some());
    }

    #[test]
    fn an_empty_snapshot_indexes_to_nothing() {
        let index = SlotIndex::new(&[]);
        assert_eq!(index.get(NodeId::new(0, 0)), None);
        // A real scene always has at least a root, so this is the only genuinely empty case.
        let scene = Scene::new();
        assert!(!scene.snapshot().is_empty());
    }
}
