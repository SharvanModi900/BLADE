//! The Memory Engine — what the application currently is, and what survives the process.
//!
//! # The problem this subsystem solves
//!
//! Milestone 3 gave the runtime a machine, but the state it ran on was [`LiveState`]: the smallest graph
//! that can answer the [`Host`] contract, built so that every instruction could be verified before any of
//! this existed. It said so out loud — no journal, no snapshot, no version, and the state died with the
//! process. This subsystem replaces that claim with the real thing: an application whose committed facts
//! outlive the call that made them, outlive the process, and outlive a crash in the middle of a write.
//!
//! The architecture's wording matters here. It asks for *regions* and for one distinction:
//! **authoritative state versus derived data** — caches, indexes, compiled artifacts, UI trees. Most
//! storage layers get that wrong in the direction that costs the most: they make a derived fact durable,
//! and then the derived fact is read back after a restart as though it were the truth that produced it.
//! [`region`] states the distinction once, and the journal refuses to carry anything else.
//!
//! # Why a custom substrate, and not a database
//!
//! The design forbids an external database server, and the reason is architectural rather than
//! operational. Instance identity here is `(unit symbol, sequence)` from the same
//! [`identity`](crate::identity) space the definition and the image use; a relationship is a first-class edge
//! with attributes of its own; a derived value is *not stored* and must be recomputable from what is. A
//! general-purpose store would either flatten those three into rows and tables — reintroducing the mapping
//! layer UAR exists to remove — or would need the runtime to hold its own graph anyway. So the substrate is a
//! file the runtime owns outright: an append-only journal of committed transactions, plus snapshots that bound
//! replay.
//!
//! Two properties follow, and both are tested rather than asserted:
//!
//! * **The journal records what happened, not what was intended.** An erase that cascaded two links is
//!   journaled as two unlink records plus the erase. Replay is therefore a blind fold that cannot depend
//!   on a cascade policy the definition might change later, and the recovered state is the state that was
//!   committed rather than a re-derivation of a rule.
//! * **Bytes are canonical.** Two processes writing the same transactions produce the same bytes, because
//!   nothing here iterates a hash map to produce output and every integer is little-endian. That is what
//!   lets an integrity digest mean anything across machines.
//!
//! # Where the boundary with execution stays
//!
//! [`Host`] is unchanged, deliberately. The engine asks for a field by identity and the store decides what
//! storing it costs; the memory engine does not get a `commit` method on that trait, because making the
//! interpreter the coordinator of a durability protocol it knows nothing about is how a runtime ends up
//! with two half-commits. Instead a [`Store`] stages every mutation it is told about, and *durability* is
//! driven from outside the activation — by [`crate::cli`], through the
//! [`Transaction`](crate::transaction::Transaction) that milestone 5 added, and by the Lifecycle Engine once it
//! owns startup. A call that fails never reaches the file at all: the engine restores the store it was handed,
//! and the staged records go with it.
//!
//! What milestone 5 added here is one field and one method, and both are the minimum the transaction engine
//! cannot do without: a commit frame states the version its transaction read from ([`Journal::commit_as`]), and
//! a store can be asked to append its write set *as* that transaction ([`Store::commit_as`]). Deciding whether
//! that is permitted stays in [`crate::transaction`], which is why [`Store::commit`] still commits when told —
//! the store is the thing being protected, not the thing doing the protecting.
//!
//! # What milestone 6 added, and the one edge it opened
//!
//! A [`Store`] now also holds a [`Cache`](crate::dependency::Cache) of derived answers and can say what its last
//! commit changed ([`Store::delta`], [`Commit::changes`](crate::memory::Commit::changes)). That is the
//! subsystem's whole new surface, and it exists because of one asymmetry: the store owns the alphabet of what
//! became durable ([`Record`]) while the Dependency Engine owns the alphabet of what that invalidates
//! ([`Change`](crate::dependency::Change)), and only a layer holding both can translate between them.
//!
//! So this is the milestone's **one new subsystem edge: `memory → dependency`**, and it is crossed in one
//! direction only. Memory asks dependency what a write set means and hands it records; dependency is never told
//! that a journal, a snapshot or a region exists, and imports nothing from here. The mapping is written in
//! [`store`] rather than on dependency's types for that reason — see
//! [`change`](crate::dependency::change)'s statement of the same rule from the other side.
//!
//! Two consequences worth naming before the reader meets them in the code. The cache lives in the
//! [`Region::Reactive`] region and is therefore *never written*, so the store's long-standing claim about
//! derived data now covers a second structure, for a second and stronger reason: a stale index can be rebuilt
//! and a wrong answer would be read as the state. And `Store::verify` now proves both derived halves at once,
//! which is why its failure type gained [`Integrity`] rather than borrowing a
//! dependency code into the memory band.
//!
//! # What milestone 8 gave the transaction region
//!
//! [`Region::Transaction`] was declared `Authoritative` and `Journaled` in milestone 4 with no occupant: the
//! region existed so that a decision about one call could outlive the call, and nothing had needed to decide
//! yet. Milestone 8 fills it, with [`Record::Executed`] — the fact that a request was met, and what it met it
//! with. That makes the idempotency guarantee a property of the file rather than of a cache, which is the only
//! form of it that survives the crash a retry is made of.
//!
//! 8E adds the second occupant, [`Record::Upgraded`], and it is the record that makes a store's version a fact
//! rather than a claim: the header frame states where a directory was *created* and is never rewritten, while the
//! step says where its records have carried it. So [`Store::open`] answers the version question by folding the
//! log — [`Journal::effective`](crate::memory::Journal::effective) — which is why a store that was migrated and a
//! store that was edited into looking migrated are different files, and only one of them opens.
//!
//! Two consequences for the rest of this subsystem, both tested. A key record folds as a no-op, so every digest,
//! checkpoint and staged-write proof in [`Store`] still describes the state — see
//! [`Graph::fold`](crate::memory::graph::Graph::fold). And the *ledger* over the keys is derived rather than
//! stored ([`Keys`]), which is the same split [`Indexes`] documents, with one difference: it is rebuilt from the
//! log rather than from the graph, because a checkpoint captures the state and not the traffic that made it.
//!
//! # Files
//!
//! | file | owns |
//! |---|---|
//! | [`region`] | the eight logical regions, and which may be journaled |
//! | [`error`] | what a store says when it cannot answer, and which code it reports under |
//! | [`codec`] | the deterministic byte encoding of a value, and the framing checksum |
//! | [`graph`] | object and relationship memory: allocation, order, cells, edges |
//! | [`record`] | the grammar of what may be said durably |
//! | [`journal`] | the append-only log, its torn tail, and its replay |
//! | [`snapshot`] | whole-state checkpoints, and choosing the newest one that can be believed |
//! | [`index`] | the derived answers that are rebuilt on open and never written, and the key ledger rebuilt from the log |
//! | [`schema`] | what the definition authorises a state to hold, and the three refusals that need it |
//! | [`lock`] | the operating system's claim on a store directory, so two processes cannot be inside one state |
//! | [`store`] | the durable [`Host`]: stage, commit, abort, recover, audit, cache |
//!
//! [`LiveState`]: crate::execution::LiveState
//! [`Host`]: crate::execution::Host
//! [`Record`]: crate::memory::Record
//! [`Journal::commit_as`]: crate::memory::Journal::commit_as

pub mod codec;
pub mod error;
pub mod graph;
pub mod index;
pub mod journal;
pub mod lock;
pub mod record;
pub mod region;
pub mod schema;
pub mod snapshot;
pub mod store;

pub use codec::{Reader, Writer, crc32, fingerprint, read_value, write_value};
pub use error::{Error, Integrity, Kind};
pub use graph::Graph;
pub use index::{Answer, Clash, Indexes, Keys};
pub use journal::{Frame, Journal, MAX_FRAME, Replay};
pub use lock::{Access, Admission, LOCK_FILE, Lock, Slot};
pub use record::{Binding, Executed, Record, Scope};
pub use region::{Authority, Durability, Region};
pub use schema::{Declared, DeclaredRelation, Schema};
pub use snapshot::{Checkpoint, Selection, Snapshot};
pub use store::{
    Audit, Commit, JOURNAL_FILE, KEEP_CHECKPOINTS, Recovery, STORE_FORMAT, Store, StoreHeader,
};
