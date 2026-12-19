//! What a store says about itself before any of its state is read.
//!
//! The header is the first frame of a journal and the first field of every snapshot, so a store can be
//! refused before its bytes are interpreted rather than after. That ordering is the entire reason the
//! structure exists.
//!
//! Five facts, and four of them answer a different way a directory can stop being this application's state:
//!
//! | field | the accident it catches |
//! |---|---|
//! | `format` | the layout was written by a build that arranged the bytes differently |
//! | `app` | `--state` points at another application's directory, whose symbol ids mean other things |
//! | `version` | the schema changed under the state, so a stored value may no longer satisfy its declaration |
//! | `identity_scheme` | the fingerprinting scheme changed, which silently redefines *every* symbol in the log |
//!
//! The last of those four is the one that would otherwise be invisible. Identities here are fingerprints of
//! declaration paths ([`IDENTITY_SCHEME`]), so a new scheme does not produce records that fail to parse — it
//! produces records that parse and then name the wrong things. A store whose scheme differs is therefore refused
//! rather than read, because the alternative is a plausible-looking graph that is quietly somebody else's.
//!
//! One of these five needs a qualification the others do not. `version` is where the state was *created*, and a
//! store may since have been carried further ([`Record::Upgraded`]), so the
//! version a directory is at is a replayed fact, folded by
//! [`Journal::effective`](crate::memory::Journal::effective) and never written back here. The header is the one
//! part of the file a migration must not touch: a header that moved before its records did is a half-migrated
//! store, and nothing below can tell that apart from an unmigrated one.
//!
//! The fifth, `definition`, is deliberately *not* in that table, because it catches an accident that must not be
//! refused: the application's compiled behaviour changed while its state stayed. A record names a cell and a
//! value and never an instruction, so such a store is still exactly as readable as it was — what differs is only
//! what the next call computes from it. Refusing there would turn every edit of an operation body into a bricked
//! directory, and the honest answer to "the logic moved under the state" is a warning a person acts on. See
//! [`StoreHeader::logic_changed`] and [`code::MEM_LOGIC_CHANGED`](crate::diagnostic::code::MEM_LOGIC_CHANGED).
//!
//! Nothing in the header is a fact *about* the state. Which application exists, and which version of it,
//! belongs to the definition region: [`Region::Definition`](crate::memory::Region::Definition) is
//! authoritative but never journaled, since it does not change as the application runs. The header stores
//! the definition's *identity* so that the state can be checked against it, and never a copy of it.
//!
//! # The store: the same boundary, made durable
//!
//! [`Store`] is the [`Host`] the interpreter runs against once state is allowed to outlive the call. It holds
//! three graphs' worth of ideas rather than one, and each one exists to answer a question the others cannot:
//!
//! | half | answers | why the other cannot |
//! |---|---|---|
//! | `committed` | what the log has proved | reads must see the activation's own writes, which this cannot |
//! | `working` | what a read is answered from, staged changes included | it is not yet a fact, so nothing durable may be derived from it |
//! | `staged` | what will be written if this call succeeds | an erase that cascaded three links is four records, which neither graph says |
//!
//! Two rules make that safe, and both are tested rather than asserted.
//!
//! * **Nothing reaches the log that the state does not support.** [`Store::commit`] folds its own write set
//!   onto a copy of the committed graph and refuses unless the result is byte-identical to what it is serving.
//!   A mutation path that forgot to journal itself therefore fails at commit, in the process that made the
//!   mistake, rather than at the next recovery, in a process that can only report the damage.
//! * **A call that does not finish changes nothing.** [`Host`] has no `commit`, and
//!   [`Runtime::invoke`](crate::execution::Runtime::invoke) restores the store it was handed when an activation
//!   trap. The staged records go with the restored copy, because the file was never touched. That is the whole
//!   rollback story at this layer; deciding *when* to commit belongs to
//!   [`transaction::Transaction`](crate::transaction::Transaction), which is the layer that knows what the call
//!   read as well as what it wrote.
//!
//! What this layer explicitly does **not** do is decide whether a write set *ought* to be allowed. It refuses a
//! store whose log contradicts itself, and a cloned store describes the same file at the same acknowledged
//! version: if both halves commit, the log ends up with two frames claiming one number — which the next open
//! refuses as a spliced log rather than replaying.
//!
//! That was detection after the fact, and it is now prevented before it, by three mechanisms answering three
//! different questions.
//!
//! * [`Lock`] asks *may this process be inside this directory*. [`open`](Store::open) and
//!   [`create`](Store::create) take a claim on the store directory that the operating system holds for as long as
//!   the handle lives, so no second command can be committing into the same log; and the claim cannot outlive its
//!   owner, because a claim is an open file handle and never a file whose existence means *someone is here*.
//!   [`open_shared`](Store::open_shared) is the other half: reporting a state takes a claim that shares reading,
//!   so `uar memory` and `uar ui` may look at one directory together while neither lets a writer in. See
//!   [`lock`](crate::memory::lock) for what each platform promises and what it does not.
//! * [`commit_as`](Store::commit_as)'s **writer slot** asks *may these two handles in this process append at one
//!   moment*. A claim cannot answer that, because a second `Exclusive` claim on one directory is *counted* rather
//!   than refused — deliberately, since a [`Store`] is [`Clone`] so an activation can hand its store to the engine
//!   and get it back — and two counted handles each hold a private believed version. The slot is one queue per
//!   directory, held across the whole decision: the probe, the verdict, the uniqueness scan over the working
//!   graph, the append and its `sync_all`. Without it, the sentence "the next open refuses it as a spliced log"
//!   above is not a safety property but a recovery cost, and a transaction that lost a race would be discovered
//!   rather than refused.
//! * [`Transaction`](crate::transaction::Transaction) asks *is this write set still true of the log*: every commit
//!   frame states the version its writer read from
//!   ([`Frame::expects`](crate::memory::Frame::expects)), a transaction probes the log
//!   ([`Journal::read`](crate::memory::Journal::read)) and loses the race out loud instead of leaving a store that
//!   has to be recovered — which since the slot arrived is a promise rather than a hope, because the probe and the
//!   append can no longer be split apart by another writer in between.
//!
//! Nothing else is written by a handle that does not intend to write. A torn tail — the bytes of a transaction
//! that never finished — is repaired only by the opening that took the store for writing, because repairing means
//! truncating the file, and a process that came to look has no claim on those bytes. A reader reports the tail and
//! leaves it, which is what [`audit`](Store::audit) and [`open_shared`](Store::open_shared) do. An exclusive
//! opening takes the directory's writer slot across its recovery for exactly that reason: a tail is only torn
//! while somebody's append is in flight, and a repair that ran beside one would delete bytes the append had just
//! made durable.
//!
//! # A reader beside an append
//!
//! Readers deliberately do not queue behind a writer, so a read can genuinely meet a journal mid-append. Nothing
//! about that can corrupt a state, because a reader believes a frame only as far as it proves itself and never
//! writes what it finds back:
//!
//! | what the read catches | what it says | what it does to the file |
//! |---|---|---|
//! | the bytes before the new frame | the pre-append answer, whole | nothing |
//! | a length, or a length and part of a body | a **torn tail**: the frames before it stand, the tail is reported | nothing — a shared opening has no write access to truncate even if it wanted to |
//! | a whole frame whose checksum does not match, which an interleaved write can produce | [`Kind::RecordCorrupt`], an outright refusal | nothing |
//! | the whole frame, checksum included | a committed transaction, since `sync_all` precedes the handle closing | nothing |
//!
//! So a reader never accepts a partial frame, never repairs and never mutates. What it may do — and this is the
//! honest limit, not a gap in the table — is *refuse* a store transiently, in the third row: an append is not
//! atomic with respect to another handle that opened the same file, so a reader can be told the log is damaged by
//! bytes that were fine a moment earlier and will be fine a moment later. Retrying the read is correct in that
//! case and the slot makes it impossible within one process, because every append in this process is made while
//! holding it. A `uar memory` run from a second process during a long commit remains exposed to it.
//!
//! # Milestone 6: the store holds the answers it never writes
//!
//! The Reactive region has a second occupant. [`Indexes`] answers "which instances
//! satisfy this predicate" and is a pure function of the graph; a *derived value* is a function of the graph
//! **and** of the definition's expressions, which the memory engine may not evaluate — it holds records, not
//! plans. So the store owns a [`Cache`] that it never fills by itself: whoever can
//! evaluate an answer offers it, and the store decides only whether the version it was offered at is one the log
//! has proved ([`DEP_ANSWER_UNCOMMITTED`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED)).
//!
//! This is the one new subsystem edge in the milestone — `memory → dependency` — and it runs in one direction
//! only. The store translates its own [`Record`] alphabet into a [`Delta`](crate::dependency::Delta), re-asks a basis against the
//! committed graph, and answers [`Reach`](crate::dependency::Reach) about which links exist so that a caller
//! holding a graph can settle the region without scanning a unit; the dependency engine still knows nothing about
//! files, journals or regions, and asks the store nothing at all. Writing that mapping *here* rather than on
//! dependency's types is what keeps the promise [`change`](crate::dependency::change)
//! makes: the same change set describes a state that was never journaled at all.
//!
//! Nothing about the cache is durable, and the reason is now stronger than it was for the index. An index that
//! disagreed with the state can be rebuilt from it; an answer that disagreed with the state would be **read as
//! the state** by the next caller who trusted it. So an open starts with an empty cache by construction, a
//! discarded activation restores the cache it found ([`abort`](Store::abort) is a store clone), and the
//! byte-level claim stays where it was [`Region::journaled`](crate::memory::Region::journaled).
//!
//! # Milestone 8: the store remembers which calls it already answered
//!
//! The Transaction region had no occupant until a caller could ask *have I done this before*, which is a question
//! about a request rather than about a cell. [`Record::Executed`] answers it and [`Keys`] holds the answers: a
//! ledger rebuilt from the log at every open and never written, since a key cache that outlived the process was
//! the thing the milestone set out to remove. [`Store::proven`] is the only way to ask it, and it re-reads the log
//! when — and only when — the file has stopped being the bytes this handle left it at
//! ([`Journal::moved`](crate::memory::Journal::moved)).
//!
//! Staging belongs to nobody here. [`note_executed`](Store::note_executed) puts a key record at the front of the
//! write set, [`note_upgraded`](Store::note_upgraded) puts a version step at the back, and the only caller that may
//! use either is the transaction that has decided to commit: a call that trapped, was refused or lost its race must
//! not leave either behind, or the retry would be answered from a transaction that never happened.
//!
//! [`IDENTITY_SCHEME`]: crate::identity::IDENTITY_SCHEME
//! [`Host`]: crate::execution::Host

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::dependency::{Answer, Cache, Entry, Held, Observer};
use crate::diagnostic::Loc;
use crate::identity::{AppVersion, ObjId};
use crate::memory::error::{Error, Integrity, Kind};
use crate::memory::graph::Graph;
use crate::memory::index::{self, Clash, Indexes, Keys};
use crate::memory::journal::Journal;
use crate::memory::lock::{Access, Lock, Slot};
use crate::memory::record::{Record, Scope};
use crate::memory::schema::Schema;
use crate::memory::snapshot::Snapshot;
use crate::value::Value;

use self::host::Committed;
use self::recovery::{Opened, recover};

mod audit;
mod commit;
mod header;
mod host;
mod recovery;

pub use self::audit::Audit;
pub use self::commit::Commit;
pub use self::header::{
    FINGERPRINT_FORMAT, JOURNAL_FILE, KEEP_CHECKPOINTS, STORE_FORMAT, StoreHeader,
};
pub use self::recovery::Recovery;

/// A durable state: the log, the state the log produced, and the changes this activation has not written yet.
#[derive(Clone, Debug)]
pub struct Store {
    header: StoreHeader,
    dir: PathBuf,
    journal: Journal,
    /// What has been committed. Every derived structure in the process describes this and nothing else.
    committed: Graph,
    /// `committed` plus the staged records, so a read sees the caller's own work.
    working: Graph,
    /// What will be written if this activation succeeds.
    staged: Vec<Record>,
    version: u64,
    indexes: Indexes,
    /// The other thing the Transaction region derives rather than stores: which requests the log proves were
    /// answered, and with what. Rebuilt from the whole log at every open, and folded forward by each commit, so it
    /// can never disagree with the file that is its only source.
    keys: Keys,
    /// The second derived occupant of the Reactive region: answers the definition computes and this store
    /// merely holds. Rebuilt by nobody — an open starts empty, because nothing here was ever written.
    reactive: Cache,
    recovery: Recovery,
    /// The operating system's claim on `dir`, taken by [`create`](Store::create) or one of the two opens and
    /// released only when the last handle to this store goes. Held in an [`Arc`] because `Store` is [`Clone`]
    /// and an activation is permitted to hand its store to the engine and get it back: the release is the last
    /// handle's going, not the first clone's dropping.
    lock: Arc<Lock>,
}

impl Store {
    /// Where a store's log lives inside its directory.
    pub fn journal_path(dir: &Path) -> PathBuf {
        dir.join(JOURNAL_FILE)
    }

    /// Initialize a store in `dir`, refusing to touch a directory that already holds one.
    ///
    /// The claim comes first: initializing is the one act that must not race, and two processes both writing a
    /// header frame into one directory is a store neither of them can open. Where the directory does not exist
    /// yet, taking the claim makes it, which is why a caller does not have to.
    pub fn create(dir: &Path, header: &StoreHeader) -> Result<Store, Error> {
        let lock = Arc::new(Lock::acquire(dir, Access::Exclusive)?);
        let journal = Journal::create(&Self::journal_path(dir), header)?;
        let committed = Graph::new();
        let indexes = Indexes::build(&committed, 0)?;
        Ok(Store {
            header: header.clone(),
            dir: dir.to_path_buf(),
            journal,
            working: committed.clone(),
            committed,
            staged: Vec::new(),
            version: 0,
            indexes,
            keys: Keys::default(),
            reactive: Cache::new(),
            recovery: Recovery::default(),
            lock,
        })
    }

    /// Open an existing store, recovering the exact state the log committed.
    ///
    /// `expect` is what the caller believes this directory is: the check happens against the header before any
    /// record is interpreted, so a store belonging to another application is refused rather than read as a
    /// strange one.
    ///
    /// This is the writing opening: the claim it takes excludes every other process, and the returned store may
    /// [`commit`](Store::commit). A command that only reports a state asks for
    /// [`open_shared`](Store::open_shared) instead, and gets a store that refuses to write.
    pub fn open(dir: &Path, expect: &StoreHeader) -> Result<Store, Error> {
        Self::open_as(dir, expect, Access::Exclusive)
    }

    /// Open an existing store to report it, and not to change it.
    ///
    /// The claim taken here shares reading, so several such handles — in this process or in any other — coexist,
    /// and what they refuse between them is a writer. Because the state is being looked at and not moved, the
    /// returned store refuses [`commit`](Store::commit), [`checkpoint`](Store::checkpoint) and
    /// [`prune`](Store::prune) under [`UAR048`](crate::diagnostic::code::MEM_READ_ONLY) rather than doing it
    /// quietly: a promise a command makes by which handle it used is only worth having if the handle cannot be
    /// ignored.
    pub fn open_shared(dir: &Path, expect: &StoreHeader) -> Result<Store, Error> {
        Self::open_as(dir, expect, Access::Shared)
    }

    fn open_as(dir: &Path, expect: &StoreHeader, access: Access) -> Result<Store, Error> {
        // Refused before a claim is taken, so that being handed a directory that is not a store leaves nothing
        // of ours behind in it. The check is not the lock — a journal can still disappear between it and the
        // replay, and `recover` reports that as the damage it is.
        if !Self::journal_path(dir).exists() {
            return Err(Error::io(
                Kind::Unreadable,
                Loc::field(["store", "journal"]),
                "store",
                &Self::journal_path(dir),
                &std::io::Error::new(std::io::ErrorKind::NotFound, "no journal file"),
            ));
        }
        let lock = Arc::new(Lock::acquire(dir, access)?);
        let opened = if matches!(access, Access::Exclusive) {
            // A writing opening may truncate a torn tail, and a tail is only torn while an append is in flight.
            // Holding the directory's writer slot across the recovery is what stops this opening from discarding
            // bytes a second handle in the same process had just made durable.
            let slot = lock.slot();
            let admission = slot.hold();
            let opened = recover(dir, expect, true);
            drop(admission);
            opened?
        } else {
            // A shared opening reports a torn tail and never repairs one, so it has no business waiting for a
            // writer — and must not: a transaction's witness read of the newer state is precisely this call,
            // made while the same process already holds the slot for its own commit. Taking one here would
            // deadlock a commit against its own probe.
            recover(dir, expect, false)?
        };
        let Opened {
            journal,
            replay,
            state,
            recovery,
        } = opened;
        let version = journal.version();
        debug_assert!(
            replay
                .frames
                .last()
                .is_none_or(|frame| frame.version == version),
            "the acknowledged version is the last commit the log proved"
        );
        let indexes = Indexes::build(&state, version)?;
        // The whole log, and not the frames after the checkpoint that `state` came from: a snapshot captures the
        // state and no keys, so a ledger narrowed to the replayed tail would forget requests the file still
        // proves were answered and hand a caller an idempotency hole exactly where it costs money.
        let keys = Keys::build(replay.all(), version);
        Ok(Store {
            // The effective header, not the file's claim: a store that has been migrated *is* at the version its
            // steps carried it to, and every comparison above — this handle's own, the transaction probe's, the
            // snapshot written from here — has to mean the version the state is at.
            header: journal.header().as_of(journal.reached()),
            dir: dir.to_path_buf(),
            journal,
            working: state.clone(),
            committed: state,
            staged: Vec::new(),
            version,
            indexes,
            keys,
            // Empty, and not because anything was thrown away: the answers this process may serve are the ones
            // it has evaluated, and a recovery replay rebuilt the state without ever seeing them. This is the
            // whole of "nothing derived survives an open", and there is no path that could fill it in.
            reactive: Cache::new(),
            recovery,
            lock,
        })
    }

    /// Open `dir` if a store is there and initialize one if it is not.
    ///
    /// This is the shape §5's shop needs — "start the application" means both cases and means them without
    /// asking a person which files happen to exist. The check is on the log alone, because the log is what
    /// makes a directory a store; a directory with checkpoints and no log is damage, and [`Store::open`]
    /// reports it as such rather than silently starting over.
    pub fn open_or_create(dir: &Path, header: &StoreHeader) -> Result<Store, Error> {
        if Self::journal_path(dir).exists() {
            Self::open(dir, header)
        } else {
            Self::create(dir, header)
        }
    }

    /// Whether a directory's log is this application's, without replaying it.
    ///
    /// Absence is not a refusal: a directory with no log contradicts nothing, which is what lets a caller use
    /// this to decide between *resume* and *initialize*.
    ///
    /// The log still has to be scanned rather than merely opened, because the version a store is at is folded from
    /// its records ([`Journal::effective`](crate::memory::Journal::effective)) and a migrated store is not its own
    /// header's answer to this question.
    pub fn matches(dir: &Path, expect: &StoreHeader) -> Result<(), Error> {
        let path = Self::journal_path(dir);
        if !path.exists() {
            return Ok(());
        }
        Journal::effective(&path)?.check(expect)
    }

    /// What the store was opened as: the identities it will refuse to be mistaken for, at the version it is at.
    pub fn header(&self) -> &StoreHeader {
        &self.header
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Why this handle entered the directory, which is the same answer as whether it may write.
    ///
    /// A report says so in its own words rather than inferring it from the command name: `uar run` on a query and
    /// `uar ui --press` both hold this kind of handle, and a frame painted by a read-only one is a different
    /// claim from a frame painted by a handle that could not have written anything anyway.
    pub fn access(&self) -> Access {
        self.lock.access()
    }

    /// Whether this handle may put bytes in the directory.
    pub fn writes(&self) -> bool {
        self.lock.writes()
    }

    /// Refuse a change to the directory through a handle that was opened to report it.
    ///
    /// Checked at the three places a store can affect the files, which is what makes [`open_shared`] a promise
    /// instead of an intention.
    ///
    /// [`open_shared`]: Store::open_shared
    fn writable(&self) -> Result<(), Error> {
        if self.lock.writes() {
            return Ok(());
        }
        Err(Error::new(
            Kind::ReadOnly,
            Loc::field(["store", "access"]),
            "store",
            format!(
                "{dir} is held read-only by this process, so this write is refused before the log is touched; a command that changes a state opens it for writing",
                dir = self.dir.display()
            ),
        ))
    }

    /// The committed version. Every read this activation has been answered from is based on it, which makes
    /// this the number a read version needs when the Transaction Engine wants one.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Committed transactions on disk.
    pub fn commits(&self) -> usize {
        self.journal.commits()
    }

    /// Bytes the log holds. A refused transaction never appears here, because it never reached the file.
    pub fn journal_bytes(&self) -> u64 {
        self.journal.bytes()
    }

    /// The state as it stands on disk: staged changes excluded.
    pub fn state(&self) -> &Graph {
        &self.committed
    }

    /// The state a read is answered from: staged changes included.
    pub fn working(&self) -> &Graph {
        &self.working
    }

    /// The write set awaiting the next commit, in the order it will be written.
    pub fn staged(&self) -> &[Record] {
        &self.staged
    }

    /// Whether this activation has changed anything yet.
    pub fn is_clean(&self) -> bool {
        self.staged.is_empty()
    }

    /// The derived answers, rebuilt from the committed state at the current version.
    pub fn indexes(&self) -> &Indexes {
        &self.indexes
    }

    /// The derived ledger of idempotency keys, as the log proved it at the last open and every commit since.
    ///
    /// Read-only by construction: the only way to move it is to make the log hold a key record, which is what
    /// [`commit_as`](Store::commit_as) does. Nothing here can be asked about a request that was staged and never
    /// committed, which is the difference between a ledger and a promise.
    pub fn keys(&self) -> &Keys {
        &self.keys
    }

    /// Ask whether the log already proves this key was answered, answering from the file when it must.
    ///
    /// The ledger is consulted first and is nearly always the whole answer. When it does not hold the key, the
    /// question is whether the ledger is still current, and one metadata call says so
    /// ([`Journal::moved`](crate::memory::Journal::moved)) — a log still the length this handle left it at has
    /// had nothing appended to it, since a journal is only ever appended to. A log that *has* moved is re-read
    /// and rebuilt, which is the same economy the isolation probe runs on and for the same reason: the cheap
    /// check answers the common case, and the expensive one is paid only after somebody else committed.
    ///
    /// Rebuilding the ledger does not move this handle's belief about the version. A writer that came here after
    /// another process committed is still going to be refused for the stale version it reasoned from, and
    /// answering a key lookup from a newer file would not change that — it would only make the refusal harder to
    /// see. Idempotency therefore never substitutes for isolation; it sits behind it.
    pub fn proven(&mut self, key: &[u8]) -> Result<Option<index::Answer>, Error> {
        if let Some(answer) = self.keys.answer(key) {
            return Ok(Some(answer.clone()));
        }
        if !self.journal.moved()? {
            return Ok(None);
        }
        let replay = Journal::read(&Store::journal_path(&self.dir), &self.header)?;
        self.keys = Keys::build(replay.all(), replay.version);
        Ok(self.keys.answer(key).cloned())
    }

    /// Put a key record at the front of the write set, so it is the frame's first record when it is written.
    ///
    /// First, and not last, for the reason the record grammar states: a frame's records are in the order the
    /// machine met them, and the key is what the frame is *about*. Going through the front rather than pushing
    /// also means a caller cannot be asked to know the order it staged its own writes in.
    ///
    /// This neither commits nor checks anything: the record joins the staged half like any other and reaches the
    /// file with the transaction that decided to commit. `verify_staged` still passes
    /// with one present, which is the claim a key record rests on: folding a key moves no cell, so the write set
    /// proves the same digest it would have proved without it. A staged key is invisible to
    /// [`proven`](Store::proven), which reads the ledger and not the write set — an uncommitted answer is not an
    /// answer.
    ///
    /// A write set holds **one** key record: asking again replaces the front rather than stacking a second, because
    /// the frame answers one request and a retry of a refused commit is the same request being made again.
    pub fn note_executed(&mut self, record: Record) {
        if matches!(self.staged.first(), Some(Record::Executed { .. })) {
            self.staged[0] = record;
        } else {
            self.staged.insert(0, record);
        }
    }

    /// Add the record for a schema version step, at the **end** of the write set.
    ///
    /// The end, where a key goes to the front, because the two records answer the frame differently. A key is what
    /// a frame is *about*, so it leads; a step is what the transaction decided once the cells it moved had moved,
    /// so it follows the `Unset`/`Set` pairs of a rename. The order is not load-bearing for replay — a step folds
    /// as a no-op, exactly as a key does — but a log read top to bottom would otherwise say *now we are at 1.1.0*
    /// while the old-named cells were still there, and a person recovering a store reads the log, not the code.
    ///
    /// Nothing here checks that the definition declares the step. Whether a migration exists is a question about a
    /// declaration, which belongs a layer up; this layer's claim is that the step happened, in this transaction.
    ///
    /// As with [`note_executed`](Store::note_executed), a write set holds one: the fold answers with the last step
    /// in the frame, so a caller that asked twice arrives wherever it asked last and reports that honestly.
    pub fn note_upgraded(&mut self, from: AppVersion, to: AppVersion) {
        self.staged.push(Record::upgraded(from, to));
    }

    /// The derived answers this process is holding, for a report that has to say what the region holds and how
    /// many questions it answered. There is no way to reach a file from here, which is the guarantee
    /// [`cache`](crate::dependency::cache) states as a missing method.
    pub fn answers(&self) -> &Cache {
        &self.reactive
    }

    /// Ask for one instance's derived answer, serving only what the committed state still justifies.
    ///
    /// The basis is re-asked rather than the version compared: an answer stays good across a commit that moved
    /// nothing behind it, and dies at one that moved a cell it read. A stale answer is dropped here rather than
    /// skipped, so `answers().len()` never counts an answer that cannot be served.
    pub fn answer_at(&mut self, observer: Observer, obj: ObjId) -> Answer<'_> {
        self.ask(observer, Held::instance(obj))
    }

    /// The same question for an answer held on an edge, which is what
    /// [`Host::answer`](crate::execution::Host::answer) asks.
    fn ask(&mut self, observer: Observer, held: Held) -> Answer<'_> {
        let seen = Committed(&self.committed);
        self.reactive.answer(observer, held, &seen)
    }

    /// Take an answer a caller evaluated, in the form it was evaluated in.
    ///
    /// The version on the [`Entry`] is the caller's claim and not this store's knowledge, which is what makes
    /// [`DEP_ANSWER_UNCOMMITTED`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED) reachable: an answer tagged
    /// with a version the log has not proved describes a state that may never exist — the transaction that would
    /// produce it can still be refused. This is the one dependency failure that is the caller's own ordering
    /// mistake, so it is reported rather than worked around.
    pub fn note_answer(
        &mut self,
        observer: Observer,
        held: Held,
        entry: Entry,
    ) -> Result<(), crate::dependency::Error> {
        let at = Loc::key(vec![
            crate::diagnostic::Key::name("reactive"),
            crate::diagnostic::Key::name(format!("{} {}", observer.role(), held)),
        ]);
        let acknowledged = self.version;
        self.reactive
            .note(observer, held, entry, acknowledged, at, "store")
    }

    /// Throw away exactly the answers a schedule reached, reporting how many went.
    ///
    /// The store cannot work this out for itself: deciding what a write reaches needs the definition's graph,
    /// and the memory engine holds records rather than declarations. So this is where a caller that *has* a
    /// [`Schedule`](crate::dependency::Schedule) applies its decision early. Nothing correctness depends on the
    /// call, because [`Store::answer_at`] re-asks the basis and would refuse the same answers at the next
    /// question — which is the reason invalidation may stay lazy at all.
    pub fn settle(&mut self, reached: &[(Observer, Held)]) -> usize {
        self.reactive.settle(reached)
    }

    /// What recovering this store had to say.
    pub fn recovery(&self) -> &Recovery {
        &self.recovery
    }

    /// The committed state's integrity digest.
    pub fn digest(&self) -> Result<u64, Error> {
        self.committed.digest()
    }

    /// This store's writer slot: the queue every append into its directory forms on.
    ///
    /// Derived from the claim rather than stored, because a slot belongs to the *directory*: a cloned store, a
    /// handle re-opened by path and the one this store was built from all name the same queue, and there is no
    /// way to hold a slot that a later opening could replace.
    pub fn slot(&self) -> Slot {
        self.lock.slot()
    }

    /// Whether the definition's unique declarations are broken anywhere in the state this handle is serving.
    ///
    /// Answers about the **working** graph — committed state plus this call's staged records — because the
    /// promise is about what the next commit would make durable, and a duplicate that only exists once the write
    /// set is folded in is the case that has to be caught. Read-only: nothing here is repaired, refused twice or
    /// rewritten. A store with no unique declaration anywhere answers `Ok(None)` after one pass over the cells.
    pub fn clash(&self, schema: &Schema) -> Result<Option<Clash>, Error> {
        Indexes::clash(self.working(), schema)
    }

    /// Whether the definition authorises the records this handle is about to append.
    ///
    /// Asked of the staged write set alone, which is what makes it a question about *these* records rather than
    /// about the directory: a cell stored under a symbol the definition no longer declares, a derived property
    /// given storage, a value that stopped fitting, or a property written on the wrong concept is refused here,
    /// before the append, and the caller is left holding an amendable write set. Whether the state the records
    /// land in is still one the definition declares is
    /// [`check_against`](Store::check_against)'s, asked of the committed half at open.
    ///
    /// The store stays definition-blind: the schema arrives as an argument, exactly as it does for
    /// [`clash`](Store::clash), so no handle can be holding a reading of the definition that its caller never
    /// agreed to.
    pub fn check_staged(&self, schema: &Schema) -> Result<(), Error> {
        schema.check_staged(self.staged())
    }

    /// Write a checkpoint of the committed state, and name the file it landed on.
    ///
    /// Never from `working`: a checkpoint is the state as of a version, and half an activation is not a version.
    /// Pruning is a separate call rather than implicit here, because a store that cannot delete an old
    /// checkpoint has still made the one it was asked for, and reporting that as a failed checkpoint would
    /// push a caller toward writing it again.
    pub fn checkpoint(&mut self) -> Result<PathBuf, Error> {
        self.writable()?;
        Snapshot::write(&self.dir, &self.header, self.version, &self.committed)
    }

    /// Drop older checkpoints, keeping the newest `keep`.
    pub fn prune(&mut self, keep: usize) -> Result<usize, Error> {
        self.writable()?;
        Snapshot::prune(&self.dir, keep)
    }

    /// Check what this store is holding: both derived structures against the state, and the state against its
    /// own write set. Cheap enough to call between operations, which is the point — the comparison against the
    /// log itself needs the file re-read and belongs to [`audit`](Store::audit).
    ///
    /// One call and two derived halves, because they are the same kind of claim — a structure this process built
    /// and could have got wrong — and a report that checked only the indexes has said "the store is sound" about
    /// half of the Reactive region. They are *not* checked by the same code, and
    /// [`Integrity`] keeps the bands apart: an index disagrees with a rebuild
    /// (`UAR044`), an answer disagrees with the state it was read from (`UAR062`).
    pub fn verify(&mut self) -> Result<(), Integrity> {
        self.verify_answers(&mut |_, _| None)?;
        self.indexes.verify(&self.committed)?;
        self.verify_staged()?;
        Ok(())
    }

    /// The derived-answer half of [`verify`](Store::verify), with the re-evaluation supplied by whoever can
    /// evaluate.
    ///
    /// Memory re-asks a basis — that needs the committed graph and nothing else — and cannot recompute a derived
    /// value, because a derived value comes from a plan and this layer holds records. So `recompute` comes from
    /// above: a caller holding a [`DependencyGraph`](crate::dependency::DependencyGraph) and an evaluator passes
    /// one and gets [`UAR063`](crate::diagnostic::code::DEP_ANSWER_DIVERGED) — one declaration evaluated two ways
    /// over one state, the worst finding this band can produce. Answering `None` means "I cannot say", which is
    /// not evidence of agreement and is not reported as such: [`verify`](Store::verify) itself passes that, so
    /// what it proves is that every answer on file is still *justified by the state*, which is the half memory
    /// can prove alone.
    pub fn verify_answers(
        &mut self,
        recompute: &mut dyn FnMut(Observer, Held) -> Option<Value>,
    ) -> Result<(), crate::dependency::Error> {
        self.reactive
            .verify(&Committed(&self.committed), recompute, "store")
    }

    /// Refuse this state because the definition the caller is holding does not authorise it.
    ///
    /// Deliberately a separate call rather than a step inside [`open`](Store::open): recovery is what it is
    /// whichever definition is loaded, and an audit has to be able to read a store whose schema moved under it
    /// in order to say so. The pair — this directory, this definition — is only known one level up, which is
    /// why [`crate::cli`] calls this before it runs a single instruction.
    ///
    /// The committed half and not the working one: a staged record has not been accepted as a fact, and
    /// checking a state the process is still deciding about would report the caller's own experiment as
    /// damage.
    pub fn check_against(&self, schema: &Schema) -> Result<(), Error> {
        schema.check(&self.committed)
    }

    /// Read a directory without using it, and report what it holds.
    ///
    /// This is the offline integrity check `uar memory` runs: it re-derives the state from the checkpoint and
    /// the log, so a store whose memory disagreed with its own file is caught here rather than trusted. It is
    /// deliberately not a method on an open store: a report about a directory wants the file as it is, and not
    /// the state one activation has half-written.
    ///
    /// What the claim below adds is the answer to *whose* file that is. A directory another process is committing
    /// into is refused (`UAR047`) rather than audited from bytes that were never one state, and several audits
    /// may run together, because none of them can change what they are reading. The claim is held only for the
    /// length of this call — an [`Audit`] is data, and outliving the read would turn a report into a hold on
    /// somebody else's store.
    pub fn audit(dir: &Path, expect: &StoreHeader) -> Result<Audit, Error> {
        if !Self::journal_path(dir).exists() {
            return Err(Error::io(
                Kind::Unreadable,
                Loc::field(["store", "journal"]),
                "audit",
                &Self::journal_path(dir),
                &std::io::Error::new(std::io::ErrorKind::NotFound, "no journal file"),
            ));
        }
        let reading = Lock::acquire(dir, Access::Shared)?;
        let opened = recover(dir, expect, false)?;
        let Opened {
            journal,
            replay,
            state,
            recovery,
        } = opened;
        let records = replay.records();
        let audit = Audit {
            header: journal.header().clone(),
            // Two answers rather than one, because they are two different questions: where this store came from,
            // and where it got to. A report that printed only the reached version would hide the migration.
            reached: journal.reached(),
            migrations: replay.upgrades.clone(),
            version: journal.version(),
            commits: journal.commits(),
            records,
            journal_bytes: journal.bytes(),
            state,
            recovery,
            log: replay,
        };
        // The release, and it happens here rather than at the end of the function so that a caller holding the
        // returned `Audit` is not also holding somebody else's directory: an audit reports a state and keeps it.
        drop(reading);
        Ok(audit)
    }

    /// Fold the staged records onto a copy of the committed state and require the result to be the state this
    /// store is serving. A refusal here means a mutation reached `working` without a record, or a record was
    /// staged for a change that never happened — either way, the log about to be written could not be replayed.
    ///
    /// On success the verified post-graph is returned rather than dropped, so that
    /// [`commit_held`](Store::commit_held) publishes exactly the graph this proof accepted instead of cloning
    /// `working` a second time. The returned graph is digest-equal to `working` — that equality is the proof —
    /// and `Record::Executed`/`Record::Upgraded` fold as no-ops, so it is the committed state the log will replay
    /// to. Publication therefore costs no extra full-state copy: the commit pays the one graph copy this proof
    /// already makes, plus two digests.
    ///
    /// When a state makes the digests expensive, the check belongs next to the write set the Transaction Engine
    /// is assembling rather than at the moment of commitment.
    fn verify_staged(&self) -> Result<Graph, Error> {
        let mut replayed = self.committed.clone();
        replayed.fold_all(&self.staged).map_err(|mut error| {
            error.at = Loc::field(["store", "staged"]);
            error.site = "store";
            error
        })?;
        if replayed.digest()? == self.working.digest()? {
            return Ok(replayed);
        }
        Err(Error::new(
            Kind::DigestMismatch,
            Loc::field(["store", "staged"]),
            "store",
            format!(
                "the state this store is holding is not what its {} staged record(s) would produce, so \
                 committing them would write a log that cannot be replayed",
                self.staged.len()
            ),
        ))
    }
}

impl Store {
    /// Add the record for one cell change, if the cell changed.
    fn stage(&mut self, scope: Scope, before: Option<Value>, after: &Value) {
        let Some(was) = before else {
            return;
        };
        if was == *after {
            // Includes absence becoming absence, which is the case the format could not carry: `Set(Missing)`
            // is refused by the codec, and here it is never even staged.
            return;
        }
        if after.is_missing() {
            self.staged.push(Record::unset(scope));
        } else {
            self.staged.push(Record::set(scope, after.clone()));
        }
    }
}

#[cfg(test)]
mod tests;
