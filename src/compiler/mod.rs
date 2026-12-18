//! The Representation Compiler — definition in, execution image out.
//!
//! The pipeline is the one the architecture specifies:
//!
//! ```text
//! parse ──► semantic analysis ──► type validation ──► IR construction
//!        ──► dependency analysis ──► optimization ──► execution image
//! ```
//!
//! Passes are ordered by what they can decide, not by convenience. [`lower`] can only say what the
//! author wrote; [`check`] can only say whether it means something; a pass may not use a fact that
//! an earlier pass could not have established, because an image built on an unvalidated assumption
//! is a crash scheduled against live state instead of a compile error.
//!
//! Dependency analysis is delegated to [`crate::dependency`]: the graph is a data structure shared
//! with the runtime's later invalidation, and duplicating it here would give the compiler and the
//! engine two answers to "what changes if this changes?".

pub mod check;
pub mod image;
pub mod lower;
