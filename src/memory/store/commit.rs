//! Making a write set durable: the append path, its rollback, and the receipt it returns.
//!
//! The methods here live apart from the store's accessors on purpose — they are the transaction boundary. They
//! reach the store's private halves directly (this module is a descendant of [`Store`]'s defining module) and
//! reuse the proof [`verify_staged`](super::Store::verify_staged) already performs rather than re-checking it.

use crate::dependency::{Change, Delta};
use crate::diagnostic::Loc;
use crate::memory::error::{Error, Kind};
use crate::memory::index::Indexes;
use crate::memory::lock::Admission;
use crate::memory::record::{Record, Scope};
use crate::memory::store::Store;

/// What one commit put on the log, as the store that wrote it can account for it.
///
/// A receipt rather than a version number, because a caller that had to *decide* whether to commit wants to say
/// afterwards what the decision cost: how many records became one transaction, and how many bytes that added.
/// `expects` is kept so a report can name both halves of the promise — "this transaction read version 6 and
/// produced version 7" — which is the sentence a conflict is defined by.
///
/// `changes` is the same write set in the dependency engine's alphabet, which is the only reason a caller that
/// never looked at the records can still settle exactly the answers that died. It is a [`Delta`] rather than a
/// count, because "3 records" cannot be reconciled with a schedule. Not `Copy` since milestone 6 for that
/// reason: a receipt now owns a set.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Commit {
    /// The version the log acknowledges after this commit.
    pub version: u64,
    /// The version the caller claimed the state was at when it reasoned out its records.
    pub expects: u64,
    /// The records the write set held. Zero means the commit appended nothing.
    pub records: usize,
    /// The bytes the frame added to the log, checksum and length included.
    pub frame_bytes: usize,
    /// What became durable, as changes. Empty exactly when [`Commit::records`] is, except for a frame whose only
    /// record was a key: a command that computed an answer and moved no cell has written something the log has to
    /// remember and nothing the dependency engine has to expire.
    pub changes: Delta,
}

impl Store {
    /// Make the staged write set durable, as one transaction, and return the version it produced.
    ///
    /// Committing nothing is legal and costs nothing: an activation that only read has no business taking a
    /// version, and the log refuses an empty frame for exactly that reason. The proof still runs, because a
    /// working half that has drifted from the committed one with nothing staged is the same bug — a mutation
    /// that never became a record — and writing it would serve a state the log cannot produce.
    ///
    /// A failed write leaves the staged records in place and the committed half untouched: the same position a
    /// failed commit leaves any write-ahead log, from which the caller may retry or
    /// [`abort`](Store::abort).
    ///
    /// This is the uncoordinated form: the transaction is recorded as having read the version this store already
    /// holds. A caller that wants its write set *tested* against the file commits through
    /// [`commit_as`](Store::commit_as), which is what
    /// [`Transaction::commit`](crate::transaction::Transaction::commit) calls.
    pub fn commit(&mut self) -> Result<u64, Error> {
        let expects = self.version;
        self.commit_as(expects).map(|commit| commit.version)
    }

    /// Append the staged write set as the transaction of a caller that read from `expects`.
    ///
    /// The store cannot decide that `expects` is *allowed* — it is holding one version, and the file may hold
    /// another, which is why the transaction engine probes the log before calling this. What the store does is
    /// write the number down, so the claim survives the process and the next recovery can audit it
    /// ([`isolation::history`](crate::transaction::isolation::history)).
    ///
    /// The cache is deliberately not swept here. The commit's [`Delta`] goes back on the receipt so that a caller
    /// holding the definition's graph can settle exactly the answers it reached
    /// ([`settle`](Store::settle)), and every other answer survives — dropping entries by version instead would
    /// throw away every derived value on every write, which is the approximation this milestone exists to remove.
    /// What is unfalsifiable is the basis check at the next question, so nothing is served stale by this being
    /// lazy.
    ///
    /// The key ledger *is* updated here, and by the records that just went to the file rather than by a separate
    /// promise: the ledger is what `proven` answers from, and a commit that wrote a key without folding it in
    /// would leave this handle disagreeing with its own log until the next open.
    ///
    /// The whole of it runs inside the directory's writer slot, taken here and released when this returns. Taking
    /// it around only the `write_all` would leave the ordering this exists to decide — who is next in the
    /// sequence — open to two handles reasoning at once.
    pub fn commit_as(&mut self, expects: u64) -> Result<Commit, Error> {
        let slot = self.slot();
        let admission = slot.hold();
        self.commit_held(&admission, expects)
    }

    /// `commit_as` for a caller that has already taken the directory's writer slot and is deciding about more
    /// than the append.
    ///
    /// [`Transaction::commit`](crate::transaction::Transaction::commit) is that caller: it probes the log, works
    /// out its verdict, holds the write set against the definition and every unique declaration against the
    /// working graph, and then appends. Every one of those steps has to be about the same moment or the decision
    /// it reports is one the file never held.
    /// Splitting the two halves out here is what lets a transaction hold one admission across them without
    /// re-entering a slot it already owns — a standard [`Mutex`](std::sync::Mutex) is not reentrant, so a
    /// nested acquisition would deadlock the first commit that needed it.
    ///
    /// Refuses [`Kind::InUse`] for an admission taken against a different directory: an `Ok` from this means the
    /// frame went to *this* store's log, and a borrowed slot could not mean that even if it were free.
    pub fn commit_held(&mut self, admission: &Admission, expects: u64) -> Result<Commit, Error> {
        if !admission.is_of(&self.slot()) {
            return Err(Error::new(
                Kind::InUse,
                Loc::field(["store", "lock"]),
                "lock",
                format!(
                    "the writer slot being held belongs to a different directory than {} is, so its append \
                     would not be the one this handle decided about",
                    self.dir.display()
                ),
            ));
        }
        let verified = self.verify_staged()?;
        if self.staged.is_empty() {
            return Ok(Commit {
                version: self.version,
                expects,
                records: 0,
                frame_bytes: 0,
                changes: Delta::new(),
            });
        }
        // After the empty case, because an activation that changed nothing writes nothing and therefore needs no
        // permission: the guard is about changing a state, not about touching a file.
        self.writable()?;
        let records = self.staged.len();
        let changes = Self::delta(&self.staged);
        let frame_bytes = self.journal.commit_as(expects, &self.staged)?;
        self.version = self.journal.version();
        // The store's own belief follows the log's. Reading it back rather than inspecting the write set keeps one
        // definition of *which version is this at* — the journal's — and a frame that carried no step leaves this
        // assignment as a no-op, which is why no migration detection is needed here.
        self.header.version = self.journal.reached();
        // Publish the graph the proof above folded and verified, rather than cloning `working` again: it is
        // digest-equal to `working` (that equality was the check) and the write set's `Executed`/`Upgraded`
        // records fold as no-ops, so this is the same state the log now describes — with one fewer O(state) copy.
        self.committed = verified;
        for record in &self.staged {
            self.keys.note(record, self.version);
        }
        self.staged.clear();
        self.indexes = Indexes::build(&self.committed, self.version)?;
        Ok(Commit {
            version: self.version,
            expects,
            records,
            frame_bytes,
            changes,
        })
    }

    /// Throw away the staged write set, leaving the committed state exactly as it was.
    ///
    /// Returns how many records were discarded, because a report that says "the call was rolled back" should
    /// be able to say what that cost. The identities those records minted are not reusable: the counters moved
    /// with `working`, and [`Host::create`](crate::execution::Host::create) hands out what the surviving state
    /// will still be after the discard. Only a sequence that was never committed can be handed out twice, and
    /// this is the one place that is permitted to.
    ///
    /// # Why this copies rather than undoing the write set
    ///
    /// An undo log is the cheaper thing to build and is deliberately not here. Two reasons, and the second is the
    /// one that decides:
    ///
    /// * The records that a rollback would have to invert do not carry what they destroyed. The journal's grammar
    ///   says an [`Record::Erase`] takes an instance's cells and a [`Record::Unlink`] takes an edge's attributes
    ///   with it — those are facts about what happened, which is what replay needs — so undoing one needs a
    ///   *prior image* that the write set does not hold. Keeping one means a second, in-memory log beside the
    ///   journaled one, and the two must never disagree.
    /// * While [`invoke`](crate::execution::Runtime::invoke) snapshots the host before every activation — which it
    ///   must, to recover from a panic in a host it does not know — the whole-state copy happens on the way in
    ///   whether or not `abort` copies on the way out. Undo would remove one of two copies and add a place for a
    ///   rollback bug to live.
    ///
    /// So the copy stays until the Lifecycle Engine owns startup and can decide whether an activation needs a
    /// snapshot at all. What is not in doubt is correctness: `abort` restores the working half from the committed
    /// one, which is the half the log can prove. A transaction that loses a race therefore pays a clone, and
    /// [`Transaction::rollback`](crate::transaction::Transaction::rollback) says so.
    ///
    /// # The cached answers are not swept, and that is the claim
    ///
    /// The Reactive region keeps every answer it held when the activation began, because a basis is re-asked of
    /// `committed` and this call does not move `committed`. A staged write that is discarded here never became a
    /// state, so it never expired anything — which is the milestone-6 counterpart of milestone 5's "a refusal
    /// appended nothing". An answer *computed* during the discarded activation stays servable for the same
    /// reason: it was evaluated over the committed facts, and those are still the facts. Where a caller restores
    /// a whole store clone instead of calling this — which is what
    /// [`invoke`](crate::execution::Runtime::invoke) does on a trap — the cache goes backwards with the clone,
    /// since [`Cache`](crate::dependency::Cache) is `Clone` for exactly that.
    pub fn abort(&mut self) -> usize {
        let discarded = self.staged.len();
        self.staged.clear();
        self.working = self.committed.clone();
        discarded
    }

    /// The write set as the dependency engine sees it.
    ///
    /// This is the mapping that is deliberately *not* on
    /// [`Change`]'s own variants: a [`Record`] says what became durable and a
    /// [`Change`] says which answers die, and only this layer knows both alphabets. Two places the mapping is
    /// not one-to-one, and both are decisions rather than gaps:
    ///
    /// * An [`Record::Erase`] yields a [`Change::Member`] and **no** [`Change::Cell`] per cell that went with it.
    ///   The [`Record::Unlink`]s the store writes *before* the erase carry every declared reach into the
    ///   instance, and an answer's basis reads a foreign cell through a hop it also records — so the vanished
    ///   cells are reached through the membership and the links, and inventing a change per cell would make a
    ///   delete look like a rewrite of the graph.
    /// * A [`Scope::Edge`] cell maps to [`Change::Attribute`] and not to [`Change::Cell`], the same distinction
    ///   [`Held`](crate::dependency::Held) draws about an answer: two relations may join one pair, so an attribute
    ///   belongs to a pair *under* a relation.
    ///
    /// * A [`Set`](Record::Set) and an [`Unset`](Record::Unset) map alike, because a change names which fact moved
    ///   and not how: an answer computed from an absent cell expires when the cell gains a value, and one computed
    ///   from a value expires when the cell is cleared. Both are the same `Cell`.
    /// * A [`Record::Executed`] maps to **nothing**. A key says which request was
    ///   answered and names no instance, so there is no fact an answer could have read through it: expiring
    ///   anything because a caller retried a command would make idempotency cost the very laziness milestone 6
    ///   bought.
    /// * A [`Record::Upgraded`] maps to nothing, for the same reason in a
    ///   different shape: a step is a fact about the file and not about a cell. The cells a migration moved are
    ///   [`Unset`](Record::Unset) and [`Set`](Record::Set) records and expire everything that read them — which is
    ///   the point: the step itself must not additionally expire the world, or a migration would look like a
    ///   rebuild to every derived answer in the store.
    ///
    /// [`Record::Erase`]: crate::memory::Record::Erase
    /// [`Record::Unlink`]: crate::memory::Record::Unlink
    /// [`Record::Set`]: crate::memory::Record::Set
    /// [`Unset`](Record::Unset): crate::memory::Record::Unset
    pub fn delta(records: &[Record]) -> Delta {
        let mut changes = Delta::new();
        for record in records {
            match record {
                Record::Create { obj } | Record::Erase { obj } => {
                    changes.push(Change::Member { obj: *obj });
                }
                Record::Link { relation, from, to } | Record::Unlink { relation, from, to } => {
                    changes.push(Change::Edge {
                        relation: *relation,
                        from: *from,
                        to: *to,
                    })
                }
                Record::Executed { .. } => {}
                Record::Upgraded { .. } => {}
                Record::Set { scope, .. } | Record::Unset { scope } => match scope {
                    Scope::Instance { obj, field } => {
                        changes.push(Change::Cell {
                            field: *field,
                            obj: *obj,
                        });
                    }
                    Scope::Edge {
                        relation,
                        from,
                        to,
                        field,
                    } => changes.push(Change::Attribute {
                        field: *field,
                        relation: *relation,
                        from: *from,
                        to: *to,
                    }),
                },
            }
        }
        changes
    }
}
