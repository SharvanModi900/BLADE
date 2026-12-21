//! # dvr-layout
//!
//! The **layout engine** — Milestone 3 of [DVR], UAR's native GPU rendering stack. Where `dvr-scene` (Milestone
//! 2) owns *what exists* and `dvr-render` owns *how pixels appear*, this crate owns the geometry in between: it
//! reads a scene's structure and each node's declared [`dvr_core::LayoutStyle`], then computes the position and
//! size every node should occupy, and commits those results back so scene snapshots carry resolved geometry.
//!
//! ## It calculates geometry, not pixels
//!
//! This crate names **no GPU and no windowing type** — it depends only on `dvr-core` (geometry + the layout
//! vocabulary) and `dvr-scene` (the node tree). It runs headless and is unit-tested without a window. The
//! renderer never changes: it keeps projecting plain [`dvr_scene::SceneSnapshot`]s; layout simply fills in each
//! node's `resolved` box beforehand.
//!
//! ## What is supported
//!
//! * **Absolute** positioning — explicit size and out-of-flow placement by insets, nested.
//! * **Flexbox** — row/column, grow/shrink/basis, gap, padding, margin, min/max, main-axis justification,
//!   cross-axis alignment (+ per-item `align_self`), intrinsic sizing, nested containers.
//! * **Grid** — explicit fixed / `fr` / percentage / auto tracks, row & column gaps, explicit item placement
//!   with row/column spans, auto-placement into implicit tracks.
//! * **Two-phase measure / arrange** with an **incremental cache**: a node's subtree is recomputed only when its
//!   own declared style, its authored content size, its visibility, its child set, or the space offered to it
//!   changed. A purely visual edit (colour, text) changes none of those, so it triggers no layout work.
//!
//! ## Deliberate limits (see `DVR_MILESTONE_3.md`)
//!
//! Border-box sizing; single-line flex (no wrap); no `margin: auto`; a translation-only transform inherited
//! from the scene; intrinsic text/image sizing falls back to the authored box unless a [`Measurer`] is plugged
//! in. The seams for the next milestone are marked in the code.
//!
//! [DVR]: ../../../DVR_MILESTONE_2.md

pub mod engine;
pub mod flex;
pub mod frame;
pub mod grid;
pub mod measurer;

pub use engine::{CommitReport, LayoutEngine, LayoutOutput, LayoutStats, RecalcReason, commit};
pub use frame::ComputedLayout;
pub use measurer::{AuthoredMeasurer, Measurer};
