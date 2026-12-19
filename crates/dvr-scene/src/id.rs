//! Stable generational node identity.
//!
//! A [`NodeId`] is a `(slot, generation)` pair, never a raw pointer. The slot index is reused when a node is
//! freed and its arena slot handed back out, but the generation is bumped on every reuse, so an old handle
//! to a recycled slot compares unequal to the new occupant — [stale-reference detection](crate::tree::Scene::is_live)
//! is a generation check, and a dangling id can never silently address a different node.
//!
//! Uniqueness is structural: while a node is live its `(slot, generation)` is the only one of its kind, and a
//! slot cannot hold two live nodes at once, so two live nodes can never share an id (duplicate-identity
//! prevention falls out of the arena invariant, not from a registry lookup).

use std::fmt;

/// A stable reference to a scene node: an arena slot plus the generation that slot held when this id was
/// minted.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId {
    index: u32,
    generation: u32,
}

impl NodeId {
    /// Mint an id for `index` at `generation`. Normally only the arena ([`crate::tree::Scene`]) creates these.
    pub const fn new(index: u32, generation: u32) -> Self {
        NodeId { index, generation }
    }

    /// The arena slot this id addresses. Exposed for compact storage keys, never for direct indexing — the
    /// slot may be free or recycled, so only [`crate::tree::Scene`] should dereference it.
    pub const fn index(self) -> u32 {
        self.index
    }

    /// The generation that disambiguates reuse of [`NodeId::index`].
    pub const fn generation(self) -> u32 {
        self.generation
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Node({}@{})", self.index, self.generation)
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.index, self.generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn same_slot_different_generation_are_distinct() {
        let a = NodeId::new(3, 0);
        let b = NodeId::new(3, 1);
        assert_ne!(a, b);
        assert_eq!(a.index(), 3);
        assert_eq!(b.generation(), 1);
    }

    #[test]
    fn identity_is_by_value_and_hashable() {
        let mut set = HashSet::new();
        set.insert(NodeId::new(1, 0));
        // The same (slot, gen) is the same identity; a recycled slot is a new one.
        assert!(set.contains(&NodeId::new(1, 0)));
        assert!(!set.contains(&NodeId::new(1, 1)));
        set.insert(NodeId::new(1, 0));
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn ordering_is_lexicographic_by_slot_then_generation() {
        assert!(NodeId::new(0, 9) < NodeId::new(1, 0));
        assert!(NodeId::new(1, 0) < NodeId::new(1, 1));
    }

    #[test]
    fn formatting_is_readable() {
        assert_eq!(format!("{:?}", NodeId::new(4, 2)), "Node(4@2)");
        assert_eq!(format!("{}", NodeId::new(4, 2)), "4:2");
    }
}
