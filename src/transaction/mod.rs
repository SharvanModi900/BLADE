//! The Transaction Engine: deciding when a write set becomes the state, and refusing it when the world moved.
//!
//! # The question this subsystem answers
//!
//! The memory engine can make a write set durable. It cannot say *whether it should*.
//! [`Store::commit`](crate::memory::Store::commit) folds whatever a caller staged onto the state and appends one
//! frame, and it proves the records agree with the graph they describe — but it is told to commit, and a store
//! that commits on request has no opinion about whether the request still makes sense. This subsystem is that
//! opinion. Four questions, and each one has an owner here:
//!
//! | question | answered by | the answer's name |
//! |---|---|---|
//! | what did this call base itself on? | [`observed`] | the read set, and the version it was read at |
//! | is that basis still true? | [`isolation`] | a [`isolation::Verdict`] |
//! | may these records become the state? | [`tx::Transaction`] | a commit, or a refusal that wrote nothing |
//! | what does the caller do next? | [`error`] | a code, and whether asking again can work |
//!
//! # What is deliberately not here
//!
//! **No lock manager.** Nothing here arbitrates between processes by polling, renewing a lease, or running a
//! daemon. What keeps a second process out is an operating-system claim, and it lives one level down:
//! [`Store`](crate::memory::Store) holds the store directory's `state.uaml` open for its whole lifetime
//! ([`memory::lock`](crate::memory::lock)), so a stranger is refused
//! [`UAR047`](crate::diagnostic::code::MEM_STORE_LOCKED) before it stages a record. The objection this module used
//! to raise against locking — *a lock that survives its owner turns a crash into a store nobody can open until a
//! person deletes a file* — was answered by making the claim a held handle rather than a file: the kernel closes
//! handles, and it does not care how a process ended.
//!
//! The version chain stays, because a claim binds only the processes that ask for one. Two writers that ignore it
//! — a person editing `state.uamj`, a build opening the journal directly, a network share whose server decides
//! sharing — still collide, and the collision is loud rather than silent: the two frames carry the same version,
//! [`Journal::read`](crate::memory::Journal::read) refuses the log at the second one (`UAR036`, with the byte
//! offset), and `uar memory` says the same. So a mixed history is caught at the commit that caused it *or* at the
//! next open, never as a state that quietly merged two of them.
//!
//! **No multi-version history.** A read set is validated against the state the log currently holds, not
//! against the state as of the version the read happened to see. Keeping old cell values so a reader can be
//! served from the past is a different engine, with a garbage-collection problem to go with it; this one
//! assumes a transaction is short and that re-running it is cheap. That assumption is worth stating because
//! it is the one that could break: a long read transaction that loses a race and has to redo expensive work
//! is the case that would justify history, and nothing here pretends to have solved it.
//!
//! **No commit inside the interpreter.** [`Host`](crate::execution::Host) still has no `commit`, and an
//! activation still cannot choose durability. The coordinator opens a transaction, runs the call through it,
//! and decides afterwards — which is what keeps a trap, a panic and a refused constraint all on the same path
//! (nothing reached the file) and keeps the decision where the definition's `mode` and `idempotent` are
//! visible. The execution engine records what it read ([`Trace`](crate::execution::Trace)) and stops there.
//!
//! # How far an application can reach this today
//!
//! The coordinator path is wired end to end as of milestone 8A: `uar run --state` puts its activation inside a
//! [`Transaction`], the body of a command stages the records its statements write, and a conflict is reported as
//! its own exit rather than as a store failure. `examples/shop.uar` proves the reach from a shell — `add_product`
//! makes a store's first transaction out of an empty directory, and `record_purchase` sells against the row its
//! own `MEM.FIND` named, so two processes reading one version and both writing is the race this engine judges.
//! A command declaring `"idempotent"` now reaches the log too: `uar run --key R-7` claims the key *before* the
//! activation, and the claim becomes the frame's first record, so a repeat is answered from what the journal
//! holds rather than run a second time (§8C). The name comes from the caller and not from the document — a
//! definition decides that a repeat is one fact, never which request asked — and one key given two meanings is
//! refused as `UAR055` by a decision taken before any activation existed. Everything below is real and is
//! tested — through
//! [`Store`](crate::memory::Store) directly, which is what a transaction wraps, and through two handles on one
//! directory, which is the shape of the race. A call that only read still reports itself idle: an empty write set
//! takes no version, which is the difference between a query and a command that was refused.
//!
//! # What milestone 6 asked of this engine
//!
//! Two things, and neither is a decision about dependencies.
//!
//! A [`Receipt`] now carries the [`Delta`](crate::dependency::Delta) the frame made durable, because the commit is
//! the one moment at which "what changed" is known exactly: below this layer the store holds records and above it
//! the graph holds declarations, and only this transaction is both. This engine does not hold a graph and does not
//! try to — it hands the change set to whoever does, which is why the receipt carries a set rather than a count
//! ([`Transaction::changes`](tx::Transaction::changes)).
//!
//! The other is a claim about what does not happen: a refusal and a [`rollback`](tx::Transaction::rollback) settle
//! no derived answer. Nothing implements that exemption — it follows from a basis being re-asked of the committed
//! half, which neither outcome moves. The counterpart, an answer offered for a version the log has not
//! acknowledged, *is* refused here, as [`Failure::Reactive`] rather than as a new [`Kind`], because a report has to
//! name the engine that refused.
//!
//! # How the check is paid for
//!
//! A commit asks the log one question — is the file still the length this handle left it — and only reads a
//! frame when the answer is no ([`isolation::probe`]). The expensive parts, a replay and a re-read of every
//! fact in the read set, happen on the refusing path, where the report has to name what moved. That is the
//! trade this subsystem makes deliberately: validation is cheap exactly when nothing went wrong, and the cost
//! of an actual conflict is paid in information rather than in a lock somebody has to remember to release.
//!
//! Naming what moved is part of paying for it. A cell is reported under its declaration path and a set under its
//! declared unit or relation ([`Schema::concept`](crate::memory::Schema::concept)), so a loser reads "wishlist
//! was read holding 1 edge, it holds 2" rather than a 64-bit identity — which is the difference between a
//! message somebody can retry from and a line only this repository can decode.
//!
//! The length check has one limit, said here rather than left for a report to discover: damage that leaves the
//! file exactly as long as it was — a frame edited in place, its checksum repaired — is invisible to a probe.
//! The next open finds it, because an open reads every frame, and `tests/transaction.rs` asserts both halves:
//! the commit that a probe let through, and the open that refuses what it was built on.

pub mod error;
pub mod isolation;
pub mod observed;
pub mod tx;

pub use error::{Error, Kind};
pub use isolation::{Head, Movement, Promise, Standing, Verdict};
pub use observed::{Marks, Observation, ReadSet};
pub use tx::{Claim, Failure, Phase, Receipt, Transaction};
