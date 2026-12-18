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
//! What this layer explicitly does **not** do is decide whether a write set should be allowed. It refuses a
//! store whose log contradicts itself, and nothing here stops a second process from writing: a cloned store
//! describes the same file at the same acknowledged version, and if both halves commit, the log ends up with two
//! frames claiming one number — which the next open refuses as a spliced log rather than replaying.
//!
//! That is detection after the fact, and it is deliberately not the whole answer. The
//! [`Transaction`](crate::transaction::Transaction) engine sits above this layer and turns the detection into a
//! refusal *before* the bytes are written: every commit frame states the version its writer read from
//! ([`Frame::expects`](crate::memory::Frame::expects)), a transaction probes the log
//! ([`Journal::read`](crate::memory::Journal::read)) and loses the race out loud instead of leaving a store that
//! has to be recovered. Excluding writers with a lock is still not on offer, because a lock that survives a
//! crashed owner turns one bad call into a directory nobody can open until a person deletes a file.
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
//! only. The store translates its own [`Record`] alphabet into a [`Delta`], re-asks a basis against the
//! committed graph, and answers [`Reach`] about which links exist so that a caller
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

use crate::dependency::{
    Answer, Basis, Cache, Change, Delta, Entry, Held, Observed, Observer, Part, Reach,
};
use crate::diagnostic::Loc;
use crate::execution::host::{Cached, Focus, Host};
use crate::identity::{AppVersion, IDENTITY_SCHEME, ObjId, SymbolId};
use crate::memory::codec::{Reader, Writer};
use crate::memory::error::{Error, Integrity, Kind};
use crate::memory::graph::Graph;
use crate::memory::index::{self, Indexes, Keys};
use crate::memory::journal::{Frame, Journal, Replay};
use crate::memory::record::{Record, Scope};
use crate::memory::schema::Schema;
use crate::memory::snapshot::Snapshot;
use crate::value::Value;

/// The on-disk layout this build writes. One number for the journal, the snapshot and the record grammar
/// together, because they are one design and a store must not be a mixture of two.
///
/// `2` because a commit frame now carries the version its writer believed ([`Frame::expects`](crate::memory::Frame::expects))
/// alongside the version it produced. That is an eight-byte-wider header in the middle of an existing frame,
/// which is not a change a version-1 reader can shrug off: it would read the expectation as a record count and
/// report damage as a graph. A store written under the older layout is therefore refused as unsupported rather
/// than half-read, and `tests/memory.rs` fires the refusal with a format number this build does not know.
///
/// `3` because the record grammar gained its seventh shape ([`Record::Executed`]) and the header gained
/// [`StoreHeader::definition`]. Either change alone would force the bump, and each breaks the other way round in a
/// different manner: a version-2 reader meets tag `7` where a tag must be one of six and reports an intact frame
/// as damage, while a version-2 reader meets a header eight bytes longer than the one it expects and reports a
/// healthy directory as corrupt. Neither is a half-reading worth having, since the fact a key record carries —
/// *this request was already answered* — is precisely the fact a stale reader must not guess at. Stores written
/// under layout `2` are therefore refused as unsupported, exactly as layout `1`'s were; nothing here reinterprets
/// an older file, and `src/lifecycle/` is the layer that will own what happens to a directory a new build cannot
/// open. How long a key record is kept for is a separate question, and is asked in milestone 8F.
///
/// `4` because the record grammar gained its eighth shape ([`Record::Upgraded`]): the fact that a store's schema
/// version moved. A version-3 reader meets tag `8` where a tag must be one of seven and reports an intact frame as
/// damage, and that is the right refusal here rather than merely a conservative one. The version a store is at is
/// now folded from its records, so a reader that could not see the step would compute the *created* version and
/// open a migrated store as though it had never moved — writing cells back under names the migration retired. A
/// store written under layout `3` is therefore refused as unsupported, exactly as `2`'s and `1`'s were.
pub const STORE_FORMAT: u32 = 4;

/// The first layout whose header carries [`StoreHeader::definition`], which is what
/// [`decode`](StoreHeader::decode) needs to tell an old file from a damaged one.
pub const FINGERPRINT_FORMAT: u32 = 3;

/// What a persisted state claims about where it came from.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StoreHeader {
    /// The layout version. A store this build creates carries [`STORE_FORMAT`].
    pub format: u32,
    /// The application's identity: the fingerprint of its declaration path, not its display name.
    pub app: SymbolId,
    /// The schema version the state was **created** against. A store that has been migrated is at a later one,
    /// which its records say and this field does not: combine them with [`as_of`](StoreHeader::as_of).
    pub version: AppVersion,
    /// The fingerprinting scheme the identities inside were minted with.
    pub identity_scheme: u32,
    /// What the compiled definition looked like when the store was last written by someone who claimed it:
    /// a fingerprint over the whole [`dump`](crate::definition::ir::ApplicationIr::dump), bodies
    /// included. Zero means *nothing claimed*, which is what a store from before
    /// [`FINGERPRINT_FORMAT`] decodes to and what [`StoreHeader::of`] starts with — the caller that knows the
    /// definition fills it in, so a test or an embedding that does not care about it is never warned at.
    /// Compared as a warning and never as a refusal, for the reason the module doc states.
    pub definition: u64,
}

impl StoreHeader {
    /// The header for a store created now, by this build, for `app` at schema `version`.
    ///
    /// The definition fingerprint starts at zero because this function cannot know it: an identity over compiled
    /// behaviour is computed from an IR, and the IR belongs to a layer above the store. A caller that has one
    /// sets the field, which is what keeps `memory → definition` from becoming a dependency this module may not
    /// have.
    pub fn of(app: SymbolId, version: AppVersion) -> Self {
        StoreHeader {
            format: STORE_FORMAT,
            app,
            version,
            identity_scheme: IDENTITY_SCHEME,
            definition: 0,
        }
    }

    /// Canonical bytes. Fixed-width fields, little-endian, no trailing padding — two processes that agree
    /// about the application agree about these bytes, which is what lets a digest mean anything.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Writer::new();
        out.u32(self.format);
        out.symbol(self.app);
        out.u32(self.version.major);
        out.u32(self.version.minor);
        out.u32(self.version.patch);
        out.u32(self.identity_scheme);
        out.u64(self.definition);
        out.take()
    }

    /// Decode a header, refusing anything that is not exactly one. A header with trailing bytes is damage,
    /// and reading it anyway would mean guessing which of two writers the rest of the file came from.
    ///
    /// One field is allowed to be absent rather than every field: `definition` is read only when the file
    /// claims a layout that had one. The length is what the rest of this function would otherwise be checking
    /// for, and a store from before [`FINGERPRINT_FORMAT`] is short by exactly that field — reporting it as
    /// unreadable would send a person to a recovery tool for a file that is fine, and would preempt the
    /// unsupported-format refusal that [`check`](StoreHeader::check) is equipped to give.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut src = Reader::new(bytes);
        let format = src.u32()?;
        let header = StoreHeader {
            format,
            app: src.symbol()?,
            version: AppVersion {
                major: src.u32()?,
                minor: src.u32()?,
                patch: src.u32()?,
            },
            identity_scheme: src.u32()?,
            definition: if format >= FINGERPRINT_FORMAT {
                src.u64()?
            } else {
                0
            },
        };
        if src.is_empty() { Some(header) } else { None }
    }

    /// This same claim, read at a version the state reached after it was written.
    ///
    /// Only `version` moves. The app, the scheme, the format and the definition fingerprint describe where the
    /// store came from, and a migration changes the belief about the version and nothing else. The receiver is
    /// untouched: this builds a comparison value and never a rewrite, which is the whole reason a step is a record
    /// rather than a header field.
    pub fn as_of(&self, version: AppVersion) -> StoreHeader {
        StoreHeader {
            version,
            ..self.clone()
        }
    }

    /// Whether the definition that wrote this header differs from the one asking about it.
    ///
    /// Two silences count as agreement. A store whose `definition` is zero was never told, and a caller whose
    /// expectation is zero is not claiming to know: warning on either would make the field a trap for anyone
    /// who has not opted into it. Only two different claims are a change.
    pub fn logic_changed(&self, expect: &StoreHeader) -> bool {
        self.definition != 0 && expect.definition != 0 && self.definition != expect.definition
    }

    /// Refuse this stored header unless it describes what `expect` believes.
    ///
    /// The order of the checks is the order of cost: a format this build cannot read makes the remaining
    /// fields uninterpretable, an identity scheme makes every symbol wrong, and only then do the app and its
    /// version get to disagree. Reporting a version mismatch for a file that was written by a different
    /// fingerprinting scheme would send a person to a migration tool when the answer is a different store.
    ///
    /// `definition` is absent from this list on purpose. A moved definition leaves a store that is still exactly as
    /// replayable as it was, so it belongs on a report ([`logic_changed`](StoreHeader::logic_changed)) and not in a
    /// refusal that would make an edited operation body unopenable.
    ///
    /// A migrated store reaches this already carrying the version it is at: the caller compares against
    /// [`as_of`](StoreHeader::as_of), so an old definition is refused after a migration exactly as it was refused
    /// before one. Nothing here knows a migration happened, which is what lets the log carry it.
    pub fn check(&self, expect: &StoreHeader) -> Result<(), Error> {
        if self.format != expect.format {
            return Err(mismatch(
                Kind::FormatUnsupported,
                "format",
                self.format.to_string(),
                expect.format.to_string(),
            ));
        }
        if self.identity_scheme != expect.identity_scheme {
            return Err(mismatch(
                Kind::SchemeMismatch,
                "identity scheme",
                self.identity_scheme.to_string(),
                expect.identity_scheme.to_string(),
            ));
        }
        if self.app != expect.app {
            return Err(mismatch(
                Kind::AppMismatch,
                "application",
                format!("{:x}", self.app),
                format!("{:x}", expect.app),
            ));
        }
        if self.version != expect.version {
            return Err(mismatch(
                Kind::VersionMismatch,
                "schema version",
                self.version.to_string(),
                expect.version.to_string(),
            ));
        }
        Ok(())
    }
}

fn mismatch(kind: Kind, field: &str, found: String, wanted: String) -> Error {
    Error::new(
        kind,
        crate::diagnostic::Loc::field(["store", "header", field]),
        "store",
        format!("the state says {field} {found}; this application is {wanted}"),
    )
}

/// The file a store's journal lives under, inside the store's directory.
pub const JOURNAL_FILE: &str = "state.uamj";

/// How many checkpoints a caller should keep when it has no opinion. Never one: with a single checkpoint there
/// is nothing to fall back to if the newest turns out to be the damaged one, and falling back is the only
/// reason a checkpoint is allowed to be disposable. [`Snapshot::prune`](crate::memory::Snapshot::prune) floors
/// whatever it is asked for at this number so a caller cannot get it wrong by accident.
pub const KEEP_CHECKPOINTS: usize = 2;

/// What bringing a store up had to say about the directory it found.
#[derive(Clone, Debug, Default)]
pub struct Recovery {
    /// The checkpoint the state started from, when one was believed.
    pub checkpoint: Option<PathBuf>,
    /// The version that checkpoint held. Zero when the log was replayed from the beginning.
    pub checkpoint_version: u64,
    /// Checkpoints that were present and refused on the way to the one that was taken, each with its reason.
    pub refused: Vec<(PathBuf, String)>,
    /// Transactions folded after the checkpoint. This is what a checkpoint buys: the number replay skipped.
    pub replayed: usize,
    /// Records carried by those transactions.
    pub records: usize,
    /// A torn tail that was dropped and truncated, in the log's own words.
    pub torn: Option<String>,
}

impl Recovery {
    /// Whether the state came back from the log alone, with nothing to fall back on.
    pub fn replayed_from_the_beginning(&self) -> bool {
        self.checkpoint.is_none()
    }
}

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
}

impl Store {
    /// Where a store's log lives inside its directory.
    pub fn journal_path(dir: &Path) -> PathBuf {
        dir.join(JOURNAL_FILE)
    }

    /// Initialize a store in `dir`, refusing to touch a directory that already holds one.
    pub fn create(dir: &Path, header: &StoreHeader) -> Result<Store, Error> {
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
        })
    }

    /// Open an existing store, recovering the exact state the log committed.
    ///
    /// `expect` is what the caller believes this directory is: the check happens against the header before any
    /// record is interpreted, so a store belonging to another application is refused rather than read as a
    /// strange one.
    pub fn open(dir: &Path, expect: &StoreHeader) -> Result<Store, Error> {
        let opened = recover(dir, expect)?;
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
    /// [`Host::answer`] asks.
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
    pub fn commit_as(&mut self, expects: u64) -> Result<Commit, Error> {
        self.verify_staged()?;
        if self.staged.is_empty() {
            return Ok(Commit {
                version: self.version,
                expects,
                records: 0,
                frame_bytes: 0,
                changes: Delta::new(),
            });
        }
        let records = self.staged.len();
        let changes = Self::delta(&self.staged);
        let frame_bytes = self.journal.commit_as(expects, &self.staged)?;
        self.version = self.journal.version();
        // The store's own belief follows the log's. Reading it back rather than inspecting the write set keeps one
        // definition of *which version is this at* — the journal's — and a frame that carried no step leaves this
        // assignment as a no-op, which is why no migration detection is needed here.
        self.header.version = self.journal.reached();
        self.committed = self.working.clone();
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
    /// with `working`, and [`Host::create`] hands out what the surviving state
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
    /// since [`Cache`] is `Clone` for exactly that.
    pub fn abort(&mut self) -> usize {
        let discarded = self.staged.len();
        self.staged.clear();
        self.working = self.committed.clone();
        discarded
    }

    /// Write a checkpoint of the committed state, and name the file it landed on.
    ///
    /// Never from `working`: a checkpoint is the state as of a version, and half an activation is not a version.
    /// Pruning is a separate call rather than implicit here, because a store that cannot delete an old
    /// checkpoint has still made the one it was asked for, and reporting that as a failed checkpoint would
    /// push a caller toward writing it again.
    pub fn checkpoint(&mut self) -> Result<PathBuf, Error> {
        Snapshot::write(&self.dir, &self.header, self.version, &self.committed)
    }

    /// Drop older checkpoints, keeping the newest `keep`.
    pub fn prune(&mut self, keep: usize) -> Result<usize, Error> {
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
    /// deliberately not a method on an open store — a second handle on the same log is exactly the uncoordinated
    /// second writer this milestone does not prevent.
    pub fn audit(dir: &Path, expect: &StoreHeader) -> Result<Audit, Error> {
        let Opened {
            journal,
            replay,
            state,
            recovery,
        } = recover(dir, expect)?;
        let records = replay.records();
        Ok(Audit {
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
        })
    }

    /// Fold the staged records onto a copy of the committed state and require the result to be the state this
    /// store is serving. A refusal here means a mutation reached `working` without a record, or a record was
    /// staged for a change that never happened — either way, the log about to be written could not be replayed.
    ///
    /// The proof costs one graph copy and two digests. That is deliberate: a commit already pays a graph copy,
    /// a rebuild of every index and a device sync, so this is not the expensive part. When a state makes it
    /// expensive, the check belongs next to the write set the Transaction Engine is assembling rather than at
    /// the moment of commitment.
    fn verify_staged(&self) -> Result<(), Error> {
        let mut replayed = self.committed.clone();
        replayed.fold_all(&self.staged).map_err(|mut error| {
            error.at = Loc::field(["store", "staged"]);
            error.site = "store";
            error
        })?;
        if replayed.digest()? == self.working.digest()? {
            return Ok(());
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

/// What a directory reported when it was read rather than opened.
#[derive(Clone, Debug)]
pub struct Audit {
    /// What the file's own header frame claims, which is where the store was created.
    pub header: StoreHeader,
    /// Which version the store is at: the header's, or the last step its log records.
    pub reached: AppVersion,
    /// The schema steps the log records, oldest first. Empty for a store that has never been migrated, which is
    /// what makes an unmigrated directory distinguishable from a migrated one on a report instead of by guesswork.
    pub migrations: Vec<(AppVersion, AppVersion)>,
    /// The last version the log proved.
    pub version: u64,
    pub commits: usize,
    /// Every record the log holds, including those a checkpoint already covered.
    pub records: usize,
    pub journal_bytes: u64,
    /// The state the checkpoint and the log together produce.
    pub state: Graph,
    pub recovery: Recovery,
    /// Every transaction the log proved, oldest first. The counts above are a summary of this, and a report
    /// that only said "6 records" could not answer the question a person recovering a store actually asks,
    /// which is *which* six.
    pub log: Replay,
}

impl Audit {
    pub fn digest(&self) -> Result<u64, Error> {
        self.state.digest()
    }

    /// How many transactions carried a schema step.
    ///
    /// Counted from the frames and not read off [`migrations`](Audit::migrations), because the two differ in the
    /// case a report has to state honestly: one transaction may record two steps, and a store migrated twice is
    /// then one transaction rather than the two a list of steps implies. A reader deciding whether to trust a
    /// directory wants the number of commits that moved it, which is what this counts.
    pub fn carried_by(&self) -> usize {
        self.log
            .frames
            .iter()
            .filter(|frame| {
                frame
                    .records
                    .iter()
                    .any(|record| matches!(record, Record::Upgraded { .. }))
            })
            .count()
    }

    /// Whether the recovered state is one this definition would authorise. One of the checks `uar memory`
    /// reports, and the only one that needs the definition as well as the directory.
    pub fn check_against(&self, schema: &Schema) -> Result<(), Error> {
        schema.check(&self.state)
    }

    /// The commits a report should show: the most recent `count`, oldest first, or every transaction when the
    /// log is shorter than that. A store with four thousand commits is not served by printing four thousand
    /// lines, and a store with three is not served by a window that silently drops two.
    pub fn recent(&self, count: usize) -> &[Frame] {
        let skip = self.log.frames.len().saturating_sub(count);
        &self.log.frames[skip..]
    }

    /// The counts a report prints beside the digest.
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        (
            self.state.objects(),
            self.state.links(),
            self.state.cells(),
            self.state.edge_cells(),
        )
    }
}

/// What reading a store's directory produced. Internal because only [`Store::open`] and [`Store::audit`] can
/// ask for it, and both have to agree about what recovery means.
struct Opened {
    journal: Journal,
    replay: Replay,
    state: Graph,
    recovery: Recovery,
}

/// Recover the state a directory committed.
///
/// Checkpoint first, then the log from that version on. Both halves are needed and neither is trusted alone:
/// a checkpoint older than the log is normal and costs a little replay, while a checkpoint *newer* than the log
/// is a directory whose two files came from different histories and cannot be reconciled by guessing.
fn recover(dir: &Path, expect: &StoreHeader) -> Result<Opened, Error> {
    let (journal, replay) = Journal::attach(&Store::journal_path(dir), expect)?;
    let selection = Snapshot::newest(dir, expect)?;
    let mut recovery = Recovery {
        refused: selection.skipped.clone(),
        torn: replay.torn.clone(),
        records: 0,
        replayed: 0,
        checkpoint: None,
        checkpoint_version: 0,
    };
    let mut state = match selection.checkpoint {
        Some(checkpoint) => {
            if checkpoint.version > journal.version() {
                return Err(Error::new(
                    Kind::VersionMismatch,
                    Loc::field(["store", "checkpoint"]),
                    "store",
                    format!(
                        "{} holds version {}, but the log beside it has only reached {} — these two files are \
                         not one history",
                        checkpoint.path.display(),
                        checkpoint.version,
                        journal.version()
                    ),
                ));
            }
            recovery.checkpoint = Some(checkpoint.path.clone());
            recovery.checkpoint_version = checkpoint.version;
            checkpoint.graph
        }
        None => Graph::new(),
    };
    for frame in replay
        .frames
        .iter()
        .filter(|frame| frame.version > recovery.checkpoint_version)
    {
        state.fold_all(&frame.records).map_err(|mut error| {
            error.at = Loc::key(vec![
                crate::diagnostic::Key::name("journal"),
                crate::diagnostic::Key::Index(frame.version as usize),
            ]);
            error.site = "recovery";
            error
        })?;
        recovery.replayed += 1;
        recovery.records += frame.records.len();
    }
    Ok(Opened {
        journal,
        replay,
        state,
        recovery,
    })
}

/// The committed half, asked again as a cached basis needs to be.
///
/// A newtype rather than the [`Host`] implementation, for two reasons that are both about this file's central
/// rule. A basis is re-asked of `committed` and *never* of `working`: a staged write that a refused transaction
/// discards must not have expired an answer, because no state the log acknowledged ever held it. And the store
/// must hand the cache something to ask while holding the cache itself mutably, which two disjoint field borrows
/// permit and one `&mut self` would not.
///
/// The facts come back in the shape they were recorded in, so a comparison is a straight
/// [`Part`]`s` equality rather than a re-derivation of which field of the state answers which kind of part.
struct Committed<'a>(&'a Graph);

impl Observed for Committed<'_> {
    fn look(&self, fact: &Part) -> Part {
        match *fact {
            Part::Cell { field, obj, .. } => {
                Part::cell(field, obj, Host::field(self.0, Focus::Instance(obj), field))
            }
            // The relation is carried rather than guessed at: this graph holds no definition, so an attribute
            // symbol alone does not say which of two relations joining one pair it belongs to.
            Part::Attribute {
                field,
                relation,
                from,
                to,
                ..
            } => Part::attribute(
                field,
                relation,
                from,
                to,
                Host::field(self.0, Focus::Edge { relation, from, to }, field),
            ),
            Part::Exists { obj, .. } => Part::exists(obj, self.0.exists(obj)),
            Part::Members { unit, .. } => Part::members(unit, self.0.members(unit)),
            Part::Reach { relation, from, .. } => {
                Part::reach(relation, from, self.0.reach(from, relation))
            }
            Part::Edges { relation, .. } => Part::edges(relation, self.0.edges(relation)),
        }
    }
}

/// The committed state, asked only which links exist.
///
/// The other half of the edge milestone 6 opened: [`Reach`] is the dependency
/// engine's own trait — four set-shaped questions, no values and no meanings — and this implementation is what
/// lets a coordinator holding a [`Schedule`](crate::dependency::Schedule) resolve a change set against a real
/// state after the call has ended. The two edge questions go through [`Indexes`] rather than the graph, which is
/// the whole reason the index exists: narrowing an invalidation over a large unit then costs the reached rows and
/// not a scan of every link the relation holds.
///
/// The committed half, deliberately, and not the working one a [`Host`] read answers from. A schedule written
/// against a state the log has not acknowledged would drop answers that a refused transaction then makes correct
/// again — the same reasoning that keeps a [`Basis`] pointed at `committed`.
impl Reach for Store {
    fn members(&self, unit: SymbolId) -> Vec<ObjId> {
        Host::members(&self.committed, unit)
    }

    fn targets(&self, relation: SymbolId, from: ObjId) -> Vec<ObjId> {
        self.indexes.targets(relation, from).to_vec()
    }

    fn sources(&self, relation: SymbolId, to: ObjId) -> Vec<ObjId> {
        self.indexes.sources(relation, to).to_vec()
    }

    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)> {
        Host::edges(&self.committed, relation)
    }
}

/// The durable host.
///
/// Reads are answered from the working half, so an activation sees its own writes, and every mutation is
/// mirrored into a record as it is applied. The two guards that appear in each write arm — refuse what the state
/// cannot support, and stay silent about what did not change — are what keep the write set replayable: a record
/// is a fact about the past, so a link between instances that do not exist would make a log the store itself
/// cannot read back, and writing down a value that was already there would make the log a transcript of
/// requests rather than of commits.
impl Host for Store {
    fn field(&self, focus: Focus, field: SymbolId) -> Option<Value> {
        Host::field(&self.working, focus, field)
    }

    fn exists(&self, obj: ObjId) -> bool {
        self.working.exists(obj)
    }

    fn members(&self, unit: SymbolId) -> Vec<ObjId> {
        self.working.members(unit)
    }

    /// One hop, from the state rather than from the derived index.
    ///
    /// The index describes the committed version and this must include the activation's own links, so using it
    /// here would be both wrong and stale-by-construction. Where the index earns its keep is a query over the
    /// whole state — [`Store::indexes`], and the multi-hop [`Indexes::reached_from`](crate::memory::Indexes::reached_from).
    fn reach(&self, from: Option<ObjId>, relation: SymbolId) -> Vec<ObjId> {
        self.working.reach(from, relation)
    }

    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)> {
        self.working.edges(relation)
    }

    fn create(&mut self, unit: SymbolId) -> ObjId {
        let obj = self.working.create(unit);
        self.staged.push(Record::create(obj));
        obj
    }

    fn write(&mut self, obj: ObjId, field: SymbolId, value: Value) {
        debug_assert!(
            self.working.exists(obj),
            "a field was written to an instance that does not exist"
        );
        if !self.working.exists(obj) {
            return;
        }
        let before = Host::field(&self.working, Focus::Instance(obj), field);
        Host::write(&mut self.working, obj, field, value.clone());
        self.stage(Scope::Instance { obj, field }, before, &value);
    }

    fn write_edge(
        &mut self,
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
        field: SymbolId,
        value: Value,
    ) {
        debug_assert!(
            self.working.linked(relation, from, to),
            "an attribute was written on an edge that does not exist"
        );
        if !self.working.linked(relation, from, to) {
            return;
        }
        let before = Host::field(&self.working, Focus::Edge { relation, from, to }, field);
        Host::write_edge(&mut self.working, relation, from, to, field, value.clone());
        self.stage(
            Scope::Edge {
                relation,
                from,
                to,
                field,
            },
            before,
            &value,
        );
    }

    fn erase(&mut self, obj: ObjId) {
        debug_assert!(
            self.working.exists(obj),
            "an instance was erased that does not exist"
        );
        if !self.working.exists(obj) {
            return;
        }
        // The links go down first, as their own records. What a cascade *did* is then a fact in the log rather
        // than a rule the definition could change before the next replay, and the recovered state is the state
        // that was committed.
        for (relation, from, to) in self.working.edges_lost_by(obj) {
            self.staged.push(Record::unlink(relation, from, to));
        }
        Host::erase(&mut self.working, obj);
        self.staged.push(Record::erase(obj));
    }

    fn connect(&mut self, relation: SymbolId, from: ObjId, to: ObjId) {
        debug_assert!(
            self.working.exists(from) && self.working.exists(to),
            "an edge was made between instances that do not exist"
        );
        if !self.working.exists(from)
            || !self.working.exists(to)
            || self.working.linked(relation, from, to)
        {
            return;
        }
        Host::connect(&mut self.working, relation, from, to);
        self.staged.push(Record::link(relation, from, to));
    }

    fn disconnect(&mut self, relation: SymbolId, from: ObjId, to: ObjId) {
        if !self.working.linked(relation, from, to) {
            // Already unlinked is already true, and the edge's attributes went with it the first time — the
            // [`Record::Unlink`] grammar says an edge is gone *with* its attributes, so there is nothing left
            // for a second record to carry.
            return;
        }
        Host::disconnect(&mut self.working, relation, from, to);
        self.staged.push(Record::unlink(relation, from, to));
    }

    /// Ask the Reactive region before the answer is computed, which is the whole of what the store gives the
    /// engine: a value it no longer has to evaluate, and the version it was true at.
    fn answer(&mut self, observer: Observer, held: Held) -> Cached {
        match self.ask(observer, held) {
            Answer::Serve(entry) => Cached::Served {
                value: entry.value.clone(),
                at: entry.at,
            },
            // The store dropped the entry as it refused, so the caller's recomputation replaces it rather than
            // arguing with it. `UAR062` is what this branch *was*, and a caller that wants the sentence asks
            // [`answer_at`](Store::answer_at) or reads [`verify`](Store::verify).
            Answer::Stale(_) => Cached::Stale,
            Answer::Absent => Cached::Absent,
        }
    }

    /// Hold an answer the engine evaluated at the version this store has acknowledged.
    ///
    /// `self.version` and not the caller's claim: within an activation the log has not moved, so an answer
    /// offered here is by construction offered at an acknowledged version and
    /// [`DEP_ANSWER_UNCOMMITTED`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED) cannot arise from this path.
    /// It arises from [`note_answer`](Store::note_answer), which is the form that trusts a caller's tag.
    fn note_answer(&mut self, observer: Observer, held: Held, value: Value, basis: Basis) -> bool {
        let at = self.version;
        Store::note_answer(self, observer, held, Entry::new(value, basis, at)).is_ok()
    }
}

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
    ///   [`Held`] draws about an answer: two relations may join one pair, so an attribute belongs to a pair
    ///   *under* a relation.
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
mod tests {
    use super::*;
    use crate::identity::fingerprint;
    use std::fs;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn scratch(tag: &str) -> PathBuf {
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-store-{}-{tag}-{nth}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a scratch directory can be made");
        dir
    }

    fn header() -> StoreHeader {
        StoreHeader::of(
            fingerprint("shop.app"),
            AppVersion::parse("1.4.2").expect("a strict version"),
        )
    }

    #[test]
    fn a_header_round_trips_through_the_exact_bytes() {
        let written = header();
        let bytes = written.encode();
        assert_eq!(StoreHeader::decode(&bytes), Some(written.clone()));
        assert_eq!(
            bytes,
            StoreHeader::decode(&bytes).expect("decodes").encode(),
            "the encoding is canonical: decoding then encoding again gives the same bytes"
        );
        assert_eq!(
            bytes.len(),
            4 + 8 + 12 + 4 + 8,
            "fixed-width fields, no padding — the last eight are the definition fingerprint"
        );
    }

    #[test]
    fn a_header_that_is_not_exactly_a_header_is_refused() {
        let mut short = header().encode();
        short.pop();
        assert_eq!(StoreHeader::decode(&short), None);
        let mut long = header().encode();
        long.push(0);
        assert_eq!(
            StoreHeader::decode(&long),
            None,
            "trailing bytes are damage"
        );
        assert_eq!(StoreHeader::decode(&[]), None);
    }

    #[test]
    fn two_builds_that_agree_about_the_application_agree_about_the_bytes() {
        // The point of canonical headers: a digest over a snapshot is only meaningful if the header is part
        // of what it covers and does not depend on whose platform wrote it.
        assert_eq!(
            header().encode(),
            StoreHeader::of(
                fingerprint("shop.app"),
                AppVersion::parse("1.4.2").expect("a strict version")
            )
            .encode()
        );
        assert_ne!(
            header().encode(),
            StoreHeader::of(
                fingerprint("shop.app"),
                AppVersion::parse("1.4.3").expect("a strict version")
            )
            .encode()
        );
    }

    #[test]
    fn a_header_from_before_the_fingerprint_is_old_rather_than_unreadable() {
        // The distinction this file's whole diagnostic design rests on: a format this build does not write is
        // *unsupported*, which sends a person to a migration, while a header that does not decode is *damage*,
        // which sends them to a backup. Layout 2 was 28 bytes and the header is now 36, so reading the missing
        // eight as corruption would report a healthy old store as a broken one.
        let mut before = Writer::new();
        before.u32(FINGERPRINT_FORMAT - 1);
        before.symbol(fingerprint("shop.app"));
        let v = AppVersion::parse("1.4.2").expect("a strict version");
        before.u32(v.major);
        before.u32(v.minor);
        before.u32(v.patch);
        before.u32(IDENTITY_SCHEME);
        let bytes = before.take();
        assert_eq!(
            bytes.len(),
            4 + 8 + 12 + 4,
            "the layout that preceded the fingerprint"
        );
        let found = StoreHeader::decode(&bytes).expect("an old header is readable");
        assert_eq!(found.definition, 0, "and claims nothing it did not have");
        assert_eq!(found.format, FINGERPRINT_FORMAT - 1);
        let error = found
            .check(&header())
            .expect_err("which is still not a layout this build writes");
        assert_eq!(error.kind, Kind::FormatUnsupported);
    }

    #[test]
    fn a_fingerprint_disagreement_warns_and_never_refuses() {
        // A *content* fingerprint, which is `codec`'s and not `identity`'s: this field describes bytes, not a
        // declaration path, and the two must not be mistaken for one another even in a test.
        let yesterday = crate::memory::codec::fingerprint(b"the shop as it compiled yesterday");
        let today = crate::memory::codec::fingerprint(b"the shop as it compiles today");
        let written = StoreHeader {
            definition: yesterday,
            ..header()
        };
        let asking = StoreHeader {
            definition: today,
            ..header()
        };
        assert!(
            written.logic_changed(&asking),
            "two different claims are a moved definition"
        );
        written
            .check(&asking)
            .expect("and the state is still openable, because nothing in it stopped making sense");
        // Two silences are not a disagreement: a store that was never told, and a caller that is not claiming.
        assert!(!header().logic_changed(&asking));
        assert!(!written.logic_changed(&header()));
        assert!(
            !asking.logic_changed(&asking),
            "the same definition did not change"
        );
    }

    #[test]
    fn every_way_a_store_can_be_somebody_elses_names_itself() {
        let written = header();
        let cases = [
            (
                StoreHeader {
                    format: 99,
                    ..written.clone()
                },
                Kind::FormatUnsupported,
                "format",
            ),
            (
                StoreHeader {
                    identity_scheme: 99,
                    ..written.clone()
                },
                Kind::SchemeMismatch,
                "identity scheme",
            ),
            (
                StoreHeader {
                    app: fingerprint("crm.app"),
                    ..written.clone()
                },
                Kind::AppMismatch,
                "application",
            ),
            (
                StoreHeader {
                    version: AppVersion::parse("2.0.0").expect("a strict version"),
                    ..written.clone()
                },
                Kind::VersionMismatch,
                "schema version",
            ),
        ];
        for (found, expected, field) in cases {
            let error = found
                .check(&written)
                .expect_err("state cannot be opened as something it is not");
            assert_eq!(error.kind, expected, "{field} reported the wrong promise");
            assert!(
                error.detail.contains(field),
                "the report must name the field that disagreed: {}",
                error.detail
            );
        }
        written.check(&written).expect("a store is itself");
    }

    #[test]
    fn a_wrong_scheme_is_refused_before_a_wrong_version_is_even_considered() {
        // Both are true of this header, and the one that matters first is the scheme: with identities
        // minted differently, every symbol in the file means something else, so the version comparison
        // would be comparing two different applications' numbers.
        let found = StoreHeader {
            identity_scheme: IDENTITY_SCHEME + 1,
            version: AppVersion::parse("9.9.9").expect("a strict version"),
            ..header()
        };
        let error = found.check(&header()).expect_err("two mismatches at once");
        assert_eq!(error.kind, Kind::SchemeMismatch);
    }

    // ---- the durable store ----

    fn product() -> SymbolId {
        fingerprint("shop.unit.product")
    }

    fn customer() -> SymbolId {
        fingerprint("shop.unit.customer")
    }

    fn sku() -> SymbolId {
        fingerprint("shop.unit.product.prop.sku")
    }

    fn price() -> SymbolId {
        fingerprint("shop.unit.product.prop.price")
    }

    fn wishlist() -> SymbolId {
        fingerprint("shop.rel.wishlist")
    }

    fn bought() -> SymbolId {
        fingerprint("shop.rel.bought")
    }

    fn rank() -> SymbolId {
        fingerprint("shop.rel.wishlist.prop.rank")
    }

    /// A property the seed shop never writes.
    fn name() -> SymbolId {
        fingerprint("shop.unit.product.prop.name")
    }

    /// An operation identity, which no record but a key one names: a key says which command was asked, and a
    /// command is an operation rather than a unit.
    fn purchase() -> SymbolId {
        fingerprint("shop.operation.record_purchase")
    }

    fn quantity() -> SymbolId {
        fingerprint("shop.operation.record_purchase.in.quantity")
    }

    fn total() -> SymbolId {
        fingerprint("shop.operation.record_purchase.out.total")
    }

    /// A store with one committed product and one committed customer.
    fn opened(tag: &str) -> (PathBuf, Store) {
        let dir = scratch(tag);
        let mut store = Store::create(&dir, &header()).expect("a store can be initialized");
        let mug = store.create(product());
        let ann = store.create(customer());
        store.write(mug, sku(), Value::text("MUG-1"));
        store.connect(wishlist(), ann, mug);
        store
            .commit()
            .expect("and one transaction can be committed");
        (dir, store)
    }

    #[test]
    fn a_committed_store_comes_back_as_the_exact_state_that_was_made() {
        let (dir, store) = opened("restart");
        let wanted = store.digest().expect("a committed state is digestible");
        let version = store.version();
        drop(store);
        // A second `open` is a second process: nothing is inherited but the bytes.
        let mut back = Store::open(&dir, &header()).expect("the store reopens");
        assert_eq!(back.version(), version);
        assert_eq!(
            back.digest().expect("the recovered state is digestible"),
            wanted,
            "recovery returns the state that was committed, not a near copy of it"
        );
        assert!(
            back.is_clean(),
            "a fresh process starts with nothing staged"
        );
        let mug = ObjId::new(product(), 1);
        let ann = ObjId::new(customer(), 1);
        assert_eq!(
            back.field(Focus::Instance(mug), sku()),
            Some(Value::text("MUG-1"))
        );
        assert_eq!(back.reach(Some(ann), wishlist()), vec![mug]);
        assert_eq!(back.state().objects(), 2);
        // And the identity a spent sequence protects is still spent after the restart.
        assert_eq!(
            back.create(product()).seq,
            2,
            "the recovered store does not reissue number 1"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_read_sees_the_activations_own_work_before_any_of_it_is_durable() {
        let (dir, mut store) = opened("read-your-writes");
        let cup = store.create(product());
        store.write(cup, price(), Value::decimal(999, 2));
        let bo = store.create(customer());
        store.connect(bought(), bo, cup);
        assert!(
            store.exists(cup),
            "the instance the call made is visible to it"
        );
        assert_eq!(
            store.field(Focus::Instance(cup), price()),
            Some(Value::decimal(999, 2))
        );
        assert_eq!(store.reach(Some(bo), bought()), vec![cup]);
        assert_eq!(Host::edges(&store, bought()), vec![(bo, cup)]);
        assert_eq!(
            Host::members(&store, product()),
            vec![ObjId::new(product(), 1), cup],
            "in creation order, as the state keeps it"
        );
        assert_eq!(store.version(), 1, "and none of it has taken a version");
        assert_eq!(
            store.state().objects(),
            2,
            "the committed half still holds the shop it started with"
        );
        assert!(
            store.indexes().sources(bought(), cup).is_empty(),
            "the derived answers describe the committed state, which is why they cannot be consulted here"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_uncommitted_activation_leaves_nothing_in_the_file() {
        let (dir, mut store) = opened("uncommitted");
        let bytes = store.journal_bytes();
        let commits = store.commits();
        let cup = store.create(product());
        store.write(cup, sku(), Value::text("CUP-1"));
        drop(store);
        let back = Store::open(&dir, &header()).expect("reopening");
        assert_eq!(
            back.version(),
            1,
            "the process that never committed took no version with it"
        );
        assert_eq!(back.commits(), commits);
        assert_eq!(back.journal_bytes(), bytes, "the file never heard about it");
        assert!(!back.exists(cup));
        assert_eq!(back.state().objects(), 2);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn aborting_discards_the_write_set_and_a_never_committed_identity_is_reusable() {
        let (dir, mut store) = opened("abort");
        let cup = store.create(product());
        store.write(cup, sku(), Value::text("CUP-1"));
        store.write(ObjId::new(product(), 1), price(), Value::decimal(10, 0));
        assert_eq!(
            store.staged().len(),
            3,
            "a create, a set on it, and a set on the old one"
        );
        assert_eq!(store.abort(), 3, "and all three are thrown away");
        assert!(store.is_clean());
        assert_eq!(
            store.working().objects(),
            2,
            "the working half is the committed one again"
        );
        assert_eq!(
            store.field(Focus::Instance(ObjId::new(product(), 1)), price()),
            Some(Value::Missing),
            "including a value the call wrote and never committed"
        );
        let again = store.create(product());
        assert_eq!(
            again, cup,
            "a sequence that never became a fact is the one sequence this store may hand out twice"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_erase_that_took_links_down_is_written_as_the_links_and_not_as_a_rule() {
        let (dir, mut store) = opened("cascade");
        let mug = ObjId::new(product(), 1);
        let ann = ObjId::new(customer(), 1);
        store.connect(bought(), ann, mug);
        store.write_edge(wishlist(), ann, mug, rank(), Value::Int(7));
        store
            .commit()
            .expect("two relations now join the same pair");
        store.erase(mug);
        assert_eq!(
            store.staged().last(),
            Some(&Record::erase(mug)),
            "the erase is the last thing said, after everything it cost"
        );
        let links = &store.staged()[..store.staged().len() - 1];
        assert!(links.contains(&Record::unlink(wishlist(), ann, mug)));
        assert!(links.contains(&Record::unlink(bought(), ann, mug)));
        assert_eq!(
            links.len(),
            2,
            "and nothing else: the attribute went with its edge"
        );
        let wanted = store
            .working
            .digest()
            .expect("the state after the erase is digestible");
        store.commit().expect("the cascade is durable");
        drop(store);
        let back = Store::open(&dir, &header()).expect("and recovers");
        assert_eq!(back.digest().expect("a state is digestible"), wanted);
        assert!(!back.exists(mug));
        assert!(Host::edges(&back, wishlist()).is_empty());
        assert_eq!(back.commits(), 3);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_log_records_what_changed_and_not_what_was_asked() {
        let (dir, mut store) = opened("minimal");
        let mug = ObjId::new(product(), 1);
        let ann = ObjId::new(customer(), 1);
        store.write(mug, price(), Value::decimal(1250, 2));
        store.write(mug, price(), Value::decimal(1250, 2));
        assert_eq!(
            store.staged(),
            &[Record::set(
                Scope::Instance {
                    obj: mug,
                    field: price()
                },
                Value::decimal(1250, 2),
            )],
            "asking twice for one value is one fact"
        );
        store.write(mug, name(), Value::Missing);
        assert_eq!(
            store.staged().len(),
            1,
            "clearing a cell that was never written is not an event, and `Set(Missing)` is not a record"
        );
        store.write(mug, price(), Value::Missing);
        assert_eq!(
            store.staged(),
            &[
                Record::set(
                    Scope::Instance {
                        obj: mug,
                        field: price()
                    },
                    Value::decimal(1250, 2),
                ),
                Record::unset(Scope::Instance {
                    obj: mug,
                    field: price()
                }),
            ],
            "12.50 arriving and then going is two facts, in the order they happened"
        );
        assert_eq!(
            store.working().cells(),
            1,
            "and the state ends where the records leave it"
        );
        store.connect(wishlist(), ann, mug);
        assert_eq!(
            store.staged().len(),
            2,
            "linking an edge that already exists is not a fact either"
        );
        store.connect(bought(), ann, mug);
        store.connect(bought(), ann, mug);
        store.disconnect(bought(), ann, mug);
        store.disconnect(bought(), ann, mug);
        assert_eq!(
            store.staged()[2..],
            [
                Record::link(bought(), ann, mug),
                Record::unlink(bought(), ann, mug)
            ],
            "a link and its removal are both facts; doing either of them twice is not"
        );
        assert_eq!(
            store.working().links(),
            1,
            "and only the seed shop's wish survives"
        );
        store.commit().expect("a replayable write set commits");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn committing_nothing_costs_no_version_and_no_frame() {
        let (dir, mut store) = opened("empty-commit");
        let bytes = store.journal_bytes();
        assert_eq!(
            store.commit().expect("a read-only activation may commit"),
            store.version(),
            "and it is told the version it already had"
        );
        assert_eq!(
            store.journal_bytes(),
            bytes,
            "the log holds no frame for nothing"
        );
        assert_eq!(store.commits(), 1);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_mutation_that_forgot_to_journal_itself_is_refused_before_the_log_is_written() {
        // The bug this catches is a store's own, not the application's: a code path that changed the state
        // without staging a record. Committing it would produce a file that replays to something else.
        let (dir, mut store) = opened("unjournalled");
        let cup = Host::create(&mut store.working, product());
        Host::write(&mut store.working, cup, sku(), Value::text("CUP-1"));
        let error = store
            .commit()
            .expect_err("an empty write set over a drifted state is not a no-op");
        assert_eq!(error.kind, Kind::DigestMismatch);
        assert!(
            error.detail.contains("0 staged record"),
            "the report has to say how far the staging was short: {}",
            error.detail
        );
        assert_eq!(store.version(), 1, "nothing was acknowledged");
        assert_eq!(store.commits(), 1);
        drop(store);
        let back =
            Store::open(&dir, &header()).expect("and the directory still opens as what it was");
        assert_eq!(
            back.state().objects(),
            2,
            "the mistake stays inside the process that made it"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_checkpoint_shortens_recovery_without_changing_what_comes_back() {
        let (dir, mut store) = opened("checkpoint");
        for nth in 1..=4 {
            let obj = store.create(product());
            store.write(obj, price(), Value::Int(nth));
            store.commit().expect("a transaction per product");
        }
        let checkpointed = store.version();
        store
            .checkpoint()
            .expect("a checkpoint of the committed state lands");
        for nth in 5..=7 {
            let obj = store.create(product());
            store.write(obj, price(), Value::Int(nth));
            store.commit().expect("and more transactions after it");
        }
        let wanted = store.digest().expect("a state is digestible");
        let commits = store.commits();
        drop(store);
        let back = Store::open(&dir, &header()).expect("recovery starts from the checkpoint");
        assert_eq!(back.digest().expect("and ends at the same state"), wanted);
        assert_eq!(
            back.commits(),
            commits,
            "the log still holds every transaction"
        );
        assert_eq!(back.recovery().checkpoint_version, checkpointed);
        assert_eq!(
            back.recovery().replayed,
            3,
            "five transactions were already inside the image: only the last three were folded"
        );
        assert_eq!(back.version(), 8, "seven commits after the initial one");
        assert!(
            back.indexes().is_current(back.version()),
            "and the indexes were rebuilt at that version"
        );
        // The same directory with the checkpoint removed replays everything, which is the number it bought.
        for path in Snapshot::find(&dir).expect("the checkpoint can be listed") {
            fs::remove_file(path).expect("and removed");
        }
        let mut whole = Store::open(&dir, &header()).expect("the log alone is a complete history");
        assert_eq!(whole.digest().expect("and the same state"), wanted);
        assert_eq!(
            whole.recovery().replayed,
            commits,
            "which is what a checkpoint is for"
        );
        assert!(whole.recovery().replayed_from_the_beginning());
        assert_eq!(
            whole.recovery().records,
            4 + (commits - 1) * 2,
            "the first transaction carried four records and every later one a create and a write"
        );
        // And a store that came back from the log may checkpoint again, keeping a fallback beside it.
        whole
            .checkpoint()
            .expect("the reopened store may checkpoint");
        Snapshot::write(&dir, whole.header(), 7, whole.state())
            .expect("an older one can sit beside it");
        assert_eq!(Snapshot::find(&dir).expect("both are listed").len(), 2);
        assert_eq!(
            whole
                .prune(KEEP_CHECKPOINTS)
                .expect("keeping two is not a deletion"),
            0,
            "nothing is old yet"
        );
        assert_eq!(
            whole.prune(1).expect("and the floor refuses to leave one"),
            0,
            "one checkpoint has no fallback, which is why asking for one keeps two"
        );
        assert_eq!(Snapshot::find(&dir).expect("still two").len(), 2);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_checkpoint_ahead_of_its_log_is_refused_rather_than_repaired() {
        let (dir, store) = opened("ahead");
        // A checkpoint from a longer life of the same application, dropped beside a log that never saw it.
        Snapshot::write(&dir, store.header(), 9, store.state()).expect("the file can be placed");
        drop(store);
        let error = Store::open(&dir, &header()).expect_err("two histories are not one store");
        assert_eq!(error.kind, Kind::VersionMismatch);
        assert!(
            error.detail.contains("not one history"),
            "and the report says what cannot be reconciled: {}",
            error.detail
        );
        // Choosing the older valid checkpoint instead would discard committed transactions, so `audit` refuses
        // too rather than reporting a state that is quietly missing facts.
        Store::audit(&dir, &header()).expect_err("the same refusal, read-only");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn two_writers_without_a_coordinator_are_detected_rather_than_merged() {
        // Milestone 4 does not lock the log, and milestone 5 did not put a lock above it: what the store does is
        // refuse to pretend an uncoordinated second writer worked. Two frames claiming one version make the log
        // unreadable rather than quietly interleaved.
        let (dir, mut first) = opened("two-writers");
        let mut second = first.clone();
        first.create(product());
        second.create(customer());
        first.commit().expect("the first writer commits");
        second.commit().expect("and nothing stopped the second");
        drop(first);
        drop(second);
        let error =
            Store::open(&dir, &header()).expect_err("the log now numbers two commits as one");
        assert_eq!(error.kind, Kind::RecordCorrupt);
        assert!(
            error.detail.contains("follows committed version"),
            "the report names the ordering rule that broke: {}",
            error.detail
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_transaction_that_never_finished_is_dropped_and_the_committed_half_survives() {
        let (dir, store) = opened("torn");
        let wanted = store.digest().expect("a state is digestible");
        let bytes = store.journal_bytes();
        drop(store);
        let path = Store::journal_path(&dir);
        // A frame header whose body never arrived, which is what a crash between the write and the sync leaves.
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("the log can be appended to");
        file.write_all(&[7, 0, 0, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0])
            .expect("half a commit");
        drop(file);
        let back = Store::open(&dir, &header())
            .expect("recovery is not stopped by a tail it never acknowledged");
        assert_eq!(
            back.digest().expect("and the state is the committed one"),
            wanted
        );
        assert_eq!(back.commits(), 1);
        assert!(
            back.recovery().torn.is_some(),
            "the accident is reported rather than quietly repaired"
        );
        assert_eq!(
            fs::metadata(&path).expect("the log can be measured").len(),
            bytes,
            "and the bytes that could not be read are gone, so the next open does not see them twice"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn derived_answers_are_rebuilt_on_open_and_never_written() {
        let (dir, store) = opened("indexes");
        let before = store.indexes().digest().expect("an index is digestible");
        let mug = ObjId::new(product(), 1);
        let ann = ObjId::new(customer(), 1);
        assert_eq!(store.indexes().targets(wishlist(), ann), vec![mug]);
        assert_eq!(store.indexes().sources(wishlist(), mug), vec![ann]);
        assert_eq!(
            store
                .indexes()
                .holders(sku(), &Value::text("MUG-1"))
                .expect("a lookup key"),
            vec![mug]
        );
        let mut names: Vec<String> = fs::read_dir(&dir)
            .expect("the directory can be listed")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![JOURNAL_FILE.to_string()],
            "the log is the only thing this store has written: a stored index would have to be trusted"
        );
        drop(store);
        let mut back = Store::open(&dir, &header()).expect("and reopening builds them again");
        assert_eq!(back.indexes().digest().expect("the same answers"), before);
        back.verify()
            .expect("which agree with the state they were derived from");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_scheduler_asks_the_store_which_links_exist_and_not_what_they_mean() {
        // The one edge milestone 6 opened, seen from the memory side: dependency's trait, answered by the
        // committed half — and by the index rather than by a scan, which is what makes the answer cheap.
        let (dir, store) = opened("reach");
        let mug = ObjId::new(product(), 1);
        let ann = ObjId::new(customer(), 1);
        let seen: &dyn Reach = &store;
        assert_eq!(seen.targets(wishlist(), ann), vec![mug]);
        assert_eq!(seen.sources(wishlist(), mug), vec![ann]);
        assert_eq!(seen.edges(wishlist()), vec![(ann, mug)]);
        assert_eq!(seen.members(customer()), vec![ann]);
        // A second handle stages an edge the log has never seen. A schedule must not be told about it, or a
        // discarded activation would have dropped answers that are still perfectly true of the state.
        let mut writer = Store::open(&dir, &header()).expect("the same directory again");
        let ghost = writer.create(product());
        writer.connect(wishlist(), ann, ghost);
        assert_eq!(
            writer.targets(wishlist(), ann),
            vec![mug],
            "the index describes the acknowledged version, not this handle's intentions"
        );
        assert_eq!(
            Reach::members(&writer, product()),
            vec![mug],
            "and neither does the graph of instances"
        );
        assert_eq!(
            Reach::members(&store, product()),
            vec![mug],
            "which is the same answer the untouched handle gives"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_directory_is_claimed_before_any_of_its_state_is_read() {
        let (dir, _store) = opened("claimed");
        let crm = StoreHeader::of(
            fingerprint("crm.app"),
            AppVersion::parse("1.4.2").expect("a strict version"),
        );
        let error =
            Store::open(&dir, &crm).expect_err("another application's state is not this one's");
        assert_eq!(error.kind, Kind::AppMismatch);
        Store::matches(&dir, &header())
            .expect("and the right application is told so without a replay");
        Store::matches(&dir, &crm).expect_err("and the wrong one is refused");
        Store::create(&dir, &header())
            .expect_err("initializing over a store that exists is a refusal");
        // A directory with no log contradicts nothing, which is what lets a caller choose to initialize.
        let fresh = scratch("fresh");
        Store::matches(&fresh, &crm).expect("nothing is there to disagree with");
        Store::open(&fresh, &header())
            .expect_err("but opening one that is not a store is still a refusal");
        fs::remove_dir_all(&fresh).ok();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_directory_can_be_read_without_being_used() {
        let (dir, mut store) = opened("audit");
        let cup = store.create(product());
        store.write(cup, price(), Value::decimal(50, 0));
        store.commit().expect("a second transaction");
        let audit = Store::audit(&dir, &header()).expect("auditing needs no live store");
        assert_eq!(audit.version, 2);
        assert_eq!(audit.commits, 2);
        assert_eq!(
            audit.records, 6,
            "the seed shop's four records, then this transaction's create and write"
        );
        assert_eq!(audit.journal_bytes, store.journal_bytes());
        assert_eq!(audit.state.objects(), 3);
        assert_eq!(audit.counts(), (3, 1, 2, 0));
        assert_eq!(
            audit.digest().expect("the audited state is digestible"),
            store.digest().expect("and is the state being served")
        );
        assert!(audit.recovery.replayed_from_the_beginning());
        assert_eq!(audit.header, store.header().clone());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn starting_an_application_means_whichever_case_the_directory_is_in() {
        let dir = scratch("open-or-create");
        let fresh = Store::open_or_create(&dir, &header()).expect("a missing store is initialized");
        assert_eq!(fresh.version(), 0);
        drop(fresh);
        let mut again =
            Store::open_or_create(&dir, &header()).expect("and an existing one is opened");
        again.create(product());
        again.commit().expect("one fact");
        drop(again);
        let third =
            Store::open_or_create(&dir, &header()).expect("opened rather than started over");
        assert_eq!(third.version(), 1);
        assert_eq!(third.state().objects(), 1);
        assert_eq!(third.commits(), 1);
        fs::remove_dir_all(&dir).ok();
    }

    // ---- milestone 6: the answers the store holds and never computes ----

    fn available() -> Observer {
        Observer::Derived(fingerprint("shop.prop.product.available"))
    }

    /// A basis over one committed cell, in the shape a caller that evaluated something would hand back.
    fn basis_on(obj: ObjId, field: SymbolId, saw: Option<Value>) -> Basis {
        let mut basis = Basis::new();
        basis.push(Part::cell(field, obj, saw));
        basis
    }

    #[test]
    fn the_record_alphabet_becomes_the_change_alphabet() {
        // The mapping is this subsystem's whole new knowledge, so it is asserted on one record of each kind
        // rather than on a count: which variant each one lands on is the claim.
        let mug = ObjId::new(product(), 1);
        let ann = ObjId::new(customer(), 1);
        let records = vec![
            Record::create(mug),
            Record::set(
                Scope::Instance {
                    obj: mug,
                    field: sku(),
                },
                Value::text("MUG-1"),
            ),
            Record::link(wishlist(), ann, mug),
            Record::set(
                Scope::Edge {
                    relation: wishlist(),
                    from: ann,
                    to: mug,
                    field: rank(),
                },
                Value::Int(2),
            ),
            Record::unset(Scope::Instance {
                obj: mug,
                field: price(),
            }),
            Record::unlink(wishlist(), ann, mug),
            Record::erase(mug),
        ];
        let mut got: Vec<Change> = Store::delta(&records).changes().to_vec();
        got.sort_unstable();
        let mut want = vec![
            Change::Member { obj: mug },
            Change::Edge {
                relation: wishlist(),
                from: ann,
                to: mug,
            },
            Change::Cell {
                field: sku(),
                obj: mug,
            },
            Change::Cell {
                field: price(),
                obj: mug,
            },
            Change::Attribute {
                field: rank(),
                relation: wishlist(),
                from: ann,
                to: mug,
            },
        ];
        want.sort_unstable();
        assert_eq!(
            got, want,
            "seven records, five changes: the create and the erase are one membership, the link and the unlink \
             are one edge, and a link is no membership change for either end"
        );
        assert_eq!(
            got.iter()
                .filter(|change| matches!(change, Change::Cell { .. }))
                .count(),
            2,
            "the only cells are the two the records wrote: an erase of a row that held them adds none, because \
             the unlink before it carries every declared reach into the row"
        );
        assert!(
            Store::delta(&[]).is_empty(),
            "a transaction that changed nothing invalidated nothing"
        );
    }

    #[test]
    fn an_answer_survives_a_commit_that_moved_nothing_behind_it_and_dies_at_one_that_did() {
        let dir = scratch("answer-basis");
        let mut store = Store::create(&dir, &header()).expect("a store");
        let mug = store.create(product());
        store.write(mug, sku(), Value::text("MUG-1"));
        store.commit().expect("one product");
        assert!(
            store.answers().is_empty(),
            "a state this process committed has no answers until something evaluates one"
        );
        let at = store.version();
        store
            .note_answer(
                available(),
                Held::instance(mug),
                Entry::new(
                    Value::Int(1),
                    basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                    at,
                ),
            )
            .expect("an answer at an acknowledged version");
        // A second row arrives. Nothing about this one's basis moved, so the answer is still an answer.
        let ann = store.create(customer());
        let commit = store
            .commit_as(store.version())
            .expect("and the write set is a transaction");
        assert_eq!(
            commit.changes.changes(),
            [Change::Member { obj: ann }],
            "the receipt says what became durable in the alphabet a caller settles a cache with"
        );
        assert!(
            matches!(store.answer_at(available(), mug), Answer::Serve(_)),
            "an unrelated commit must not cost a recomputation, which is the defect this milestone removes"
        );
        assert_eq!(store.answers().hits(), 1);
        // Now the cell it was read from moves for real.
        store.write(mug, sku(), Value::text("MUG-2"));
        store.commit().expect("the same row, renamed");
        let moved = match store.answer_at(available(), mug) {
            Answer::Stale(moved) => *moved,
            other => panic!("the answer should have been refused, not {other:?}"),
        };
        assert_eq!(moved.observer, available());
        assert_eq!(
            moved.was,
            Part::cell(sku(), mug, Some(Value::text("MUG-1")))
        );
        assert_eq!(
            moved.now,
            Part::cell(sku(), mug, Some(Value::text("MUG-2")))
        );
        assert!(
            store.answers().is_empty(),
            "a refused answer is dropped rather than left on file to be found again"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_refused_or_undone_write_expires_no_answer() {
        // The milestone-6 counterpart of "a refusal appended nothing", proven at the layer a refusal happens:
        // a basis is re-asked of `committed`, so a staged write that never became a state cannot invalidate an
        // answer — and neither can one that was discarded.
        let dir = scratch("abort-answers");
        let mut store = Store::create(&dir, &header()).expect("a store");
        let mug = store.create(product());
        store.write(mug, sku(), Value::text("MUG-1"));
        store.commit().expect("one product");
        let at = store.version();
        let bytes = store.journal_bytes();
        store
            .note_answer(
                available(),
                Held::instance(mug),
                Entry::new(
                    Value::Int(1),
                    basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                    at,
                ),
            )
            .expect("acknowledged");
        store.write(mug, sku(), Value::text("MUG-2"));
        assert!(
            matches!(store.answer_at(available(), mug), Answer::Serve(_)),
            "a read of the working half is not a change to the state the answer describes"
        );
        assert_eq!(store.abort(), 1, "the staged write set is discarded");
        assert!(
            matches!(store.answer_at(available(), mug), Answer::Serve(_)),
            "and the answer it would have spoiled is still served"
        );
        assert_eq!(
            store.journal_bytes(),
            bytes,
            "nothing of this reached the log"
        );
        assert_eq!(store.answers().dropped(), 0);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_answer_about_a_version_the_log_has_not_proved_is_refused() {
        let dir = scratch("answer-uncommitted");
        let mut store = Store::create(&dir, &header()).expect("a store");
        let mug = store.create(product());
        store.write(mug, sku(), Value::text("MUG-1"));
        store.commit().expect("one product");
        let ahead = store.version() + 1;
        let error = store
            .note_answer(
                available(),
                Held::instance(mug),
                Entry::new(
                    Value::Int(1),
                    basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                    ahead,
                ),
            )
            .expect_err(
                "a version the log has not acknowledged describes a state that may never exist",
            );
        assert_eq!(error.kind, crate::dependency::Kind::AnswerUncommitted);
        assert_eq!(
            error.kind.code(),
            crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED
        );
        assert!(
            error.kind.is_caller_fault(),
            "the only dependency failure that is the caller's ordering mistake"
        );
        assert!(store.answers().is_empty(), "a refusal caches nothing");
        // Make the version real, and the same answer becomes acceptable.
        store.create(product());
        store.commit().expect("version 2");
        let at = store.version();
        assert_eq!(at, ahead);
        store
            .note_answer(
                available(),
                Held::instance(mug),
                Entry::new(
                    Value::Int(1),
                    basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                    at,
                ),
            )
            .expect("and now the log has proved the version it was computed at");
        assert_eq!(store.answers().len(), 1);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn one_call_proves_both_derived_structures_and_names_the_band_that_failed() {
        let dir = scratch("verify-both");
        let mut store = Store::create(&dir, &header()).expect("a store");
        let mug = store.create(product());
        store.write(mug, sku(), Value::text("MUG-1"));
        store.commit().expect("one product");
        let at = store.version();
        store
            .note_answer(
                available(),
                Held::instance(mug),
                Entry::new(
                    Value::Int(1),
                    basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                    at,
                ),
            )
            .expect("acknowledged");
        store
            .verify()
            .expect("indexes and answers alike agree with the state");
        // Reach past the store's own write path so the log is right and the cache is wrong — the only way to
        // make change tracking fail on purpose, which is what UAR062 exists to catch.
        let mut broken = store.state().clone();
        Host::write(&mut broken, mug, sku(), Value::text("MUG-3"));
        store.committed = broken;
        let failure = match store.verify() {
            Err(failure) => failure,
            Ok(()) => panic!("an answer whose basis moved must not verify"),
        };
        assert_eq!(failure.code(), crate::diagnostic::code::DEP_ANSWER_STALE);
        assert!(
            matches!(failure, Integrity::Reactive(_)),
            "a dependency code is reported as a dependency failure and not as a memory one"
        );
        assert!(
            !failure.is_caller_fault(),
            "the caller cannot repair this build's change tracking"
        );
        assert!(
            !store.answers().holds(available(), Held::instance(mug)),
            "verifying refused the answer out of the region as well as out loud"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_store_answers_a_derived_read_through_the_host_contract() {
        // The engine never names this file, so what it can get from a store is only what `Host` can say: served,
        // stale, absent — and a boolean for an answer it offers up.
        let dir = scratch("host-answers");
        let mut store = Store::create(&dir, &header()).expect("a store");
        let mug = store.create(product());
        store.write(mug, sku(), Value::text("MUG-1"));
        store.commit().expect("one product");
        let held = Held::instance(mug);
        assert_eq!(
            Host::answer(&mut store, available(), held),
            Cached::Absent,
            "nothing has been evaluated here yet"
        );
        assert!(
            Host::note_answer(
                &mut store,
                available(),
                held,
                Value::Int(1),
                basis_on(mug, sku(), Some(Value::text("MUG-1"))),
            ),
            "an answer computed inside an activation is computed at an acknowledged version by construction"
        );
        let version = store.version();
        assert_eq!(
            Host::answer(&mut store, available(), held),
            Cached::Served {
                value: Value::Int(1),
                at: version
            },
            "and the served answer says which version it was true at"
        );
        store.write(mug, sku(), Value::text("MUG-2"));
        store.commit().expect("the basis moves");
        assert_eq!(
            Host::answer(&mut store, available(), held),
            Cached::Stale,
            "the store refuses its own answer without the engine asking it to"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn nothing_derived_survives_an_open() {
        let dir = scratch("reopen-answers");
        let mut store = Store::create(&dir, &header()).expect("a store");
        let mug = store.create(product());
        store.write(mug, sku(), Value::text("MUG-1"));
        store.commit().expect("one product");
        let at = store.version();
        store
            .note_answer(
                available(),
                Held::instance(mug),
                Entry::new(
                    Value::Int(1),
                    basis_on(mug, sku(), Some(Value::text("MUG-1"))),
                    at,
                ),
            )
            .expect("acknowledged");
        let bytes = store.journal_bytes();
        assert_eq!(store.answers().len(), 1);
        drop(store);
        let mut back = Store::open(&dir, &header()).expect("the state comes back");
        assert!(
            back.answers().is_empty(),
            "and the answers do not: nothing here was ever written, so there is nothing to read back"
        );
        assert_eq!(
            back.journal_bytes(),
            bytes,
            "holding an answer took no byte in the log"
        );
        assert!(back.verify().is_ok(), "and an empty region verifies");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_committed_key_is_answered_from_the_log_and_a_staged_one_is_not() {
        let dir = scratch("key-ledger");
        let mut store = Store::create(&dir, &header()).expect("a store");
        let mug = store.create(product());
        store.write(mug, sku(), Value::text("MUG-1"));
        store.commit().expect("one product");
        assert!(
            store.keys().is_empty(),
            "nothing has been a command yet, and an empty ledger is the honest answer"
        );
        let key = Record::executed(
            b"R-7",
            purchase(),
            vec![(sku(), Value::text("MUG-1")), (quantity(), Value::Int(2))],
            vec![(total(), Value::decimal(2500, 2))],
        );
        store.note_executed(key.clone());
        assert_eq!(
            store.staged().first(),
            Some(&key),
            "the key leads the frame it was written into"
        );
        assert!(
            store.proven(b"R-7").expect("the log is readable").is_none(),
            "a key that was only staged has answered nothing"
        );
        store.commit().expect("and now it is durable");
        assert_eq!(
            store.keys().len(),
            1,
            "the commit folded its own records in"
        );
        let proven = store
            .proven(b"R-7")
            .expect("the log is readable")
            .expect("the commit wrote the key");
        assert_eq!(proven.operation, purchase());
        assert_eq!(
            proven.outputs,
            vec![(total(), Value::decimal(2500, 2))],
            "the answer comes back as the log holds it, arguments included"
        );
        let bytes = store.journal_bytes();
        drop(store);
        let mut back = Store::open(&dir, &header()).expect("the state comes back");
        assert_eq!(
            back.keys().len(),
            1,
            "and the ledger with it — rebuilt from the log, which is the only place it was ever stored"
        );
        assert!(back.proven(b"R-7").expect("readable").is_some());
        assert_eq!(
            back.journal_bytes(),
            bytes,
            "asking a key took no byte, which is what makes a retry free"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_key_another_writer_committed_is_answered_from_the_file_and_not_from_wishful_memory() {
        // The stale-handle case, which is the one a key cache kept in a process would have got wrong: this
        // handle's ledger was built before the other commit, so it has to notice the log moved and read it.
        let (dir, mut mine) = opened("other-writer-key");
        let version = mine.version();
        let mut theirs = Store::open(&dir, &header()).expect("the same directory opens twice");
        theirs.note_executed(Record::executed(
            b"R-1",
            purchase(),
            Vec::new(),
            vec![(total(), Value::decimal(100, 2))],
        ));
        theirs.commit().expect("and one of them may write");
        assert!(
            mine.keys().is_empty(),
            "this handle has not read that commit into its ledger yet"
        );
        let proven = mine
            .proven(b"R-1")
            .expect("the log is readable")
            .expect("but the file held the answer, and said so");
        assert_eq!(proven.operation, purchase());
        assert_eq!(mine.keys().len(), 1, "and the ledger is the file's now");
        assert_eq!(
            mine.version(),
            version,
            "without this handle adopting the version it read: a key answer must not hide a stale writer, \
             which is what the isolation refusal is for"
        );
        fs::remove_dir_all(&dir).ok();
    }
}
