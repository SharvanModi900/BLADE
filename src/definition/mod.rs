//! The Application Definition Engine — what an application *is*, before anything runs.
//!
//! Five pieces, in the only dependency direction that keeps them separable:
//!
//! ```text
//! surface  ──►  ir  ◄──  statement  ◄──  expression
//!                   ◄──  migration
//! ```
//!
//! [`surface`] is the transport shape: JSON, with the exact field names an author types. It is
//! deliberately the module that other code is not allowed to need — a second storage format, or a
//! graphical editor writing definitions by hand, adds a sibling here and changes nothing downstream.
//!
//! [`expression`] is the one closed grammar used everywhere a rule appears: defaults, derivations,
//! constraints, preconditions and UI bindings are all the same language, so the dependency engine
//! has one thing to analyse and an author never learns four dialects.
//!
//! [`statement`] is the grammar for what a command *does*. It is kept out of [`expression`] on purpose:
//! an expression cannot change a fact, which is why it may be evaluated twice and cached, while a body
//! exists to change facts and must not be run twice. A statement therefore holds expressions as its
//! operands rather than competing with them.
//!
//! [`ir`] is the contract: the definition graph, typed and fully indexed, that the compiler, the
//! memory engine and the experience engine all consume. The IR must never learn that its input was
//! JSON; the moment it does, the runtime has grown a serialization layer under a different name.
//!
//! [`migration`] is the one declaration whose subject is a *previous* version of this document: the renames that
//! carry stored facts across a schema change. It holds identities rather than rules, which is why it sits beside
//! [`statement`] and not inside [`expression`] — a migration states which name moved and never computes a new
//! value. Whether a stated step can be walked is not this module's question; the
//! [Lifecycle Engine](crate::lifecycle) answers that one, against the state.

pub mod expression;
pub mod ir;
pub mod migration;
pub mod statement;
pub mod surface;
