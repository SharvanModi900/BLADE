//! # The Lifecycle and Safety Engine
//!
//! The engine that decides **when a store may be touched, and by what**. Everything below it answers a question
//! about state that has already been agreed; nothing below it decides whether the state is the right one to have
//! opinions about. That decision — this directory, this definition, may they meet — was being made three times in
//! the command line, in three orders, with three copies of the storage format number, until this module took it
//! over.
//!
//! ## What it owns
//!
//! | question | where | why here |
//! |---|---|---|
//! | what must a store claim about itself for this definition to touch it | [`expect`] | the header combines a format constant with an IR, and only this engine is allowed to know both |
//! | what is this directory, relative to this definition | [`classify`], [`startup::startup`] | three commands ask it and must get one vocabulary: `fresh`, `current`, `migrated`, `refused` |
//! | what does one call's bracket promise | [`Activation`] | the read version is captured before the first instruction, and a write set is judged by the schema that authorised the store |
//! | which name a stored cell answers to now | [`alias::AliasTable`] | a rename is a declaration about a *previous* version, and only the engine holding both the definition and the state can say whether it can be walked |
//! | what carrying a store across one declared step writes, and refuses | [`migrate`] | whether a renamed value still fits its new declaration is a fact about one directory, not about the document |
//! | what does ending a session do | [`shutdown::shutdown`] | flush and verify, and never become a precondition of being recovered |
//! | what may be destroyed, and on whose say-so | [`erase`] | destroying a store is outside every application, so it needs a name typed by a person rather than a capability invented for it |
//! | how many recovery points a store owes its next process | [`retain`] | memory knows how to delete a checkpoint file; only a policy above it knows what a store must keep |
//! | what does undoing an activation cost | [`SnapshotPolicy`] | named so that a benchmark measures a value instead of arguing with a comment, and printed by every report that opens a store |
//!
//! ## What it must never own
//!
//! Not the record format, not the journal's ordering, not whether a write set may become the state. Those are
//! the Memory and Transaction engines' decisions, and this engine is their *caller*: it asks
//! [`Store`](crate::memory::Store)'s own checks and hands back their codes untouched
//! ([`Failure::Store`]). A lifecycle engine that re-decided durability would be a second model of what a commit
//! means, sitting one level up from the first — the same mistake the design refuses wherever it appears.
//! [`erase`] and [`retain`] are the two places this engine does act on files, and both are stated as permissions
//! with an authority beside them rather than as flags somebody could add to a command that reports.
//!
//! ## Where it sits
//!
//! Above [`crate::memory`], [`crate::transaction`], [`crate::execution`] and [`crate::definition`], and below
//! nothing. The command line is its only caller: `run` and `ui` come up through [`startup::startup`], `memory`
//! audits through [`classify`], [`expect`] and [`retain`], and `erase` through [`erase`]. `uar ui --press` is the
//! one session that both opens a store and closes it, since it holds the directory across the write and the frame
//! painted back from it.
//! The direction matters in both ways: no engine below asks lifecycle a question, because a store does not get an
//! opinion about whether it is allowed to be read — the process holding it does. The audit in `tests/lifecycle.rs`
//! is what keeps that one-way edge honest, and it is the reason `src/memory/` contains no `use crate::lifecycle`.
//!
//! ## What a migration does not settle
//!
//! [`Verdict::Migrate`] is produced, and spent: a store whose log records a step reports the version the step
//! reached, and [`migrate`] carries the cells along the aliases the definition declared. Three things are
//! deliberately left out rather than approximated.
//!
//! * **One step per run.** [`classify`] asks for a step between the version the log reached and the version this
//!   definition declares, and a *chain* of declared steps is not one step: a store two versions behind is refused
//!   [`UAR035`] rather than walked, because the intermediate step's own refusal would otherwise arrive attributed
//!   to the wrong pair. The log already supports several steps over a store's life; what is missing is the decision
//!   to run more than one in a single call.
//! * **Value conversion.** A step renames a concept and says nothing about its values, so a stored value the new
//!   declaration rejects — a type change wearing a rename — is [`UAR082`], and a unit rename is the same code for a
//!   deeper reason: [`ObjId`](crate::identity::ObjId) embeds the unit symbol.
//! * **The created header's fingerprint.** The header states the definition that *made* the directory, which is
//!   what makes a migrated store tellable from a freshly created one. Its cost is that
//!   [`logic_changed`](crate::memory::StoreHeader::logic_changed) reads `true` for a migrated store under an
//!   otherwise identical build, and `uar memory` reports that as the warning it is (`UAR046`) — the version
//!   difference has been settled, and this one never was.
//!
//! [`UAR035`]: crate::diagnostic::code::MEM_VERSION_MISMATCH
//! [`UAR082`]: crate::diagnostic::code::LIF_RENAME_UNSUPPORTED

pub mod activation;
pub mod alias;
pub mod error;
pub mod migrate;
pub mod safety;
pub mod shutdown;
pub mod startup;

pub use activation::{Activation, SnapshotPolicy};
pub use alias::AliasTable;
pub use error::{Error, Failure, Kind};
pub use safety::{Erased, Retained, erase, retain};
pub use shutdown::{Report, shutdown};
pub use startup::{Opened, Opening, Verdict, classify, expect, startup};
