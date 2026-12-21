//! # dvr-scene
//!
//! The **Semantic Scene Engine** — Milestone 2 of [DVR], UAR's native GPU rendering stack. Where Milestone 1
//! issued draw commands straight to a wgpu pipeline, this crate keeps a *persistent, structured
//! representation* of the visual objects that make up an application's UI. The scene is the source of truth;
//! GPU draw commands are a derived projection of it, produced by the renderer reading an immutable
//! [`SceneSnapshot`].
//!
//! ## What lives here (and what deliberately does not)
//!
//! This crate depends only on [`dvr_core`] (geometry, colour) — it names **no GPU and no windowing type**. A
//! [`Scene`] is a plain, single-threaded data structure:
//!
//! * [`id`] — stable generational [`NodeId`]s that stay safe across slot reuse (no raw pointers).
//! * [`node`] — the [`Node`] record: a [`NodeKind`] (container, rectangle, rounded rectangle, image, text,
//!   button) plus [`VisualState`] (position, size, visibility, opacity, transform) and a version counter.
//! * [`tree`] — the arena + hierarchy: root, parent/child edges, ordered traversal, reparenting and subtree
//!   removal, with cycle and dangling-reference guards.
//! * [`dirty`] — per-category [`DirtyFlags`] and the change-tracking rule that avoids dirtying the whole
//!   scene for one node.
//! * [`Scene`] (in [`tree`]) — the mutation engine: create / remove / re-parent / update operations that
//!   validate before committing, bump versions, and notify the tracker.
//! * [`snapshot`] — an immutable, deterministically ordered [`SceneSnapshot`] the renderer can consume with
//!   no dependency on live scene mutation.
//!
//! ## Milestone-2 limits
//!
//! No layout engine (position/size are authored, not solved), no interaction/input handling, and a transform
//! that composes translation but not accumulated scale. Those are later milestones; the seams are here.
//!
//! [DVR]: ../../../DVR_MILESTONE_1.md

pub mod dirty;
pub mod error;
pub mod id;
pub mod node;
pub mod snapshot;
pub mod tree;

pub use dirty::DirtyFlags;
pub use error::{SceneError, SceneResult};
pub use id::NodeId;
pub use node::{
    FontId, HitTestPolicy, Interaction, Node, NodeKind, ResolvedGeom, ResourceId, Transform,
    VisualState,
};
pub use snapshot::{Paint, SceneSnapshot, SnapshotNode};
pub use tree::Scene;
