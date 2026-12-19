//! The window: one activation's records, held until the log says they may stand.
//!
//! # What this type is for
//!
//! [`Store::commit`] makes a write set durable. It cannot say whether it *should*, and a store that commits on
//! request has no way to notice that the world it was read from has been written by somebody else. This type
//! holds the two things the decision needs — the version the activation read at, and the facts it was told — and
//! puts them next to the log before any byte is appended:
//!
//! | ask | what happens | if it goes wrong |
//! |---|---|---|
//! | [`open`](Transaction::open) | the window believes the version the store acknowledges | — |
//! | [`absorb`](Transaction::absorb) | the activation's transcript becomes the read set | — |
//! | [`judge`](Transaction::judge) | the log is probed and the read set re-read, writing nothing | the verdict says why |
//! | [`commit`](Transaction::commit) | the records are appended as *the transaction of the believed version* | [`Failure::Refused`], and the file is untouched |
//! | [`rollback`](Transaction::rollback) | the records are discarded, and the discard is proved | [`Kind::UndoIncomplete`] if the store moved meanwhile |
//!
//! # Why the phases are a state machine and not a boolean
//!
//! A transaction that has committed must not be rolled back, and a transaction that was refused must not be
//! committed twice — the second would append a frame whose stated belief the log has already denied. Both bugs
//! are one `if` away in a boolean design, and both damage the file. [`Phase`] makes them a refusal instead
//! ([`Kind::NotOpen`]), which is also what the plan's `TX.BEGIN`/`TX.COMMIT` markers are checked against: the
//! markers say the *activation* treated its writes as one transaction, and the phase says the *coordinator* did.
//!
//! # The cost, stated plainly
//!
//! On the way that works, committing costs one metadata call on the log file ([`isolation::probe`]): the length
//! this handle left behind is compared with the length the file has now, and an unchanged log needs no frame
//! decoded and no cell re-read. Reading frames happens only when the file *is* a different length, and the full
//! replay — reopening the directory as a witness — happens only on the refusing path, because that is the only
//! moment the read set has a job to do. A rollback copies the committed half ([`Store::abort`]), which is why a
//! losing transaction is worth retrying rather than looping: it pays for the mistake, not the winner.
//!
//! # Milestone 6: what a commit changed, and what a refusal did not
//!
//! A [`Receipt`] now carries the [`Delta`] the frame made durable ([`Transaction::changes`]), which is the
//! transaction engine's whole new job: not deciding what a write invalidates — that is
//! [`DependencyGraph`](crate::dependency::DependencyGraph)'s, and this layer does not hold one — but *handing
//! the change set to whoever does*. A coordinator that has the definition's graph can settle exactly the derived
//! answers the commit reached ([`Store::settle`](crate::memory::Store::settle)); one that has nothing still
//! cannot serve a stale answer, because a cache re-asks its own basis at the next question. That is why the
//! receipt carries a set rather than a count.
//!
//! The other half is a claim about what does **not** happen, and it is the reason the Reactive region may stay
//! lazy at all: [`rollback`](Transaction::rollback) settles nothing, and a [`Failure::Refused`] settles nothing.
//! A transaction that never became the state can invalidate no answer, because no answer was ever true of a
//! state that never existed. The mechanism is not a special case in this file — it is that a basis is re-asked
//! of `committed`, which neither a refusal nor a rollback moves, plus the fact that the records a rollback
//! discards were never journaled.
//!
//! One ask is new in the other direction. [`Transaction::note_answer`] lets a coordinator cache an answer
//! *through* the window rather than beside it, which is where
//! [`DEP_ANSWER_UNCOMMITTED`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED) reaches a caller: an answer
//! computed for the version a commit hopes to produce is an answer about a state the log has not agreed to hold.
//! It arrives as [`Failure::Reactive`] and not as [`Failure::Store`], because a report has to name the engine
//! that refused.
//!
//! # Milestone 8: the same window answers a call that was already made
//!
//! An idempotency key is a second question a commit has to answer — *has this request already been made* — and it
//! belongs here rather than beside the store for the same reason the version belief does: only this layer knows
//! that the call is over. [`claim`](Transaction::claim) asks it *before* an activation runs, so a replayed call
//! never executes, takes no version and writes no byte. [`executed`](Transaction::executed) hands the answer back,
//! and the record of it is staged inside [`commit`](Transaction::commit) — after the probe, after the verdict, in
//! the only part of this method that is allowed to touch the file.
//!
//! That ordering is the whole promise, and it is why a trapped call, a refused one and a loser of a race all
//! journal nothing: the write set they leave behind never reaches the point where a key could be added to it.
//! A claim whose call staged no records is dropped at that same point, so a key never stands alone in a frame —
//! the log holds a request only alongside the effect that makes it worth remembering.
//! [`rollback`](Transaction::rollback) drops the claim with the records, and a window that answered a replay
//! refuses to commit at all ([`Kind::NotOpen`]), because appending a second copy of an answer the log already
//! holds would take a version for a call that changed nothing.
//!
//! The engine still holds symbols and not meanings, exactly as the store does, which is why `claim` is handed a
//! way to name one ([`Transaction::claim`]'s `named`) instead of reaching into a definition it must not have.
//!
//! One ask of the same milestone has no activation behind it at all. A migration is assembled by the engine above,
//! from a declaration, so it arrives through [`Transaction::authored`]: the bracket is declared rather than
//! absorbed, and nothing else about the window changes. A store's schema version can therefore move as one durable
//! fact with no plan having run, which is what
//! [`Record::Upgraded`] is there to state.
//!
//! [`Kind::UndoIncomplete`]: super::Kind::UndoIncomplete
//! [`Kind::NotOpen`]: super::Kind::NotOpen

use std::path::PathBuf;

use crate::dependency::{Delta, Entry, Held, Observer};
use crate::execution::Trace;
use crate::identity::SymbolId;
use crate::memory::{Answer, Binding, Record, Schema, Store, StoreHeader};
use crate::transaction::error::{Error, Kind};
use crate::transaction::isolation::{self, Movement, Standing, Verdict};
use crate::transaction::observed::ReadSet;
use crate::value::Value;

mod outcome;
#[cfg(test)]
mod tests;

pub use outcome::{Failure, Phase, Receipt};

/// One activation's records, and the version of the log they were reasoned from.
#[derive(Clone, Debug)]
pub struct Transaction {
    /// Where to probe the log. Captured at open, because the transaction is about *this* directory: a store
    /// handle cannot be moved onto another one, and holding the path says so.
    dir: PathBuf,
    header: StoreHeader,
    believed: u64,
    /// How long the log was at `believed`, which is what makes the probe a metadata call rather than a replay:
    /// a journal is only ever written by appending, so a file this handle left is the same file until its length
    /// says otherwise.
    believed_bytes: u64,
    reads: ReadSet,
    phase: Phase,
    /// Whether the activation retired `TX.BEGIN` and `TX.COMMIT`, as its transcript reported.
    began: bool,
    decided: bool,
    /// The facts the newer state contradicted, from the last [`Transaction::judge`] or refused
    /// [`Transaction::commit`].
    moved: Vec<Movement>,
    /// Why the movement list may be shorter than the read set, when the newer state could not be read back.
    caveat: Option<String>,
    /// What this window made durable, kept from the receipt so that a report built after the receipt moved can
    /// still say what the commit reached. `None` exactly when no frame was written on this window's behalf.
    changes: Option<Delta>,
    /// The request this window was opened to make idempotent, and the answer it computed. `None` for every call
    /// that was given no key, which is the ordinary case: a key is something a caller asks for.
    claimed: Option<Pending>,
    /// The key whose request the log already held, which ends this window: there is nothing to commit, and
    /// [`gate`](Transaction::gate) is what says so.
    replayed: Option<Box<[u8]>>,
}

/// One call a key names: the request, and the answer the activation gave it.
///
/// Held here rather than passed to [`commit`](Transaction::commit) as an argument because the two halves arrive at
/// different moments — the key before the call runs, the outputs after — and only the window is still there when
/// both are known.
#[derive(Clone, Debug)]
struct Pending {
    key: Box<[u8]>,
    operation: SymbolId,
    arguments: Vec<Binding>,
    outputs: Vec<Binding>,
}

impl Pending {
    /// The record the log will hold: the request and its answer, as one fact about a call.
    fn record(&self) -> Record {
        Record::executed(
            &self.key,
            self.operation,
            self.arguments.clone(),
            self.outputs.clone(),
        )
    }
}

/// What asking about an idempotency key produced.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Claim {
    /// No log this build can see has this key, so the call may run and become a transaction.
    Fresh,
    /// This exact request was answered already. The outputs are the ones the log holds, and nothing else about the
    /// call happens: no activation, no version, no byte.
    Replayed(Answer),
}

impl Transaction {
    /// Open a window over `store`, believing the version it acknowledges.
    ///
    /// The belief is taken from the store rather than passed in, because a transaction that believed a version
    /// the handle had never read would be a promise the process cannot keep: [`Store::commit_as`] writes what
    /// this says it read, and the log would then hold a frame that lies about its own past.
    pub fn open(store: &Store) -> Self {
        Transaction {
            dir: store.dir().to_path_buf(),
            header: store.header().clone(),
            believed: store.version(),
            believed_bytes: store.journal_bytes(),
            reads: ReadSet::new(),
            phase: Phase::Open,
            began: false,
            decided: false,
            moved: Vec::new(),
            caveat: None,
            changes: None,
            claimed: None,
            replayed: None,
        }
    }

    /// The version this transaction was reasoned from.
    pub fn believed(&self) -> u64 {
        self.believed
    }

    /// Open a window over `store` for a write set a subsystem is authoring itself, rather than one an activation
    /// produced.
    ///
    /// `gate` refuses a write set whose activation never bracketed it, because the bracket is what
    /// makes a commit mean *this call, as one unit* instead of *whatever this process happened to hold*. A
    /// migration has no activation to bracket it: no plan runs, so no `TX.BEGIN` or `TX.COMMIT` reaches a
    /// transcript and there is nothing to [`absorb`](Self::absorb). Declaring the bracket here — rather than
    /// inventing a transcript, or bypassing this engine with [`Store::commit`](crate::memory::Store::commit) —
    /// keeps the promise and says who made it: the coordinating subsystem, which is the only party that can speak
    /// for a write it is assembling itself.
    ///
    /// Isolation is untouched, and that is the point of routing a migration through here instead of straight to
    /// the store: the probe still runs, the verdict is still computed and the frame still states the version it
    /// read from. A rival that migrated first is refused before a byte is appended — as
    /// [`VersionMismatch`](crate::memory::Kind::VersionMismatch) rather than a version conflict, because the log
    /// has moved to a schema version this caller cannot name, which is the truer remedy: start again rather than
    /// retry this write set.
    ///
    /// The read set is empty, which is the honest description of a rewrite decided from a *declaration* rather
    /// than from values read: the belief about the version is what protects it, and a state that moved under the
    /// migration conflicts whether or not any particular cell did.
    pub fn authored(store: &Store) -> Self {
        let mut tx = Self::open(store);
        tx.began = true;
        tx.decided = true;
        tx
    }

    /// The length of the log at that version, which is the fact the probe is built on.
    pub fn believed_bytes(&self) -> u64 {
        self.believed_bytes
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn reads(&self) -> &ReadSet {
        &self.reads
    }

    /// The facts the log's newer state disagreed with, in the read set's own order.
    pub fn movements(&self) -> &[Movement] {
        &self.moved
    }

    /// How many of the read set's facts the newer state contradicted, out of [`reads`](Self::reads)' total.
    /// An empty list alongside a conflict is the case the *version* caught and the values did not — a fresh
    /// instance identity, which no read observes — and a report has to be able to say so rather than implying
    /// the transaction's facts were stale.
    pub fn conflicts(&self) -> usize {
        self.reads.conflicts()
    }

    /// Set when a refusal could not be explained because the newer state could not be read back. An empty
    /// [`movements`](Self::movements) list then has a reason attached rather than none.
    pub fn caveat(&self) -> Option<&str> {
        self.caveat.as_deref()
    }

    /// The facts this window's commit made durable, in the Dependency Engine's alphabet.
    ///
    /// `None` until a commit of this window succeeded, and that absence is the milestone-6 claim rather than an
    /// unimplemented case: a refused and a rolled-back transaction moved no fact, so they have no change set to
    /// hand over. A caller that has one and holds the definition's graph can settle exactly the answers it
    /// reached ([`Store::settle`](crate::memory::Store::settle)); a caller that does not is no worse off, because
    /// an answer re-asks its basis rather than trusting anyone to have swept it.
    pub fn changes(&self) -> Option<&Delta> {
        self.changes.as_ref()
    }

    /// Take the activation's transcript: what it was answered, and whether it bracketed itself.
    pub fn absorb(&mut self, trace: &[Trace]) {
        let marks = self.reads.absorb(trace);
        self.began |= marks.began;
        self.decided |= marks.decided;
    }

    /// Record who holds `value` for `field` right now.
    ///
    /// A caller that intends to claim a unique value asks this *before* the write set holds it, which is the only
    /// way a uniqueness promise survives two transactions: the records prove the value is unique in the state
    /// this transaction holds, and this proves nobody put it there in the state the log holds. The answer comes
    /// from the derived index of the *committed* half, which is what the believed version describes — reading it
    /// from the working half would count this activation's own unwritten claim as evidence about the world.
    pub fn promise_unique(
        &mut self,
        store: &Store,
        field: SymbolId,
        value: &Value,
    ) -> Result<(), crate::memory::Error> {
        let holders = store.indexes().holders(field, value)?;
        self.reads.holders(field, value, holders);
        Ok(())
    }

    /// Close the window: the activation is over, so its write set is finally countable.
    ///
    /// Idempotent, because [`commit`](Self::commit) and [`judge`](Self::judge) both need the same guarantee and a
    /// coordinator that concluded first must not be punished for being careful.
    pub fn conclude(&mut self) -> Result<(), Error> {
        match self.phase {
            Phase::Open => {
                self.phase = Phase::Concluded;
                Ok(())
            }
            Phase::Concluded => Ok(()),
            Phase::Committed | Phase::Refused | Phase::RolledBack => {
                Err(Error::closed("transaction", "the window"))
            }
        }
    }

    /// Ask the log how it stands against this transaction's belief, and use the read set to say what moved.
    ///
    /// Writes nothing, and does not consume the right to commit: a coordinator that wants to look before it
    /// decides can ask this and then [`commit`](Self::commit). A `Failure::Store` here means the log could not be
    /// read at all, which is why the return type is the commit's rather than a bare refusal.
    pub fn judge(&mut self, store: &Store, schema: Option<&Schema>) -> Result<Verdict, Failure> {
        self.gate(store).map_err(Failure::Refused)?;
        let standing = self.probe().map_err(Failure::Store)?;
        Ok(self.verdict(standing, schema))
    }

    /// Append the staged records as the transaction of the believed version, or refuse them.
    ///
    /// The order inside is the whole design: hold the directory's writer slot, probe, decide, then write. A commit
    /// that appended first and checked afterwards would have to undo a durable fact to be honest, which is the one
    /// thing an append-only log cannot do. A commit that checked, released, and then appended would be correct on
    /// the log it read and wrong about the one it wrote, which is why the slot is taken *before* the probe and
    /// carried to [`Store::commit_held`] rather than dropped in between: nothing in this process can put a frame
    /// on the file between this transaction deciding it is next and it saying so.
    ///
    /// The two checks the log cannot make are asked inside that admission, in the order their cost rises: the
    /// write set against the definition ([`Store::check_staged`]), which reads only these records, then every
    /// unique declaration against the working graph ([`Store::clash`]), which reads the whole state. Both are
    /// therefore decided about the same moment the verdict was, and both refuse before a byte is appended.
    ///
    /// A second writer therefore waits on the slot instead of racing, and is then refused by the *log* — reporting
    /// [`UAR050`](crate::diagnostic::code::TX_VERSION_CONFLICT) for having believed a superseded version — which is
    /// the outcome a caller can act on. Blocking is deliberate; refusing a commit because a queue was busy would
    /// turn an ordinary retryable conflict into a failure the transaction engine invented.
    ///
    /// [`Store::check_staged`]: crate::memory::Store::check_staged
    /// [`Store::clash`]: crate::memory::Store::clash
    pub fn commit(
        &mut self,
        store: &mut Store,
        schema: Option<&Schema>,
    ) -> Result<Receipt, Failure> {
        let records = self.gate(store).map_err(Failure::Refused)?;
        // Held to the end of this function. Everything between taking it and dropping it is one decision about
        // one directory, and the witness read below is the only store opening inside it — a shared one, which
        // asks no slot, so nothing here queues behind itself.
        let slot = store.slot();
        let admission = slot.hold();
        let standing = self.probe().map_err(Failure::Store)?;
        let verdict = self.verdict(standing, schema);
        if let Some(refusal) = verdict.refusal(self.believed, records) {
            self.phase = Phase::Refused;
            return Err(Failure::Refused(refusal));
        }
        // Nothing above this line touched the file. Everything below it either appends one frame or leaves the
        // log exactly as it found it.
        if records > 0 {
            // The definition is asked first, and about the write set alone. A cell this declaration does not permit
            // is a fact about these records rather than about the log or the graph, so refusing it here costs the
            // caller an amended retry — while committing it would have cost the directory its next open, which is
            // the only place the violation used to be found. Nothing below this line and above the append can
            // reach the file, so a refusal leaves no frame and no version.
            if let Some(schema) = schema {
                store.check_staged(schema).map_err(Failure::Store)?;
                // A duplicate is a fact about the state rather than about the log, so the verdict cannot report it
                // promised uniqueness, and an instruction that wrote the colliding cell could not see the row it
                // collides with. Asking here, after the verdict and while holding the slot, is the only point that
                // has all three — the declaration, the whole working graph, and the guarantee that the graph will
                // not move before the append. Refusing costs nothing: the records stay staged, no key is
                // journaled, no version is taken.
                let clash = store.clash(schema).map_err(Failure::Store)?;
                if let Some(clash) = clash {
                    self.phase = Phase::Refused;
                    return Err(Failure::Refused(Error::unique(&clash)));
                }
            }
            // A key travels with the records of the call it makes unrepeatable and never on its own. An activation
            // that wrote nothing has no effect to prevent twice, and the store's own rule is that a transaction
            // with no records takes no version — so a trapped call handed to this commit journals no key, and the
            // retry runs for real rather than being answered from a request that never happened.
            if let Some(pending) = &self.claimed {
                // The key joins the write set here, and not when it was claimed: above this line the transaction could
                // still be refused, and a key that outlived the answer it belongs to would make the retry of a call
                // that never happened look like the call itself.
                store.note_executed(pending.record());
            }
        }
        let commit = store
            .commit_held(&admission, self.believed)
            .map_err(Failure::Store)?;
        self.phase = Phase::Committed;
        self.changes = Some(commit.changes.clone());
        Ok(Receipt {
            version: commit.version,
            believed: commit.expects,
            records: commit.records,
            frame_bytes: commit.frame_bytes,
            reads: self.reads.len(),
            derived: self.reads.derived_reads(),
            changes: commit.changes,
        })
    }

    /// Ask the log whether this request has already been made, before the call runs.
    ///
    /// The question goes to the store, because the store owns the only thing that can answer it — the log — and not
    /// to a cache this process happens to hold. A key that was forgotten when the previous process exited is
    /// exactly the accident a caller pays for a key to prevent, which is why this lookup re-reads the file when a
    /// rival has committed into it ([`Store::proven`](crate::memory::Store::proven)).
    ///
    /// `named` renders a symbol for the refusal. This engine holds identifiers and no definition to read them
    /// against, and a person told that `0x3b1f…` already had the key cannot act on it — so the caller that has the
    /// IR supplies the naming, and the boundary between the two layers stays where milestone 2 put it.
    ///
    /// [`Claim::Replayed`] leaves the window unable to commit. A caller with a report to print takes the outputs
    /// from the answer and stops; the version, the byte count and the state are what they were.
    pub fn claim(
        &mut self,
        store: &mut Store,
        key: &[u8],
        operation: SymbolId,
        arguments: &[Binding],
        named: &dyn Fn(SymbolId) -> String,
    ) -> Result<Claim, Failure> {
        if self.phase.ended() {
            return Err(Failure::Refused(Error::closed(
                "transaction",
                "a key claim",
            )));
        }
        let proven = store.proven(key).map_err(Failure::Store)?;
        let Some(answer) = proven else {
            self.claimed = Some(Pending {
                key: key.to_vec().into_boxed_slice(),
                operation,
                arguments: arguments.to_vec(),
                outputs: Vec::new(),
            });
            return Ok(Claim::Fresh);
        };
        // The key is the caller's text and is compared as it was spelled, so a difference here means the same
        // string was handed to two different requests. Answering either one from the other's outputs would be
        // doing something the caller never asked and reporting it as the thing they did.
        //
        // A fresh claim this window made earlier is superseded rather than kept beside the answer: one window is
        // about one request, and a window holding both a promise to write and a log's refusal to let it would
        // have two stories to tell about the same call.
        let different_operation = answer.operation != operation;
        if different_operation || answer.arguments != arguments {
            return Err(Failure::Refused(Error::idempotency(
                key,
                &named(operation),
                &named(answer.operation),
                if different_operation {
                    "one key cannot name two operations"
                } else {
                    "one key cannot name the same operation asked twice with different arguments"
                },
            )));
        }
        self.claimed = None;
        self.replayed = Some(key.to_vec().into_boxed_slice());
        Ok(Claim::Replayed(answer))
    }

    /// Hand back what the call answered, so the window can journal it together with the request.
    ///
    /// Refused when no key was claimed: a key record with no request behind it is a bug's shape rather than a
    /// call's, and the log is not the place to record an inference about which one was meant.
    ///
    /// The outputs are stored and not written. Whether any of it reaches the file is the commit's decision, and a
    /// call that is later refused or rolled back leaves this window and its answer behind together.
    pub fn executed(&mut self, outputs: Vec<Binding>) -> Result<(), Error> {
        let Some(pending) = &mut self.claimed else {
            return Err(Error::not_open("transaction", "a key record"));
        };
        pending.outputs = outputs;
        Ok(())
    }

    /// The key this window is about: the one it claimed, or the one the log had already answered. A report has to
    /// name the request either way; whether a write set is expected behind it is what
    /// [`is_replayed`](Self::is_replayed) says.
    pub fn key(&self) -> Option<&[u8]> {
        self.claimed
            .as_ref()
            .map(|pending| &*pending.key)
            .or(self.replayed.as_deref())
    }

    /// Whether the log had already answered this request, which is the difference between a receipt that cost a
    /// version and one that cost nothing.
    pub fn is_replayed(&self) -> bool {
        self.replayed.is_some()
    }

    /// Cache a derived answer *through* this window rather than beside it.
    ///
    /// The rule is the cache's own and is not restated here: an [`Entry`] tagged above the version the store
    /// acknowledges is refused ([`DEP_ANSWER_UNCOMMITTED`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED)),
    /// because an answer computed for the version this window *hopes* to produce is a conclusion about a state a
    /// rival may still prevent from existing. What the window adds is who is told — a coordinator weighing a
    /// failure inside a transaction must separate "the file refused me" ([`Failure::Store`]) from "one of my
    /// derived answers is not yet trustworthy" ([`Failure::Reactive`]), and those two send a reader to different
    /// engines.
    ///
    /// Not `&mut self`, because the phase takes no part in the decision: the acknowledged version does. That is
    /// what makes the natural sequence work — offer the expected version and be refused, commit, offer the same
    /// answer again and have it held — since the commit is the event that turns a hoped-for state into the state.
    pub fn note_answer(
        &self,
        store: &mut Store,
        observer: Observer,
        held: Held,
        entry: Entry,
    ) -> Result<(), Failure> {
        store
            .note_answer(observer, held, entry)
            .map_err(Failure::Reactive)
    }

    /// Discard the write set, and prove that was the whole of what this transaction did.
    ///
    /// The proof is cheap and it is not decoration: after the discard the store must acknowledge exactly the
    /// version this transaction read from. If it acknowledges a later one, a commit happened inside this window
    /// — through this handle, by a caller that had a transaction open and wrote anyway — and the state being
    /// rolled *back* to no longer exists. That is [`Kind::UndoIncomplete`], reported rather than hidden, because
    /// a caller that cannot trust its rollback must stop rather than retry.
    ///
    /// A rollback settles no derived answer, and neither does a [`Failure::Refused`]. That is the claim the lazy
    /// Reactive region rests on: an answer was true of a *state*, and a transaction that never became the state
    /// moved no fact any basis was re-asked against, so sweeping its cache would be throwing away correct work and
    /// claiming an invalidation that never happened. The mechanism is not a branch in this method — it is that a
    /// basis is asked of the committed half, which neither a refusal nor a rollback touches, and that the records a
    /// rollback discards were never journaled at all.
    pub fn rollback(&mut self, store: &mut Store) -> Result<usize, Error> {
        if self.phase.ended() {
            return Err(Error::closed("rollback", "a rollback"));
        }
        let discarded = store.abort();
        self.phase = Phase::RolledBack;
        // A key dies with the records it was meant to travel with, so that a window nobody committed cannot be
        // asked to commit later — and so that the replay of a rolled-back call is refused rather than answered.
        self.claimed = None;
        self.replayed = None;
        if store.version() != self.believed {
            return Err(Error::undo(self.believed, store.version(), discarded));
        }
        Ok(discarded)
    }

    /// Close the window and check the write set is attributable to it, returning how many records are staged.
    ///
    /// A non-empty write set with no `TX.BEGIN` or no `TX.COMMIT` is refused before the log is consulted, so the
    /// bracket is what makes a commit mean "this call, as one unit" rather than "whatever this process happened
    /// to hold". An *empty* write set needs no bracket: a query takes no version, cannot conflict, and refusing
    /// it for lacking a transaction frame would make every read-only call an error.
    fn gate(&mut self, store: &Store) -> Result<usize, Error> {
        // A window that answered a replay is refused before anything is counted: its request is already on the
        // log, and a second frame for it would take a version to prove a fact the file had already proved.
        if let Some(key) = &self.replayed {
            return Err(Error::replayed(key));
        }
        self.conclude()?;
        let records = store.staged().len();
        if records > 0 && !self.began {
            return Err(Error::unbracketed("TX.BEGIN", records));
        }
        if records > 0 && !self.decided {
            return Err(Error::unbracketed("TX.COMMIT", records));
        }
        Ok(records)
    }

    /// What the log acknowledges right now, read without repairing anything.
    ///
    /// `Unmoved` is the answer on the common path and costs one metadata call; a file of a different length is
    /// replayed far enough to state its head.
    fn probe(&self) -> Result<Standing, crate::memory::Error> {
        isolation::probe(&self.dir, &self.header, self.believed_bytes)
    }

    /// Turn a probe into a verdict, re-reading the newer state only when the answer is that somebody else wrote.
    fn verdict(&mut self, standing: Standing, schema: Option<&Schema>) -> Verdict {
        let witness = match &standing {
            Standing::Moved(head)
                if head.classify(self.believed) == Some(Kind::VersionConflict) =>
            {
                match Store::open_shared(&self.dir, &self.header) {
                    // The witness is read and never written, so it asks for the reading door: this is the one
                    // place the engine opens a store it does not intend to change, and saying so is what lets a
                    // second reader stand beside it. Dropped before `verdict` returns, so the claim costs the
                    // caller's own write nothing.
                    Ok(store) => Some(store),
                    Err(error) => {
                        self.caveat = Some(format!(
                            "the newer state could not be read back to say which facts moved: {error}"
                        ));
                        None
                    }
                }
            }
            _ => None,
        };
        let verdict = isolation::decide(
            self.believed,
            standing,
            &mut self.reads,
            witness.as_ref(),
            schema,
        );
        self.moved = verdict.moved().to_vec();
        verdict
    }
}
