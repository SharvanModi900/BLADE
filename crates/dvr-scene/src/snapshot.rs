//! The immutable scene snapshot handed to the renderer.
//!
//! A [`SceneSnapshot`] is a flat, deterministically ordered (depth-first, pre-order, children in insertion
//! order) projection of the live [`crate::Scene`] taken at one `revision`. Each [`SnapshotNode`] carries a
//! **resolved world rect**, an **effective (inherited) opacity** already folded into its [`Paint`] colours, the
//! originating [`NodeId`] and the node `version` at capture. It owns its data and names no GPU type, so:
//!
//! * the renderer consumes it without ever touching (or racing) the mutable scene;
//! * it is a *consistent* view — every node reflects the same revision, not a torn mix of before/after;
//! * [`crate::Scene::acknowledge`] can diff it against the live scene by `version` and clear dirty flags only
//!   for nodes that did **not** change during rendering — so edits made while a frame was in flight survive.

use dvr_core::{Color, Corners, Rect};

use crate::id::NodeId;
use crate::node::{FontId, Interaction, ResourceId};

/// What to draw for one snapshot node. Colours here already carry effective opacity; the renderer maps each
/// variant onto an existing Milestone-1 pipeline (rect / rrect / image / text) with no further scene maths.
#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    /// A structural node that draws nothing itself (a container); it still contributes its subtree.
    None,
    Solid {
        color: Color,
    },
    Rounded {
        color: Color,
        corners: Corners,
    },
    Image {
        resource: ResourceId,
    },
    Text {
        font: FontId,
        text: String,
        size: f32,
        color: Color,
    },
    /// A button is left un-decomposed here so the renderer decides how to draw the affordance (fill + label);
    /// this keeps the snapshot's semantics = the scene's semantics.
    Button {
        label: String,
        font: FontId,
        size: f32,
        bg: Color,
        fg: Color,
        corners: Corners,
    },
}

/// One node as the renderer needs it: identity, world placement, and the draw payload.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotNode {
    pub id: NodeId,
    /// The node's version at capture; see [`crate::Scene::acknowledge`].
    pub version: u64,
    /// Tree depth (root = 0); handy for debug and for future clip-layer grouping.
    pub depth: u32,
    /// The parent recorded at capture (`None` for the root). Lets the interaction engine build a root→target
    /// dispatch route from the immutable snapshot alone, without touching the live scene.
    pub parent: Option<NodeId>,
    /// Resolved, screen-space rect in logical pixels (origin includes every ancestor translation).
    pub world: Rect,
    /// Effective opacity (`0..=1`), already multiplied into [`Paint`] colours.
    pub opacity: f32,
    /// The authored interaction metadata as captured, so hit testing and focus traversal read eligibility
    /// straight from the snapshot rather than reaching back into the mutable scene.
    pub interaction: Interaction,
    pub paint: Paint,
}

/// An immutable frame's-worth of scene content.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneSnapshot {
    revision: u64,
    nodes: Vec<SnapshotNode>,
}

impl SceneSnapshot {
    pub(crate) fn new(revision: u64, nodes: Vec<SnapshotNode>) -> Self {
        SceneSnapshot { revision, nodes }
    }

    /// The scene revision this view was taken at.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Deterministic draw order (parent before children, children in order).
    pub fn nodes(&self) -> &[SnapshotNode] {
        &self.nodes
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Rect, Size, Vec2};

    #[test]
    fn snapshot_is_an_ordered_owned_view() {
        let nodes = vec![
            SnapshotNode {
                id: NodeId::new(0, 0),
                version: 1,
                depth: 0,
                parent: None,
                world: Rect::new(0.0, 0.0, 100.0, 100.0),
                opacity: 1.0,
                interaction: Interaction::default(),
                paint: Paint::None,
            },
            SnapshotNode {
                id: NodeId::new(1, 0),
                version: 3,
                depth: 1,
                parent: Some(NodeId::new(0, 0)),
                world: Rect::new(10.0, 10.0, 50.0, 20.0),
                opacity: 0.5,
                interaction: Interaction::default(),
                paint: Paint::Solid {
                    color: Color::rgba(1.0, 0.0, 0.0, 0.5),
                },
            },
        ];
        let s = SceneSnapshot::new(7, nodes);
        assert_eq!(s.revision(), 7);
        assert_eq!(s.len(), 2);
        assert!(!s.is_empty());
        // Order is preserved exactly as built.
        assert_eq!(s.nodes()[0].id, NodeId::new(0, 0));
        assert_eq!(s.nodes()[1].version, 3);
        let _ = (Vec2::ZERO, Size::ZERO);
    }
}
