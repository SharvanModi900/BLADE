//! The engine's per-node result: where a node landed and how big it is.

use dvr_core::{Rect, Vec2};

/// A node's computed box, in its **parent's local space** (top-left origin, logical px).
///
/// `origin` is the offset of the node's border box from its parent's border-box top-left, already including the
/// parent's padding and this node's margin; `size` is the border box (content + padding). This is exactly the
/// frame the scene composes down its hierarchy, so committing a `ComputedLayout` into a node's `resolved` slot
/// makes the existing snapshot math produce the right world rect with no further work.
///
/// `assigned` records whether a flow/absolute parent actually placed this node. Nodes that merely sit in a
/// plain block tree keep their authored geometry, so they are `assigned == false` and are *not* committed —
/// leaving an un-laid-out scene pixel-for-pixel identical to Milestone 2.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComputedLayout {
    pub origin: Vec2,
    pub size: dvr_core::Size,
    pub assigned: bool,
}

impl ComputedLayout {
    pub const UNASSIGNED: ComputedLayout = ComputedLayout {
        origin: Vec2::ZERO,
        size: dvr_core::Size::ZERO,
        assigned: false,
    };

    pub fn placed(origin: Vec2, size: dvr_core::Size) -> Self {
        ComputedLayout {
            origin,
            size,
            assigned: true,
        }
    }

    /// The box expressed as a [`Rect`] at `absolute` (its parent's world origin).
    pub fn rect_at(self, parent_origin: Vec2) -> Rect {
        Rect::new(
            parent_origin.x + self.origin.x,
            parent_origin.y + self.origin.y,
            self.size.width,
            self.size.height,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::Size;

    #[test]
    fn unassigned_carries_no_box() {
        let c = ComputedLayout::UNASSIGNED;
        assert!(!c.assigned);
    }

    #[test]
    fn placed_offsets_by_parent_origin() {
        let c = ComputedLayout::placed(Vec2::new(10.0, 20.0), Size::new(30.0, 40.0));
        assert!(c.assigned);
        assert_eq!(
            c.rect_at(Vec2::new(5.0, 5.0)),
            Rect::new(15.0, 25.0, 30.0, 40.0)
        );
    }
}
