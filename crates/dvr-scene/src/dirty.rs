//! Per-category dirty state.
//!
//! A change to one node must not mark the whole scene dirty. Each node carries a small bitset of the
//! categories that are outstanding for *it*, and mutations set only the bits they truly affect (plus, for
//! geometry, the node's own subtree — because a container's resize changes where its children land). The
//! categories map onto the independent passes a runtime has: layout, paint, resource upload, hit-testing and
//! the tree shape itself.
//!
//! A hand-rolled bitset (not a crate) keeps `dvr-scene` dependency-free; the five categories fit in one byte.

use std::ops::{BitOr, BitOrAssign};

/// Which subsystems consider a node out of date.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct DirtyFlags(u8);

impl DirtyFlags {
    pub const NONE: DirtyFlags = DirtyFlags(0);
    /// Position/size/transform changed — world geometry must be recomputed.
    pub const LAYOUT: DirtyFlags = DirtyFlags(1 << 0);
    /// Appearance/content changed — the node must be re-emitted to the display list.
    pub const PAINT: DirtyFlags = DirtyFlags(1 << 1);
    /// A referenced resource (image, font) changed — must be (re)uploaded.
    pub const RESOURCE: DirtyFlags = DirtyFlags(1 << 2);
    /// Geometry or visibility changed — pointer queries must be recomputed.
    pub const HIT: DirtyFlags = DirtyFlags(1 << 3);
    /// Parent/child edges changed — the tree order itself moved.
    pub const HIERARCHY: DirtyFlags = DirtyFlags(1 << 4);

    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Empty when nothing is outstanding.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether every bit of `other` is set in `self`.
    pub const fn contains(self, other: DirtyFlags) -> bool {
        self.0 & other.0 == other.0
    }

    /// Union of two flag sets — what a mutation accumulates onto a node.
    pub const fn union(self, other: DirtyFlags) -> DirtyFlags {
        DirtyFlags(self.0 | other.0)
    }

    /// Clear the given categories, keeping the rest (used by acknowledge).
    pub const fn without(self, other: DirtyFlags) -> DirtyFlags {
        DirtyFlags(self.0 & !other.0)
    }

    /// Every category at once — a structural change that invalidates all passes for a node.
    pub const fn all() -> DirtyFlags {
        DirtyFlags(
            (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4),
        )
    }
}

impl BitOr for DirtyFlags {
    type Output = DirtyFlags;
    fn bitor(self, rhs: DirtyFlags) -> DirtyFlags {
        self.union(rhs)
    }
}

impl BitOrAssign for DirtyFlags {
    fn bitor_assign(&mut self, rhs: DirtyFlags) {
        self.0 |= rhs.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_union_and_contains() {
        let mut d = DirtyFlags::NONE;
        assert!(d.is_empty());
        d |= DirtyFlags::PAINT;
        assert!(d.contains(DirtyFlags::PAINT));
        assert!(!d.contains(DirtyFlags::LAYOUT));
        d = d | DirtyFlags::LAYOUT;
        assert!(d.contains(DirtyFlags::PAINT | DirtyFlags::LAYOUT));
    }

    #[test]
    fn without_clears_only_the_named_bits() {
        let d = DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::LAYOUT;
        let acked = d.without(DirtyFlags::PAINT | DirtyFlags::HIT);
        assert_eq!(acked, DirtyFlags::LAYOUT);
    }

    #[test]
    fn all_is_every_category() {
        let a = DirtyFlags::all();
        for c in [
            DirtyFlags::LAYOUT,
            DirtyFlags::PAINT,
            DirtyFlags::RESOURCE,
            DirtyFlags::HIT,
            DirtyFlags::HIERARCHY,
        ] {
            assert!(a.contains(c));
        }
    }
}
