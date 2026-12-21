//! The scene engine's error surface.
//!
//! Scene mutations are validated before they change anything, and every refusal is one of these variants. The
//! failures are about *structure and identity* (a stale handle, a cycle, the wrong node type), which are
//! distinct concerns from the runtime's GPU/windowing [`dvr_core::Error`] — so the scene owns its own error
//! type rather than widening the shared one with cases the GPU layers never hit.

use std::fmt;

use crate::id::NodeId;

/// Why a scene operation was refused before it took effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneError {
    /// The id addressed no live node: its slot is free, or it names a recycled slot (a stale reference).
    Stale(NodeId),
    /// A lookup by id failed for a reason other than staleness (defensive; normally unreachable).
    NotFound,
    /// The node exists but is not the kind the operation needs (e.g. `update_text` on a rectangle).
    WrongKind { id: NodeId, wanted: &'static str },
    /// A parent id was stale, or would be an invalid parent.
    InvalidParent(NodeId),
    /// Re-parenting would create a cycle (a node made its own ancestor).
    Cycle,
    /// The root node cannot be removed or re-parented.
    CannotRemoveRoot,
    /// The child already hangs from this parent (duplicate reference).
    DuplicateChild(NodeId),
    /// The child id was stale.
    ChildStale(NodeId),
    /// A generic invalid argument (out-of-range index, non-finite value, empty content that a node forbids).
    Invalid(String),
}

impl SceneError {
    /// Whether a caller holding this error could plausibly recover by re-querying the scene, versus the
    /// operation being wrong regardless of state. Stale references are recoverable (fetch a fresh id); a
    /// cycle or type mismatch is a caller bug.
    pub fn is_stale(&self) -> bool {
        matches!(self, SceneError::Stale(_) | SceneError::ChildStale(_))
    }
}

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SceneError::Stale(id) => write!(f, "node {id} is stale (slot freed or reused)"),
            SceneError::NotFound => write!(f, "node not found"),
            SceneError::WrongKind { id, wanted } => {
                write!(f, "node {id} is not a {wanted}")
            }
            SceneError::InvalidParent(id) => write!(f, "{id} is not a valid parent"),
            SceneError::Cycle => write!(f, "operation would create a cycle in the scene"),
            SceneError::CannotRemoveRoot => {
                write!(f, "the root node cannot be removed or re-parented")
            }
            SceneError::DuplicateChild(id) => {
                write!(f, "node {id} is already a child of this parent")
            }
            SceneError::ChildStale(id) => write!(f, "child node {id} is stale"),
            SceneError::Invalid(msg) => write!(f, "invalid scene argument: {msg}"),
        }
    }
}

impl std::error::Error for SceneError {}

/// The result alias used across the scene engine.
pub type SceneResult<T> = Result<T, SceneError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_variants_are_recoverable() {
        assert!(SceneError::Stale(NodeId::new(1, 4)).is_stale());
        assert!(SceneError::ChildStale(NodeId::new(2, 0)).is_stale());
        assert!(!SceneError::Cycle.is_stale());
        assert!(!SceneError::CannotRemoveRoot.is_stale());
    }

    #[test]
    fn display_mentions_the_id_and_reason() {
        let e = SceneError::Stale(NodeId::new(7, 2));
        assert_eq!(e.to_string(), "node 7:2 is stale (slot freed or reused)");
        let w = SceneError::WrongKind {
            id: NodeId::new(1, 0),
            wanted: "text",
        };
        assert!(w.to_string().contains("text"), "{w}");
    }
}
