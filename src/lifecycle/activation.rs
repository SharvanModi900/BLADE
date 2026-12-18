//! What one activation is, and what this build agrees to pay to undo one.
//!
//! # The bracket, and why it has an owner
//!
//! An activation is the span between *"this call is going to happen"* and *"the log has or has not accepted what
//! it decided"*. Three things have to be true across that span and none of them is any single instruction's job:
//! the version the call reasons from is captured **before** its first instruction, nothing it stages reaches the
//! file except through the coordinator's commit, and a call that fails midway leaves the store holding exactly
//! what it held before. Before milestone 8's 8D phase those were three comments in `cli::run`, and the only proof
//! that a second caller obeyed them would have been a person noticing when it didn't.
//!
//! So the bracket is a type. [`Opened::activate`](crate::lifecycle::Opened::activate) is the only way to open
//! one over a store this build classified, and the window inside it carries the schema the store was authorised
//! against — which means a commit cannot be judged by a different reading of the definition than the one that let
//! the store open. The interaction path (`uar ui --press`) reaches state through this door for the same reason
//! `run` does: a write that skipped the transaction would be a write with no answer to *"what did it cost the
//! log?"*.
//!
//! # ◆ The snapshot policy: this build keeps the abort-path clone
//!
//! Undoing an activation costs a clone of the committed graph, taken when the activation begins and restored if
//! the activation traps ([`EXEC_PANIC`](crate::diagnostic::code::EXEC_PANIC)). That is a real allocation on every
//! call, and the alternative is on the table: record-level undo inside
//! [`LiveState`](crate::execution::LiveState), which is what the staging area's own
//! [`Transaction::rollback`](crate::transaction::Transaction::rollback) already does for the durable half.
//!
//! The clone stays. It is the mechanism that makes panic isolation *resumable*: a subsystem panicking halfway
//! through a write set leaves a graph that no per-record undo log can be trusted to reconstruct, because the
//! panic may have landed between a record and the index entry that describes it. Replacing the clone with undo
//! would trade a guarantee that 26 recovery tests check for a smaller allocation, and §9.9 of the milestone-8
//! brief forbids that trade. What 8D shipped instead is the policy as a value — [`SnapshotPolicy::CURRENT`] — so
//! that the cost is argued against a named thing rather than a comment: `tests/performance.rs` counts the
//! instances an aborted activation's restored graph holds, every state-touching report prints the policy beside its
//! verdict, and anyone who later proposes removing the clone has to change a field a test reads.
//!
//! The other two fields say the same about the halves of a store's life a caller might assume are managed:
//! checkpoints are pruned to a floor rather than kept forever, and **an orderly shutdown is never a precondition
//! of recovery** — a process that was killed reopens to the same state as one that closed politely, which is the
//! invariant [`shutdown::shutdown`](crate::lifecycle::shutdown::shutdown) is written not to disturb.

use crate::identity::SymbolId;
use crate::memory::{Binding, KEEP_CHECKPOINTS, Schema, Store};
use crate::transaction::{Claim, Failure, Receipt, Transaction};

/// What this build does about a state that has to be undone, and about the files that let it be undone.
///
/// A policy with three answers rather than a paragraph, so that a report can print it, a benchmark can measure
/// it, and a change to it shows up as a diff in a file a test reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotPolicy {
    /// A trapped activation is undone by restoring the clone of the committed graph taken when it began. `true`
    /// is a decision — see this module's header — and not the absence of a plan.
    pub clone_on_abort: bool,
    /// How many checkpoints a store keeps when its caller has no opinion. Never one: with a single checkpoint
    /// there is nothing to fall back to if the newest turns out to be the damaged one.
    pub keep_checkpoints: usize,
    /// Whether [`shutdown::shutdown`](crate::lifecycle::shutdown::shutdown) must have run before a store can be
    /// recovered again. Always `false`, and always will be: a marker a recovery depended on would make a killed
    /// process leak a store it cannot reopen.
    pub shutdown_required: bool,
}

impl SnapshotPolicy {
    /// The policy this build runs under, read from the constants the engines actually use rather than restated.
    pub const CURRENT: SnapshotPolicy = SnapshotPolicy {
        clone_on_abort: true,
        keep_checkpoints: KEEP_CHECKPOINTS,
        shutdown_required: false,
    };
}

/// One call's bracket over a store: the window a write set is judged by, and the state it judges.
///
/// Held as a pair on purpose. A coordinator that ran its call against one store and committed against another,
/// or that judged a write set under a schema nobody checked the log against, would be reporting durability it
/// had not established.
pub struct Activation<'a> {
    store: &'a mut Store,
    schema: &'a Schema,
    window: Transaction,
}

impl<'a> Activation<'a> {
    /// Open the bracket, believing the version the store acknowledges *now*.
    ///
    /// The belief is taken from the store rather than passed in, because a window that believed a version the
    /// handle had never read would be a promise this process cannot keep: the commit writes what this says it
    /// read, and the log would hold a frame that lies about its own past.
    pub fn begin(store: &'a mut Store, schema: &'a Schema) -> Self {
        Activation {
            window: Transaction::open(store),
            store,
            schema,
        }
    }

    /// The version this activation reads at, captured before its first instruction ran.
    pub fn believed(&self) -> u64 {
        self.window.believed()
    }

    /// The store, as this activation has left it: committed facts plus whatever is staged and undecided.
    pub fn store(&self) -> &Store {
        self.store
    }

    /// The state the activation runs against. Handing a `Store` to anything *outside* this bracket while the
    /// bracket is open would be the ordering mistake this type exists to make impossible.
    pub fn store_mut(&mut self) -> &mut Store {
        self.store
    }

    /// The reading of the definition the store was authorised against, and which will judge its write set.
    pub fn schema(&self) -> &Schema {
        self.schema
    }

    /// The window, for the report that has to say what it read and which facts the newer state contradicted.
    pub fn window(&self) -> &Transaction {
        &self.window
    }

    /// How many facts the read set holds.
    pub fn reads(&self) -> usize {
        self.window.reads().len()
    }

    /// The records awaiting this activation's decision, which is the count a discard reports.
    pub fn staged(&self) -> usize {
        self.store.staged().len()
    }

    /// Ask the log whether this request has already been made, before the call runs.
    ///
    /// The question belongs to the bracket and not to the command line: a repeat that still ran the call would
    /// have bought nothing, and a window that had already staged records would answer for a request that was
    /// half-made.
    pub fn claim(
        &mut self,
        key: &[u8],
        operation: SymbolId,
        arguments: &[Binding],
        named: &dyn Fn(SymbolId) -> String,
    ) -> Result<Claim, Failure> {
        self.window
            .claim(self.store, key, operation, arguments, named)
    }

    /// Take the activation's transcript as this window's read set.
    pub fn absorb(&mut self, trace: &[crate::execution::Trace]) {
        self.window.absorb(trace);
    }

    /// Hand back what the call answered, so the key is journalled together with the records it stands for.
    pub fn executed(&mut self, outputs: Vec<Binding>) -> Result<(), crate::transaction::Error> {
        self.window.executed(outputs)
    }

    /// The key this activation is about, if the caller supplied one.
    pub fn key(&self) -> Option<&[u8]> {
        self.window.key()
    }

    /// Make this activation's records the state, judged under the schema that authorised the store.
    ///
    /// There is no way to ask this method to use a different schema, and that is the point: the pairing is what
    /// makes "the log accepted it" mean something about this definition rather than about a file.
    pub fn commit(&mut self) -> Result<Receipt, Failure> {
        self.window.commit(self.store, Some(self.schema))
    }

    /// Discard the staged records, and prove the log still acknowledges the version this window read.
    ///
    /// That proof is the difference between *"nothing of mine reached the file"* and an assumption about a
    /// directory a second process may have written into.
    pub fn rollback(&mut self) -> Result<usize, crate::transaction::Error> {
        self.window.rollback(self.store)
    }
}
