//! Diagnostics — one reporting channel for every pass.
//!
//! Lowering, checking, dependency analysis and image generation all run in the same process over the
//! same document, so they must not each invent a way to complain. One [`Diagnostic`] shape, one
//! [`Loc`] grammar, one reserved code list: an author's editor and CI both read the same fields, and
//! a code that was emitted yesterday means the same thing tomorrow.
//!
//! The rule that keeps this usable: a diagnostic names a *cause* at a *location*. A consequence of a
//! cause is never reported a second time, because a list whose first entry is trivia is a list
//! nobody reads. [`report::Diagnostics::error_once`] exists for graph walks, which can otherwise
//! reach one root cause along several edges.
//!
//! Three kinds of thing live here, split because they change for different reasons:
//!
//! * [`code`] changes only when a subsystem gains a diagnostic;
//! * [`location`] changes when the surface format changes;
//! * [`report`] changes when the way complaints travel changes.

pub mod code;
pub mod location;
pub mod report;

pub use location::{Key, Loc};
pub use report::{Diagnostic, Diagnostics, Failure, Severity};
