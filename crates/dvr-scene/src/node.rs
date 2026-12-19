//! The visual node record: what a node *is* and how it *looks*, independent of where it sits in the tree.
//!
//! A [`Node`] pairs a [`NodeKind`] (the semantic type and its content) with a [`VisualState`] (placement,
//! visibility, opacity, transform) and bookkeeping the scene needs: a monotonically increasing `version`
//! bumped by every accepted mutation, and the [`DirtyFlags`] outstanding for this node. Parent/child edges
//! live alongside so the whole record for a node is one arena slot.
//!
//! Node kinds carry their own content directly — a colour, a corner radii, a text run, an image resource id —
//! rather than through a widget trait hierarchy. Milestone 2 wants the minimum vocabulary the renderer needs
//! to project the scene, and an enum is that: adding a kind is one variant, and matching is exhaustive.

use dvr_core::{Color, Corners, Size, Vec2};

use crate::dirty::DirtyFlags;
use crate::id::NodeId;

/// A scene-side handle to an image resource. It is *not* a GPU handle: the scene never owns textures. The
/// renderer maps a `ResourceId` to its own uploaded image when it turns a snapshot into draw commands.
pub type ResourceId = u64;

/// A scene-side handle to a loaded font, mirroring the id `dvr-render`'s `Renderer::load_font` returns.
pub type FontId = u32;

/// A render transform layered on top of a node's authored position.
///
/// `offset` is an extra translation (logical px) applied after `position`; `scale` multiplies the node's own
/// size about its top-left corner. Milestone 2 composes *translation* down the tree but not accumulated
/// scale/rotation — an honest, documented limit that keeps world-rect math simple until a real transform
/// stack lands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub offset: Vec2,
    pub scale: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Transform {
            offset: Vec2::ZERO,
            scale: 1.0,
        }
    }
}

impl Transform {
    pub const IDENTITY: Transform = Transform {
        offset: Vec2::ZERO,
        scale: 1.0,
    };

    pub fn translation(offset: Vec2) -> Self {
        Transform { offset, scale: 1.0 }
    }
}

/// How a node is placed and presented, shared by every kind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisualState {
    /// Local origin relative to the parent's world origin (logical px, top-left).
    pub position: Vec2,
    /// Local extent before `transform.scale` (logical px).
    pub size: Size,
    pub visible: bool,
    /// Coverage multiplier in `0..=1`; composed (multiplied) down the tree at snapshot time.
    pub opacity: f32,
    pub transform: Transform,
}

impl Default for VisualState {
    fn default() -> Self {
        VisualState {
            position: Vec2::ZERO,
            size: Size::ZERO,
            visible: true,
            opacity: 1.0,
            transform: Transform::IDENTITY,
        }
    }
}

impl VisualState {
    pub fn at(position: Vec2, size: Size) -> Self {
        VisualState {
            position,
            size,
            ..VisualState::default()
        }
    }

    /// Reject values a downstream pass could not use: non-finite geometry or opacity, or scale that would
    /// collapse or explode the node. Mutations call this before committing.
    pub fn validate(&self) -> Result<(), String> {
        let finite = |v: f32| v.is_finite();
        if !finite(self.position.x) || !finite(self.position.y) {
            return Err("position must be finite".into());
        }
        if !finite(self.size.width) || !finite(self.size.height) {
            return Err("size must be finite".into());
        }
        if !finite(self.opacity) || !(0.0..=1.0).contains(&self.opacity) {
            return Err("opacity must be finite and in 0..=1".into());
        }
        if !finite(self.transform.scale) || self.transform.scale <= 0.0 {
            return Err("transform scale must be finite and positive".into());
        }
        if !finite(self.transform.offset.x) || !finite(self.transform.offset.y) {
            return Err("transform offset must be finite".into());
        }
        Ok(())
    }
}

/// The semantic type of a node and the content specific to it.
#[derive(Clone, Debug, PartialEq)]
pub enum NodeKind {
    /// A grouping node: no drawing of its own, only structure and (via its transform) coordinate space.
    Container,
    /// A sharp filled rectangle.
    Rectangle { color: Color },
    /// A filled rectangle with per-corner radii.
    RoundedRectangle { color: Color, corners: Corners },
    /// A decoded image resource stretched to the node's box.
    Image { resource: ResourceId },
    /// A single run of text.
    Text {
        font: FontId,
        text: String,
        size: f32,
        color: Color,
    },
    /// A clickable affordance: a rounded fill plus a centred label. Still just a node — no behaviour here
    /// (interaction is a later milestone); the kind exists so the renderer can draw the affordance.
    Button {
        label: String,
        font: FontId,
        size: f32,
        bg: Color,
        fg: Color,
        corners: Corners,
    },
}

impl NodeKind {
    /// A short, stable name for diagnostics and the [`crate::SceneError::WrongKind`] payload.
    pub fn kind_name(&self) -> &'static str {
        match self {
            NodeKind::Container => "container",
            NodeKind::Rectangle { .. } => "rectangle",
            NodeKind::RoundedRectangle { .. } => "rounded rectangle",
            NodeKind::Image { .. } => "image",
            NodeKind::Text { .. } => "text",
            NodeKind::Button { .. } => "button",
        }
    }

    /// Whether this kind paints visible content, versus purely structural (a container).
    pub fn is_paintable(&self) -> bool {
        !matches!(self, NodeKind::Container)
    }

    /// Validate content-only constraints that `VisualState` cannot express (a Text font size must be a real,
    /// positive number; an empty label is allowed but a negative size is not).
    pub fn validate(&self) -> Result<(), String> {
        match self {
            NodeKind::Text { size, .. } | NodeKind::Button { size, .. } => {
                if !size.is_finite() || *size <= 0.0 {
                    return Err("text/button font size must be finite and positive".into());
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// A single scene node: identity, content, presentation, and the tree edges that place it.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// The id this node was minted with; stored so a `&Node` can report its own identity.
    pub id: NodeId,
    pub kind: NodeKind,
    pub state: VisualState,
    /// Bumped on every accepted mutation of this node; the snapshot records it and acknowledge uses it to
    /// avoid clearing dirty flags for edits that happened after the snapshot was taken.
    pub(crate) version: u64,
    pub(crate) parent: Option<NodeId>,
    /// Ordered children; draw/traversal order is this vector's order (painter's algorithm).
    pub(crate) children: Vec<NodeId>,
    /// Outstanding invalidation for this node.
    pub(crate) dirty: DirtyFlags,
}

impl Node {
    fn fresh(id: NodeId, kind: NodeKind, state: VisualState) -> Node {
        Node {
            id,
            kind,
            state,
            version: 1,
            parent: None,
            children: Vec::new(),
            // A brand-new node has never been rendered: everything about it is outstanding.
            dirty: DirtyFlags::all(),
        }
    }

    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn parent(&self) -> Option<NodeId> {
        self.parent
    }
    pub fn children(&self) -> &[NodeId] {
        &self.children
    }
    pub fn dirty(&self) -> DirtyFlags {
        self.dirty
    }
}

/// Internal constructor shared by the arena; `pub(crate)` so only [`crate::tree::Scene`] mints nodes.
pub(crate) fn new_node(id: NodeId, kind: NodeKind, state: VisualState) -> Node {
    Node::fresh(id, kind, state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Rect, Vec2};

    #[test]
    fn visual_state_defaults_to_visible_opaque_identity() {
        let s = VisualState::default();
        assert!(s.visible);
        assert_eq!(s.opacity, 1.0);
        assert_eq!(s.transform, Transform::IDENTITY);
        assert_eq!(s.size, Size::ZERO);
        assert!(s.validate().is_ok());
    }

    #[test]
    fn validate_rejects_non_finite_and_out_of_range() {
        let mut s = VisualState::default();
        s.opacity = 1.5;
        assert!(s.validate().is_err());
        s.opacity = f32::NAN;
        assert!(s.validate().is_err());
        s.opacity = 0.5;
        s.transform.scale = 0.0;
        assert!(s.validate().is_err());
        s.transform.scale = 1.0;
        s.position = Vec2::new(f32::INFINITY, 0.0);
        assert!(s.validate().is_err());
    }

    #[test]
    fn kind_names_and_paintability() {
        assert_eq!(NodeKind::Container.kind_name(), "container");
        assert!(!NodeKind::Container.is_paintable());
        let rect = NodeKind::Rectangle {
            color: Color::BLACK,
        };
        assert!(rect.is_paintable());
        assert_eq!(rect.kind_name(), "rectangle");
    }

    #[test]
    fn text_content_validates_font_size() {
        let bad = NodeKind::Text {
            font: 0,
            text: "hi".into(),
            size: 0.0,
            color: Color::WHITE,
        };
        assert!(bad.validate().is_err());
        let good = NodeKind::Text {
            font: 0,
            text: "hi".into(),
            size: 16.0,
            color: Color::WHITE,
        };
        assert!(good.validate().is_ok());
    }

    #[test]
    fn fresh_node_starts_dirty_and_at_version_one() {
        let n = new_node(
            NodeId::new(0, 0),
            NodeKind::Container,
            VisualState::default(),
        );
        assert_eq!(n.version(), 1);
        assert!(n.dirty().contains(DirtyFlags::all()));
        assert!(n.children().is_empty());
        // A sanity touch of geometry vocabulary so the import is exercised.
        let _ = Rect::ZERO;
        let _ = Corners::NONE;
    }
}
