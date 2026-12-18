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

use std::fmt;
use std::path::PathBuf;

use crate::dependency::{Delta, Entry, Held, Observer};
use crate::diagnostic::{Diagnostic, code};
use crate::execution::Trace;
use crate::identity::SymbolId;
use crate::memory::{Answer, Binding, Record, Schema, Store, StoreHeader};
use crate::transaction::error::{Error, Kind};
use crate::transaction::isolation::{self, Movement, Standing, Verdict};
use crate::transaction::observed::ReadSet;
use crate::value::Value;

/// Where the window has got to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// The activation is running: facts may be absorbed and records staged.
    Open,
    /// The activation is over, so the write set is fixed and countable.
    Concluded,
    /// The records are on the log as one transaction.
    Committed,
    /// The log denied the belief, so the records were not appended. They are still staged, which is what makes
    /// [`Transaction::rollback`] the right next ask.
    Refused,
    /// Nothing of this transaction survives.
    RolledBack,
}

impl Phase {
    /// Whether the transaction has an ending, so that asking it anything else is a caller's mistake rather than
    /// a decision waiting to be made.
    pub fn ended(self) -> bool {
        matches!(self, Phase::Committed | Phase::RolledBack)
    }
}

/// What a committed transaction put on the log, and what it cost to find out.
///
/// `believed` travels with `version` because the pair *is* the transaction: "read 6, produced 7" is the sentence
/// a later conflict is defined against, and it is also the sentence that distinguishes a commit from
/// [`Store::commit`]'s uncoordinated form, which can only say the second half.
///
/// `changes` is the third sentence — "and these are the facts it moved" — in the Dependency Engine's alphabet
/// rather than the store's, so a caller holding a graph can settle answers without reading the log. Not `Copy`
/// since milestone 6: a receipt now owns a set.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Receipt {
    /// The version the log acknowledges now.
    pub version: u64,
    /// The version this transaction read from, which the log agreed it held.
    pub believed: u64,
    /// The records the write set held.
    pub records: usize,
    /// The bytes the frame added.
    pub frame_bytes: usize,
    /// How many facts the read set held.
    pub reads: usize,
    /// How many of them were conclusions rather than answers from the graph.
    pub derived: usize,
    /// What became durable, as changes. Empty exactly when [`Receipt::records`] is, because the store maps the
    /// records it wrote and nothing else.
    pub changes: Delta,
}

impl Receipt {
    /// Whether anything became durable. A query that ran through the same window takes no version and appends no
    /// frame, and a report must be able to say that without claiming a transaction.
    pub fn wrote(&self) -> bool {
        self.records > 0
    }
}

/// Why a commit did not happen — which of the three parties refused.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Failure {
    /// The transaction engine refused the write set. The log is exactly as it was and the records are still
    /// staged, so the caller's remedy is [`Transaction::rollback`] and then a fresh transaction.
    Refused(Error),
    /// The memory engine could not take the records: the file refused them, or a record disagrees with the graph
    /// it describes. This is the store's own code, not a transaction one, and the transaction's belief may well
    /// still be true — retrying it is a reasonable next ask where retrying a conflict is not.
    Store(crate::memory::Error),
    /// The Dependency Engine refused something about the derived answers this window is holding: an answer offered
    /// for a version the log has not acknowledged
    /// ([`DEP_ANSWER_UNCOMMITTED`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED)), or one whose basis no longer
    /// matches the state ([`DEP_ANSWER_STALE`](crate::diagnostic::code::DEP_ANSWER_STALE)).
    ///
    /// A third arm rather than a fourth `Kind`, because a band is what tells a reader which engine to go and fix:
    /// UAR05x is the log's ordering, UAR04x is the file's integrity and UAR06x is a derived answer's trust. A
    /// dependency failure dressed as a store failure would send a reader to the journal for a problem that lives
    /// in a cache — and the store already has to hold both kinds at once, which is what
    /// [`Integrity`](crate::memory::Integrity) is for.
    Reactive(crate::dependency::Error),
}

impl Failure {
    /// Whether asking again, against the current state, can succeed.
    pub fn is_caller_fault(&self) -> bool {
        match self {
            Failure::Refused(error) => error.kind.is_caller_fault(),
            Failure::Store(error) => error.kind.is_caller_fault(),
            Failure::Reactive(error) => error.kind.is_caller_fault(),
        }
    }

    /// The code a report prints, so a transaction failure, a store failure and a dependency failure are told
    /// apart by their bands rather than by which `Result` arm they arrived in.
    pub fn code(&self) -> &'static str {
        match self {
            Failure::Refused(error) => error.kind.code(),
            Failure::Store(error) => error.kind.code(),
            Failure::Reactive(error) => error.kind.code(),
        }
    }

    /// Which subsystem's reserved band the reported code sits in.
    ///
    /// Worked out from the code rather than from the arm, so a test that asks whether a `Reactive` failure
    /// reports from the dependency band is proving the mapping instead of restating it. `None` means a kind
    /// reported a code no band reserves, which is this build's bug. The suites that trigger every code in all
    /// three bands are the audit that notices, which is why the mapping is derived here rather than stated per arm.
    pub fn band(&self) -> Option<&'static str> {
        let reported = self.code();
        [
            ("transaction", code::TRANSACTION),
            ("memory", code::MEMORY),
            ("dependency", code::DEPENDENCY),
        ]
        .into_iter()
        .find(|(_, band)| band.contains(&reported))
        .map(|(name, _)| name)
    }

    pub fn diagnostic(&self) -> Diagnostic {
        match self {
            Failure::Refused(error) => error.diagnostic(),
            Failure::Store(error) => error.diagnostic(),
            Failure::Reactive(error) => error.diagnostic(),
        }
    }
}

/// The refusal, in the form a report prints.
///
/// Rendering the diagnostic rather than the enum keeps the band code in front (`UAR050[...]`) and makes the
/// two arms read the same way, which is what a coordinator needs: it has to say *why* a commit did not
/// happen, and which of the two engines said it.
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.diagnostic())
    }
}

impl std::error::Error for Failure {}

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
    /// The order inside is the whole design: probe, decide, then write. A commit that appended first and checked
    /// afterwards would have to undo a durable fact to be honest, which is the one thing an append-only log
    /// cannot do.
    pub fn commit(
        &mut self,
        store: &mut Store,
        schema: Option<&Schema>,
    ) -> Result<Receipt, Failure> {
        let records = self.gate(store).map_err(Failure::Refused)?;
        let standing = self.probe().map_err(Failure::Store)?;
        let verdict = self.verdict(standing, schema);
        if let Some(refusal) = verdict.refusal(self.believed, records) {
            self.phase = Phase::Refused;
            return Err(Failure::Refused(refusal));
        }
        // Nothing above this line touched the file. Everything below it either appends one frame or leaves the
        // log exactly as it found it.
        if records > 0 {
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
        let commit = store.commit_as(self.believed).map_err(Failure::Store)?;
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
                match Store::open(&self.dir, &self.header) {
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::dependency::{Basis, Part};
    use crate::execution::{Focus, Host};
    use crate::identity::ObjId;
    use crate::identity::fingerprint;
    use crate::transaction::observed::Observation;

    fn sym(text: &str) -> SymbolId {
        fingerprint(text)
    }

    fn scratch(tag: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("uar-tx-{}-{tag}-{nth}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory to write a store into");
        dir
    }

    fn done(dir: &Path) {
        std::fs::remove_dir_all(dir).ok();
    }

    fn header() -> StoreHeader {
        StoreHeader::of(
            sym("shop.app"),
            crate::identity::AppVersion::parse("1.0.0").expect("a strict version"),
        )
    }

    fn product() -> SymbolId {
        sym("shop.unit.product")
    }

    fn at(text: &str) -> crate::identity::AppVersion {
        crate::identity::AppVersion::parse(text).expect("a strict version")
    }

    fn stock() -> SymbolId {
        sym("shop.prop.product.stock")
    }

    /// A store with one committed product holding three of something.
    fn shelf(tag: &str) -> (PathBuf, Store) {
        let dir = scratch(tag);
        let mut store = Store::create(&dir, &header()).expect("an empty store");
        let obj = store.create(product());
        store.write(obj, stock(), Value::Int(3));
        store.commit().expect("one transaction");
        (dir, store)
    }

    /// A fresh handle on a committed directory, with one record staged by an activation that bracketed itself
    /// the way a command's plan does. This is one *process*: two of these on one directory is the race.
    fn staged(dir: &Path) -> (Store, Transaction) {
        let mut store = Store::open(dir, &header()).expect("the store the first writer committed");
        let mut tx = Transaction::open(&store);
        let obj = store.create(product());
        store.write(obj, stock(), Value::Int(9));
        tx.absorb(&[Trace::Began, Trace::Decided]);
        tx.conclude().expect("the activation is over");
        (store, tx)
    }

    #[test]
    fn a_window_believes_the_version_the_store_acknowledges() {
        let (dir, store) = shelf("believe");
        let tx = Transaction::open(&store);
        assert_eq!(tx.believed(), 1);
        assert_eq!(tx.believed_bytes(), store.journal_bytes());
        assert!(
            tx.believed_bytes() > 0,
            "a log is longer than its own absence"
        );
        assert_eq!(tx.phase(), Phase::Open);
        assert!(tx.reads().is_empty());
        assert!(tx.movements().is_empty());
        assert_eq!(tx.caveat(), None);
        done(&dir);
    }

    #[test]
    fn records_with_no_bracket_are_refused_before_the_log_is_asked() {
        let (dir, mut store) = shelf("unbracketed");
        let mut tx = Transaction::open(&store);
        let obj = store.create(product());
        store.write(obj, stock(), Value::Int(9));
        let error = tx
            .commit(&mut store, None)
            .expect_err("the write set was never opened as a transaction");
        let Failure::Refused(error) = error else {
            panic!("this is the transaction's own refusal, not the store's");
        };
        assert_eq!(error.kind, Kind::NotOpen);
        assert_eq!(error.kind.code(), "UAR052");
        assert!(error.kind.is_caller_fault());
        assert_eq!(
            store.version(),
            1,
            "the log was never consulted, let alone written"
        );
        assert_eq!(
            store.staged().len(),
            2,
            "the records are still there to be discarded"
        );
        done(&dir);
    }

    #[test]
    fn a_query_needs_no_bracket_because_it_takes_no_version() {
        let (dir, mut store) = shelf("query");
        let mut tx = Transaction::open(&store);
        let receipt = tx
            .commit(&mut store, None)
            .expect("an empty write set is a legal commit");
        assert!(!receipt.wrote());
        assert_eq!(receipt.version, 1);
        assert_eq!(receipt.believed, 1);
        assert_eq!(
            store.commits(),
            1,
            "no frame was appended for a call that changed nothing"
        );
        done(&dir);
    }

    #[test]
    fn a_transaction_that_committed_cannot_be_rolled_back() {
        let (dir, mut store) = shelf("twice");
        let mut tx = Transaction::open(&store);
        let obj = store.create(product());
        store.write(obj, stock(), Value::Int(4));
        tx.absorb(&[Trace::Began, Trace::Decided]);
        tx.commit(&mut store, None)
            .expect("the log still believed the same thing");
        let error = tx
            .rollback(&mut store)
            .expect_err("the records are durable now");
        assert_eq!(error.kind, Kind::NotOpen);
        assert!(error.to_string().contains("already ended"), "{error}");
        done(&dir);
    }

    #[test]
    fn losing_a_race_is_refused_and_the_winner_is_untouched() {
        let (dir, _) = shelf("race");
        // Two handles on one directory, each having read version 1. That is the shape of the accident, since
        // nothing in this subsystem takes a lock.
        let (mut mine, mut tx) = staged(&dir);
        let (mut theirs, mut rival) = staged(&dir);
        tx.commit(&mut mine, None)
            .expect("the first transaction wins by being first");
        let error = match rival.commit(&mut theirs, None) {
            Err(Failure::Refused(error)) => error,
            other => panic!("the second cannot overwrite a change it never read, got {other:?}"),
        };
        assert_eq!(error.kind, Kind::VersionConflict);
        assert_eq!(error.kind.code(), "UAR050");
        assert!(error.kind.is_caller_fault(), "asking again can work");
        assert!(error.to_string().contains("read version 1"), "{error}");
        assert!(error.to_string().contains("holds 2"), "{error}");
        assert_eq!(mine.version(), 2, "the winner's own handle is what moved");
        assert_eq!(
            theirs.version(),
            1,
            "and the loser's is untouched, because the refusal wrote nothing"
        );
        assert_eq!(
            theirs.staged().len(),
            2,
            "its records are still staged, awaiting a discard"
        );
        done(&dir);
    }

    #[test]
    fn a_refused_transaction_can_still_be_discarded() {
        let (dir, _) = shelf("discard");
        let (mut store, mut tx) = staged(&dir);
        let (mut rival_store, mut rival) = staged(&dir);
        rival
            .commit(&mut rival_store, None)
            .expect("one of them commits");
        let error = match tx.commit(&mut store, None) {
            Err(Failure::Refused(error)) => error,
            other => panic!("the second writer must be refused, got {other:?}"),
        };
        assert_eq!(error.kind, Kind::VersionConflict);
        assert_eq!(tx.phase(), Phase::Refused);
        let again = match tx.commit(&mut store, None) {
            Err(Failure::Refused(error)) => error,
            other => panic!("a refused transaction must not get a second frame, got {other:?}"),
        };
        assert_eq!(again.kind, Kind::NotOpen);
        assert_eq!(again.kind.code(), "UAR052");
        assert_eq!(
            tx.phase(),
            Phase::Refused,
            "and asking did not hand the belief back"
        );
        assert_eq!(
            tx.rollback(&mut store)
                .expect("a refused transaction may still be discarded"),
            2,
            "the records never became the log's, so they are still here to throw away"
        );
        assert!(store.is_clean());
        let after = Store::open(&dir, &header()).expect("the directory, read back");
        assert_eq!(
            after.commits(),
            2,
            "one from the shelf and one from the winner: the loser added nothing"
        );
        done(&dir);
    }

    #[test]
    fn a_rollback_proves_the_store_came_back_to_the_version_it_read() {
        let (dir, mut store) = shelf("rollback");
        let mut tx = Transaction::open(&store);
        let obj = store.create(product());
        store.write(obj, stock(), Value::Int(7));
        tx.absorb(&[Trace::Began, Trace::Decided]);
        assert_eq!(
            tx.rollback(&mut store).expect("nothing reached the log"),
            2,
            "the two records are what was discarded"
        );
        assert_eq!(tx.phase(), Phase::RolledBack);
        assert_eq!(store.commits(), 1);
        assert!(store.is_clean());
        done(&dir);
    }

    #[test]
    fn a_commit_inside_its_own_window_is_the_frameworks_own_bug_and_says_so() {
        let (dir, mut store) = shelf("selfcommit");
        let mut tx = Transaction::open(&store);
        let obj = store.create(product());
        store.write(obj, stock(), Value::Int(7));
        tx.absorb(&[Trace::Began, Trace::Decided]);
        // A coordinator that committed through the handle while a transaction was open has destroyed the state
        // the rollback would return to. Reporting that is the only honest answer.
        store
            .commit_as(tx.believed())
            .expect("the uncoordinated form still writes");
        let error = tx
            .rollback(&mut store)
            .expect_err("the version moved underneath the transaction");
        assert_eq!(error.kind, Kind::UndoIncomplete);
        assert_eq!(error.kind.code(), "UAR054");
        assert!(
            !error.kind.is_caller_fault(),
            "the log is the damaged thing"
        );
        done(&dir);
    }

    #[test]
    fn a_window_over_an_empty_directory_believes_version_zero_and_commits() {
        let dir = scratch("fresh");
        let mut store = Store::create(&dir, &header()).expect("a store with no transactions");
        let mut tx = Transaction::open(&store);
        assert_eq!(tx.believed(), 0);
        let obj = store.create(product());
        store.write(obj, stock(), Value::Int(1));
        tx.absorb(&[Trace::Began, Trace::Decided]);
        let receipt = tx
            .commit(&mut store, None)
            .expect("nothing can be ahead of version 0");
        assert_eq!(receipt.version, 1);
        assert_eq!(receipt.believed, 0);
        assert!(receipt.wrote());
        assert_eq!(receipt.records, 2);
        assert!(receipt.frame_bytes > 0);
        assert_eq!(
            receipt.reads, 0,
            "the window was told nothing by the activation"
        );
        assert_eq!(receipt.derived, 0);
        done(&dir);
    }

    #[test]
    fn a_refused_transaction_retries_against_the_version_the_log_now_holds() {
        // The hint on a conflict says to re-read and run again, so that remedy has to be reachable rather than
        // merely asserted. A fresh handle is what a fresh process is.
        let (dir, _) = shelf("retry");
        let (mut store, mut tx) = staged(&dir);
        let (mut rival_store, mut rival) = staged(&dir);
        rival
            .commit(&mut rival_store, None)
            .expect("the other writer gets there first");
        let failure = tx
            .commit(&mut store, None)
            .expect_err("and this one is refused");
        assert!(matches!(failure, Failure::Refused(_)));
        assert_eq!(failure.code(), "UAR050");
        assert!(
            failure.is_caller_fault(),
            "a lost race is the one refusal a retry clears"
        );
        let mut again = Store::open(&dir, &header()).expect("the winner's state, read back");
        assert_eq!(again.version(), 2);
        let mut retry = Transaction::open(&again);
        let obj = again.create(product());
        again.write(obj, stock(), Value::Int(11));
        retry.absorb(&[Trace::Began, Trace::Decided]);
        let receipt = retry
            .commit(&mut again, None)
            .expect("the retried transaction believed the version the log now holds");
        assert_eq!(receipt.version, 3);
        assert_eq!(receipt.believed, 2);
        done(&dir);
    }

    #[test]
    fn a_promise_about_a_unique_value_is_kept_as_a_fact_about_the_committed_state() {
        let (dir, store) = shelf("unique");
        let mut tx = Transaction::open(&store);
        tx.promise_unique(&store, stock(), &Value::Int(3))
            .expect("the index answers for a stored field");
        assert_eq!(tx.reads().len(), 1);
        let Observation::Holders { saw, value, .. } =
            tx.reads().facts().next().expect("the promise")
        else {
            panic!("a predicate read was recorded");
        };
        assert_eq!(*value, Value::Int(3));
        assert_eq!(*saw, 1, "one product held it when the promise was made");
        // Asking for a value the format cannot carry is the store's refusal, not the transaction's.
        let unencodable = Value::Missing;
        assert!(tx.promise_unique(&store, stock(), &unencodable).is_err());
        assert_eq!(tx.reads().len(), 1, "and the failed ask added no fact");
        done(&dir);
    }

    #[test]
    fn judging_does_not_take_the_right_to_commit() {
        let (dir, mut store) = shelf("judge");
        let mut tx = Transaction::open(&store);
        let obj = store.create(product());
        store.write(obj, stock(), Value::Int(5));
        tx.absorb(&[Trace::Began, Trace::Decided]);
        let verdict = tx.judge(&store, None).expect("the probe is not a decision");
        assert!(verdict.is_committable());
        assert_eq!(verdict.at(), 1);
        assert!(
            !verdict.replayed() && verdict.head().is_none(),
            "an untouched log was answered by its length, which is the whole point of the probe"
        );
        assert_eq!(tx.phase(), Phase::Concluded, "looking is not committing");
        tx.commit(&mut store, None)
            .expect("and the commit is still available");
        done(&dir);
    }

    #[test]
    fn a_record_of_the_write_set_is_not_a_fact_the_transaction_read() {
        // The transcript is the engine's, and it records answers. A coordinator that absorbed a transcript and
        // then staged a write must not find the new value in its own read set, or a conflict would be reported
        // against a fact nobody was told.
        let (dir, mut store) = shelf("own");
        let mut tx = Transaction::open(&store);
        let obj = store.create(product());
        store.write(obj, stock(), Value::Int(9));
        tx.absorb(&[
            Trace::Began,
            Trace::field(Focus::Instance(obj), stock(), Some(Value::Int(3))),
        ]);
        assert_eq!(tx.reads().len(), 1);
        assert_eq!(tx.reads().authoritative_reads(), 1);
        let failure = tx
            .commit(&mut store, None)
            .expect_err("TX.COMMIT never retired");
        assert_eq!(failure.code(), "UAR052");
        assert!(
            tx.reads().cells().count() >= 1,
            "the read set survived the refusal"
        );
        done(&dir);
    }

    /// A derived answer, named as the definition would name it, that the tests below cache and refuse.
    fn worth() -> Observer {
        Observer::Derived(sym("shop.derived.worth"))
    }

    /// The shelf's one committed product, taken by identity rather than by position.
    fn shelved(store: &Store) -> ObjId {
        let mut objs = Host::members(store, product());
        assert_eq!(objs.len(), 1, "the shelf was built with one product");
        objs.pop().expect("which one")
    }

    /// What that answer was computed from: one cell, seen as the committed state still holds it.
    fn basis(obj: ObjId) -> Basis {
        let mut basis = Basis::new();
        basis.push(Part::cell(stock(), obj, Some(Value::Int(3))));
        basis
    }

    #[test]
    fn an_answer_offered_through_a_window_waits_for_the_version_the_log_acknowledges() {
        // UAR064 reaches a caller *here*, through the transaction, because this is where a coordinator is
        // reasoning about a version that does not exist yet.
        let (dir, mut store) = shelf("uncommitted");
        let obj = shelved(&store);
        let mut tx = Transaction::open(&store);
        let extra = store.create(product());
        store.write(extra, stock(), Value::Int(4));
        tx.absorb(&[Trace::Began, Trace::Decided]);
        let entry = Entry::new(Value::Int(3), basis(obj), tx.believed() + 1);
        let failure = tx
            .note_answer(&mut store, worth(), Held::instance(obj), entry.clone())
            .expect_err("the version this window hopes to produce is not a state the log holds");
        assert!(matches!(failure, Failure::Reactive(_)));
        assert_eq!(failure.code(), "UAR064");
        assert_eq!(
            failure.band(),
            Some("dependency"),
            "and the band names the engine to go and fix"
        );
        assert!(
            failure.is_caller_fault(),
            "caching early is an ordering mistake, which is what a retry is for"
        );
        assert_eq!(
            store.answers().len(),
            0,
            "a refused cache write holds no answer"
        );
        let receipt = tx
            .commit(&mut store, None)
            .expect("nothing else wrote to this directory");
        assert_eq!(receipt.version, 2);
        tx.note_answer(&mut store, worth(), Held::instance(obj), entry)
            .expect("the same answer, one commit later, is the state's own");
        assert_eq!(store.answers().len(), 1);
        assert!(
            store.answer_at(worth(), obj).is_serve(),
            "and it serves, because no cell behind its basis moved while the window was open"
        );
        done(&dir);
    }

    #[test]
    fn a_refused_commit_and_a_rollback_invalidate_no_answer() {
        // The milestone-6 counterpart of "a refusal appended nothing", and the reason the cache may stay lazy.
        // A rival's write touched a different product, so the honest answer is that the loser's work expired
        // nothing — a sweep keyed on "a commit happened" would be wrong here, and is the approximation this
        // milestone exists to remove.
        let (dir, mut store) = shelf("refuse");
        let obj = shelved(&store);
        store
            .note_answer(
                worth(),
                Held::instance(obj),
                Entry::new(Value::Int(3), basis(obj), store.version()),
            )
            .expect("an answer at the acknowledged version is cacheable");
        let (mut theirs, mut rival) = staged(&dir);
        rival
            .commit(&mut theirs, None)
            .expect("the other handle gets there first");
        let mut loser = Transaction::open(&store);
        let other = store.create(product());
        store.write(other, stock(), Value::Int(6));
        loser.absorb(&[Trace::Began, Trace::Decided]);
        let failure = match loser.commit(&mut store, None) {
            Err(failure) => failure,
            Ok(receipt) => {
                panic!("the log moved past this window, so it must be refused: {receipt:?}")
            }
        };
        assert!(matches!(failure, Failure::Refused(_)));
        assert_eq!(failure.band(), Some("transaction"));
        assert_eq!(
            loser.changes(),
            None,
            "a refused window has no change set, because it made nothing durable"
        );
        assert_eq!(
            loser
                .rollback(&mut store)
                .expect("a refused transaction may still be discarded"),
            2
        );
        assert_eq!(
            store.answers().len(),
            1,
            "the losing window's records were never the state, so they expired no answer"
        );
        assert!(
            store.answer_at(worth(), obj).is_serve(),
            "and it is still true of the state this handle holds"
        );
        done(&dir);
    }

    #[test]
    fn each_arm_reports_the_band_of_the_engine_that_refused() {
        // Three arms, three subsystems, and a report that must not send a reader to the wrong file. The mapping is
        // checked against the bands themselves rather than against this enum's shape, so an arm that started
        // reporting another engine's code would fail here instead of in a log a person reads.
        let (dir, mut store) = shelf("bands");
        let refused = Failure::Refused(Error::conflict(1, 2, 1));
        let mut tx = Transaction::open(&store);
        let stored = Failure::Store(
            tx.promise_unique(&store, stock(), &Value::Missing)
                .expect_err("the store will not index what it cannot encode"),
        );
        let obj = shelved(&store);
        let hoped = store.version() + 1;
        let reactive = tx
            .note_answer(
                &mut store,
                worth(),
                Held::instance(obj),
                Entry::new(Value::Int(3), basis(obj), hoped),
            )
            .expect_err("a version the log has not proved");
        assert_eq!(refused.band(), Some("transaction"));
        assert_eq!(refused.code(), "UAR050");
        assert_eq!(stored.band(), Some("memory"));
        assert_eq!(reactive.band(), Some("dependency"));
        assert_eq!(reactive.code(), "UAR064");
        for failure in [&refused, &stored, &reactive] {
            let reported = failure.code();
            let owners = [code::TRANSACTION, code::MEMORY, code::DEPENDENCY]
                .iter()
                .filter(|band| band.contains(&reported))
                .count();
            assert_eq!(
                owners, 1,
                "{reported} is reserved by exactly one engine, and this one says which: {failure}"
            );
            assert!(
                failure.diagnostic().to_string().contains(reported),
                "a report prints the code, not just the sentence"
            );
        }
        // The delta the plan promised a receipt would carry: what the frame made durable, in the change alphabet.
        assert_eq!(tx.changes(), None, "this window has committed nothing yet");
        let extra = store.create(product());
        store.write(extra, stock(), Value::Int(8));
        tx.absorb(&[Trace::Began, Trace::Decided]);
        let receipt = tx
            .commit(&mut store, None)
            .expect("the log still believes what this window read");
        assert_eq!(
            receipt.changes.len(),
            2,
            "one instance came into being and one cell moved: {:?}",
            receipt.changes
        );
        assert_eq!(
            tx.changes(),
            Some(&receipt.changes),
            "the window keeps the set it handed the receipt"
        );
        done(&dir);
    }

    #[test]
    fn an_authored_window_brackets_itself_and_still_loses_a_race() {
        // A migration has no activation to bracket it: no plan runs, so no `TX.BEGIN` or `TX.COMMIT` ever reaches a
        // transcript. `authored` retires that one requirement, and the test's second half is that it retires no
        // other — a window that declared its own bracket still cannot write over a version it never read.
        let (dir, mut store) = shelf("authored");
        let from = header().version;
        let to = at("1.1.0");
        // The same write set through an ordinary window is refused, which is the rule being excepted.
        let mut plain = Transaction::open(&store);
        let stray = store.create(product());
        store.write(stray, stock(), Value::Int(1));
        let error = plain
            .commit(&mut store, None)
            .expect_err("nothing bracketed these records");
        assert_eq!(error.code(), "UAR052");
        assert_eq!(
            plain
                .rollback(&mut store)
                .expect("the refusal appended nothing"),
            2,
            "and the write set is still there to discard"
        );
        // A second handle on the same directory, believing the same version: two processes, neither of which
        // knows about the other. Nothing in this subsystem takes a lock, so the race has to be lost out loud.
        let mut theirs = Store::open(&dir, &header()).expect("the same directory, read again");
        let mut tx = Transaction::authored(&store);
        let obj = store.create(product());
        store.write(obj, stock(), Value::Int(7));
        store.note_upgraded(from, to);
        let receipt = tx
            .commit(&mut store, None)
            .expect("an authored window may commit what it declared");
        assert_eq!(
            receipt.records, 3,
            "the step rides the frame of the cells it followed"
        );
        assert_eq!(
            receipt.changes.len(),
            2,
            "a step moved no fact an answer could have read: {:?}",
            receipt.changes
        );
        assert_eq!(store.version(), 2);
        assert_eq!(
            store.header().version,
            to,
            "the handle is at the version its log now records"
        );
        // The loser staged its own step from the same belief and arrives second.
        let mut rival = Transaction::authored(&theirs);
        let obj = theirs.create(product());
        theirs.write(obj, stock(), Value::Int(3));
        theirs.note_upgraded(from, to);
        let failure = match rival.commit(&mut theirs, None) {
            Err(Failure::Store(error)) => error,
            other => panic!("a second migrater must not append a second step, got {other:?}"),
        };
        // The refusal arrives from the memory engine rather than the transaction one, and that is the truer
        // sentence: the log is no longer at a version this caller's definition can name, so the remedy is to
        // start over — where startup now classifies the store as current — and not to retry this write set.
        assert_eq!(failure.kind, crate::memory::Kind::VersionMismatch);
        assert_eq!(failure.kind.code(), "UAR035");
        assert!(
            failure.kind.is_caller_fault(),
            "the caller's definition is the thing that has to catch up"
        );
        assert_eq!(
            theirs.commits(),
            1,
            "the loser appended nothing, step included"
        );
        assert_eq!(
            theirs.version(),
            1,
            "and its handle still believes version 1"
        );
        assert_eq!(
            rival
                .rollback(&mut theirs)
                .expect("a refused step may still be discarded"),
            3,
            "its records are still staged, awaiting the discard"
        );
        drop(store);
        let reopened = Store::open(
            &dir,
            &StoreHeader {
                version: to,
                ..header()
            },
        )
        .expect("the migrated store opens as the version it reached");
        assert_eq!(reopened.commits(), 2);
        assert_eq!(reopened.header().version, to);
        Store::open(&dir, &header())
            .expect_err("and a definition still at the created version is refused");
        done(&dir);
    }
}
