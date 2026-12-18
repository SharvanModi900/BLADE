//! The append-only log: what a commit costs, and what a crash leaves behind.
//!
//! # The shape of the file
//!
//! A journal is one file of frames, written in one direction:
//!
//! ```text
//! "UAMJ" | frame(header) | frame(commit) | frame(commit) | …
//! frame  = len:u32 | body:len | crc32(body):u32
//! body   = kind:u8 | …
//! ```
//!
//! Three things follow from that layout, and each is here on purpose.
//!
//! * **A frame is a whole transaction.** Records are grouped by commit rather than streamed, so recovery
//!   either has an entire transaction or has none of it. A log of loose records cannot say that: a crash
//!   between "create the order" and "link the line item" would be indistinguishable from an application
//!   that legitimately created an order and stopped.
//! * **The length comes before the bytes it describes**, so a reader that runs out of file knows at once
//!   that the tail is unfinished. That single property is what makes crash recovery decidable rather than
//!   heuristic: a torn tail is a frame whose length was believed and whose bytes never arrived.
//! * **A frame is checked twice.** CRC-32 covers the frame as written, proving the bytes are the bytes that
//!   were flushed. A 64-bit digest covers the record region, proving the frame still holds what it counted
//!   when the digest was written. They catch different accidents — an interrupted write, and a log that
//!   was spliced or edited in a way that left each frame's own checksum intact.
//!
//! # What recovery decides, and what it refuses to guess at
//!
//! Scanning stops at the first frame that cannot be proved good. What happens next depends on *how* it
//! failed, and the distinction is the design:
//!
//! | the log says | recovery does | why |
//! |---|---|---|
//! | a frame ends past the file, or the file stops mid-header | drop the tail, truncate, report the event | nothing after an unfinished frame was ever acknowledged, so this is a crash and not a loss |
//! | a whole frame whose checksum does not match | refuse, [`Kind::RecordCorrupt`] | a whole frame may have been acknowledged; guessing which facts it carried is silent data loss |
//! | a whole frame whose digest lies about its records | refuse, [`Kind::DigestMismatch`] | the bytes arrived and then changed, so the file was edited rather than interrupted |
//! | a version that does not increase | refuse, [`Kind::RecordCorrupt`] | commits are appended in order, so an earlier number later in the file means the log was spliced |
//! | an expectation that is not the version before it | refuse, [`Kind::RecordCorrupt`] | a commit states the version it read from; expecting its own or a later one is arithmetic, not a race, and only a *smaller* number can mean two writers believed one state |
//! | a frame larger than [`MAX_FRAME`] | refuse, [`Kind::RecordTooLarge`] | the length is not believed, so nothing is allocated to hold it and nothing is skipped past it |
//!
//! There is deliberately no *skip it and carry on* mode, which is worth stating because it is the option
//! everyone asks for when a real store refuses to open. Skipping assumes the damage is local, and the
//! reader has no way to know that: a replay that continues past an unreadable transaction yields a graph
//! that is missing a fact while reporting itself healthy. The honest answer names the byte offset that is
//! not believed and lets a person choose between restoring a snapshot and accepting the loss.
//!
//! # Durability, honestly
//!
//! [`Journal::commit`] writes a frame, flushes and `sync_all`s it before returning, so an `Ok` from this
//! module means the operating system has accepted the bytes. That is the expensive part of a commit and
//! this milestone neither hides it nor batches it away. Group commit — several callers paying for one
//! flush — belongs to the Transaction Engine, which is the layer that knows whether two commits may share
//! one. Also deferred, each for a stated reason rather by oversight: the commit number is the journal's own
//! ordinal because nothing rewrites the log yet (a checkpoint shrinks replay by *starting* from a snapshot,
//! not by discarding earlier frames), and no rotation, because replay is bounded by
//! [`snapshot`](crate::memory::snapshot).
//!
//! # What the expectation field is for
//!
//! Every commit frame carries the version its writer believed was current ([`Frame::expects`]), which turns
//! the log into a record of *decisions* rather than only of results. Two consequences, both wanted:
//!
//! * A second writer cannot slip in unnoticed. Its frame has to claim an expectation the sequence contradicts,
//!   so either the log refuses it at the next audit ([`transaction::history`](crate::transaction::isolation::history))
//!   or the writer is refused before a byte is appended, which is what
//!   [`Transaction::commit`](crate::transaction::Transaction::commit) does by probing first
//!   ([`Journal::read`]).
//! * Nothing here is a lock. The journal still cannot prevent a second process from opening the file — it can
//!   only refuse to be lied to afterwards, which is the difference milestone 5 chose deliberately: a lock that
//!   outlives its owner turns a crash into a store nobody can open until a person deletes a file.
//!
//! # Which version a log is at
//!
//! The header states where a store was *created*, and a store's schema version may since have moved
//! ([`Record::Upgraded`]). So the version a log is at is a replayed fact, and
//! `scan` folds it while it is already walking the frames: the last step's destination, or the header's own
//! version when the log carries none. Every question about which version a directory holds goes through
//! [`effective`](Journal::effective) — a check made against the header alone would refuse a store it had just
//! migrated. Nothing in this module writes the header again: that is the window a migration must not have.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::diagnostic::{Key, Loc};
use crate::identity::AppVersion;
use crate::memory::codec::{Reader, Writer, crc32, fingerprint};
use crate::memory::error::{Error, Kind};
use crate::memory::record::Record;
use crate::memory::store::StoreHeader;

/// Identifies this file as a journal rather than a snapshot or a compiled image.
const MAGIC: u32 = 0x5541_4d4a; // "UAMJ"
/// The magic is not inside a frame: it is what tells a reader to start parsing frames at all.
const MAGIC_WIDTH: usize = 4;
/// Bytes of a commit body ahead of the records: kind, version, expectation, count, digest.
const COMMIT_HEAD: usize = 1 + 8 + 8 + 4 + 8;

const KIND_HEADER: u8 = 1;
const KIND_COMMIT: u8 = 2;

/// The largest transaction body the log will accept, in bytes.
///
/// This bounds a *transaction*, not a field: [`MAX_BLOB`](crate::memory::codec::MAX_BLOB) keeps one legal
/// value comfortably inside it, so a single field is always journalable on its own and a batch still has
/// room. Oversized commits are refused before a byte is written, which is the only way the constant means
/// anything — a log that accepted an oversized frame would have made a caller's mistake into a store it can
/// no longer read.
///
/// A key record ([`Record::Executed`]) is charged against the same ceiling as
/// anything else the frame holds, and is small: the caller's text, one identity and two short lists. So claiming
/// a key costs a transaction the space rather than a second file, which is the reason idempotency lives here
/// rather than beside the log.
pub const MAX_FRAME: usize = 4 * 1024 * 1024;

/// One committed transaction, as the log holds it.
#[derive(Clone, PartialEq, Debug)]
pub struct Frame {
    /// The store version this commit produced. Strictly increasing down the file.
    pub version: u64,
    /// The version the writer of this frame read from, and therefore believed was current when it decided
    /// these records. For a log written by one coordinated writer this is exactly `version - 1`; a frame where
    /// it is not is two transactions that reasoned from one state, which
    /// [`transaction`](crate::transaction) reports as a spliced log.
    pub expects: u64,
    /// The records, in the order the store staged them. Replay folds them in this order and no other.
    pub records: Vec<Record>,
}

/// What reading a journal back produced.
#[derive(Clone, PartialEq, Debug)]
pub struct Replay {
    /// Every commit that was proved good, oldest first.
    pub frames: Vec<Frame>,
    /// The version of the last good commit, or `0` when the log committed nothing.
    pub version: u64,
    /// How many bytes of the file are believed intact, header included.
    pub good_bytes: u64,
    /// Why the tail was dropped. `None` means the log ended where a commit ended.
    pub torn: Option<String>,
    /// The schema steps this log records, oldest first, as [`Record::Upgraded`] carried them. A migration that
    /// happened in one transaction is one entry; a store never migrated has none.
    pub upgrades: Vec<(AppVersion, AppVersion)>,
}

impl Replay {
    /// How many transactions were recovered.
    pub fn commits(&self) -> usize {
        self.frames.len()
    }

    /// How many records were recovered across every transaction.
    pub fn records(&self) -> usize {
        self.frames.iter().map(|frame| frame.records.len()).sum()
    }

    /// Every record in order, which is what a caller that only wants the state needs.
    pub fn all(&self) -> impl Iterator<Item = &Record> {
        self.frames.iter().flat_map(|frame| frame.records.iter())
    }

    /// Which version the state reached, starting from the one its header says it was created at. Folded rather
    /// than stored, so this answer cannot disagree with the frames it came from.
    pub fn reached(&self, created: AppVersion) -> AppVersion {
        self.upgrades.last().map(|(_, to)| *to).unwrap_or(created)
    }
}

/// What the process has acknowledged about one journal file: where it ends, and which version that is.
///
/// No file handle is held between commits. That is deliberate rather than incidental: the log is a *file*,
/// this is its acknowledged state, and keeping a handle would make [`Journal`] un-clonable — which the
/// [`Host`](crate::execution::Host) contract needs, because an activation is permitted to hand its store to
/// the engine and get it back. One open per commit costs a system call next to a sync that costs a disk seek,
/// and it removes the whole class of accident where a handle is positioned somewhere other than the end.
#[derive(Clone, Debug)]
pub struct Journal {
    path: PathBuf,
    header: StoreHeader,
    /// Which version the state is at, which the header no longer says: `header.version` is where it was created
    /// and this is where the log's steps carried it. [`effective`](Journal::effective) combines the two.
    reached: AppVersion,
    version: u64,
    commits: usize,
    bytes: u64,
}

impl Journal {
    /// Create a journal for a store that does not exist yet.
    ///
    /// Refuses when the file is already there. Discarding a log may be a decision a caller wants to make,
    /// but not one this function may make for them: the difference between *initialize* and *destroy* has
    /// to be visible in the call that asks for it.
    pub fn create(path: &Path, header: &StoreHeader) -> Result<Journal, Error> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| io(Kind::Unwritable, path, &error))?;
        }
        let mut out = Writer::new();
        out.u32(MAGIC);
        out.raw(&framed(&header_frame(header)));
        init(path, out.bytes())?;
        Ok(Journal {
            path: path.to_path_buf(),
            header: header.clone(),
            reached: header.version,
            version: 0,
            commits: 0,
            bytes: out.len() as u64,
        })
    }

    /// Open an existing journal and bring back the transactions it holds.
    ///
    /// `expect` is what the caller believes this store belongs to. A mismatch is a refusal rather than a
    /// warning: identities minted by another fingerprinting scheme cannot be translated, since every symbol
    /// in the log would mean something else, and the graph that came back would look plausible.
    ///
    /// A torn tail is repaired here by truncation, which is the only write this method performs.
    pub fn attach(path: &Path, expect: &StoreHeader) -> Result<(Journal, Replay), Error> {
        let bytes = fs::read(path).map_err(|error| io(Kind::Unreadable, path, &error))?;
        let scanned = scan(path, &bytes)?;
        scanned.header.as_of(scanned.reached).check(expect)?;
        if scanned.torn.is_some() {
            // The tail was never acknowledged, so the choice is between keeping bytes that cannot be read and
            // removing them. Keeping them would make the next open report the same accident again.
            let file = fs::OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(|error| io(Kind::Unwritable, path, &error))?;
            file.set_len(scanned.good_bytes)
                .map_err(|error| io(Kind::Unwritable, path, &error))?;
            file.sync_all()
                .map_err(|error| io(Kind::Unwritable, path, &error))?;
        }
        let replay = Replay {
            frames: scanned.frames,
            version: scanned.version,
            good_bytes: scanned.good_bytes,
            torn: scanned.torn,
            upgrades: scanned.upgrades,
        };
        let journal = Journal {
            path: path.to_path_buf(),
            header: scanned.header,
            reached: scanned.reached,
            version: replay.version,
            commits: replay.commits(),
            bytes: replay.good_bytes,
        };
        Ok((journal, replay))
    }

    /// Read only what a journal's header claims about where it came from, without replaying it. `uar memory`
    /// asks this before it decides whether the log is even this application's.
    ///
    /// The version this returns is the *created* one. A store that has been migrated is at another version,
    /// which only [`effective`](Journal::effective) can say, because reaching it needs the frames.
    pub fn read_header(path: &Path) -> Result<StoreHeader, Error> {
        let bytes = fs::read(path).map_err(|error| io(Kind::Unreadable, path, &error))?;
        Ok(scan(path, &bytes)?.header)
    }

    /// Write one committed transaction and push it to the device.
    ///
    /// The commit number is the journal's own: a log cannot acknowledge two transactions as the same moment,
    /// and letting a caller supply one would make the ordering promise something the store has to remember
    /// rather than something the file enforces. Returns the frame's size, so a report can say what a commit
    /// cost without reading the file again.
    ///
    /// The transaction is recorded as believing the version the journal currently holds, which is the ordinary
    /// case for a caller that has just read this state. A caller that read from somewhere else — a handle, a
    /// process, an hour ago — says so with [`Journal::commit_as`], and is refused if it was wrong.
    pub fn commit(&mut self, records: &[Record]) -> Result<usize, Error> {
        let expects = self.version;
        self.commit_as(expects, records)
    }

    /// Write one committed transaction, stating the version its writer read from.
    ///
    /// `expects` is not the commit number and cannot choose one: the version produced is still this journal's
    /// own `version + 1`. What the expectation does is make the frame testable afterwards. A coordinator
    /// ([`Transaction::commit`](crate::transaction::Transaction::commit)) probes the file first and refuses
    /// before appending, so a mismatch here means the caller lied rather than that a race was lost; the
    /// assertion is for the difference, and the durable evidence is the frame itself.
    pub fn commit_as(&mut self, expects: u64, records: &[Record]) -> Result<usize, Error> {
        if records.is_empty() {
            return Err(Error::new(
                Kind::RecordCorrupt,
                self.at(0),
                "journal",
                "a transaction with no records would still take a version, so the log would claim a commit \
                 that changed nothing",
            ));
        }
        debug_assert!(
            expects <= self.version,
            "a transaction expected version {expects} from a journal holding {}, so it reasoned from a state \
             this log never had",
            self.version
        );
        let mut payload = Writer::new();
        for record in records {
            record
                .encode(&mut payload, "journal")
                .map_err(|mut error| {
                    error.at = self.at(0);
                    error
                })?;
        }
        let version = self.version + 1;
        let mut body = Writer::new();
        body.u8(KIND_COMMIT);
        body.u64(version);
        body.u64(expects);
        let Ok(count) = u32::try_from(records.len()) else {
            return Err(self.too_large(payload.len()));
        };
        body.u32(count);
        body.u64(fingerprint(payload.bytes()));
        // The reader treats everything from here on as records, and a report quotes byte offsets into the
        // frame, so the head has to stay the size the decoder assumes. Adding a field is a format change,
        // which is why the milestone that needed an expectation also bumped `STORE_FORMAT`.
        debug_assert_eq!(body.len(), COMMIT_HEAD);
        body.raw(payload.bytes());
        if body.len() > MAX_FRAME {
            return Err(self.too_large(body.len()));
        }
        let frame = framed(body.bytes());
        append(&self.path, &frame)?;
        self.version = version;
        self.commits += 1;
        self.bytes += frame.len() as u64;
        // A step that reached the file has moved the state's version, and this handle adopts it. The header is
        // deliberately left alone: rewriting it is the half-migrated window a log exists to avoid, and a later
        // open re-folds the same step from the same frame.
        if let Some((_, to)) = records.iter().filter_map(upgrades_of).next_back() {
            self.reached = to;
        }
        Ok(frame.len())
    }

    /// Read a journal back without touching it.
    ///
    /// [`Journal::attach`] truncates a torn tail, which is correct for the process that intends to write and
    /// wrong for one that is only asking. A probe needs the acknowledged version and nothing else, and must not
    /// be able to destroy the bytes it was curious about.
    pub fn read(path: &Path, expect: &StoreHeader) -> Result<Replay, Error> {
        let bytes = fs::read(path).map_err(|error| io(Kind::Unreadable, path, &error))?;
        let scanned = scan(path, &bytes)?;
        scanned.header.as_of(scanned.reached).check(expect)?;
        Ok(Replay {
            frames: scanned.frames,
            version: scanned.version,
            good_bytes: scanned.good_bytes,
            torn: scanned.torn,
            upgrades: scanned.upgrades,
        })
    }

    /// Which version a directory's log is at, as the header it carries plus the steps it records.
    ///
    /// This is what a caller comparing a store against a definition needs, because
    /// [`check`](StoreHeader::check) refuses on the version and the version a store holds is now a replayed fact.
    /// A log that cannot be scanned says why rather than answering from a guess.
    ///
    /// An already-open [`Journal`] answers the same question with [`reached`](Journal::reached), which is the
    /// fold this one repeats and no second opinion about.
    pub fn effective(path: &Path) -> Result<StoreHeader, Error> {
        let bytes = fs::read(path).map_err(|error| io(Kind::Unreadable, path, &error))?;
        let scanned = scan(path, &bytes)?;
        Ok(scanned.header.as_of(scanned.reached))
    }

    /// Where this journal lives, for a report that has to name the file it checked.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The header the log was opened with: what it claims about the application it belongs to.
    ///
    /// `version` here is where the store was *created*. For the version it is at, ask
    /// [`effective`](Journal::effective).
    pub fn header(&self) -> &StoreHeader {
        &self.header
    }

    /// Which version the state reached: the header's, or the last step the log recorded.
    ///
    /// Combine it with [`header`](Journal::header) through [`StoreHeader::as_of`] for a whole header; the two
    /// routes — this handle and [`effective`](Journal::effective) on a path — fold the same frames and must agree.
    pub fn reached(&self) -> AppVersion {
        self.reached
    }

    /// The version the log has acknowledged. The next commit is numbered after it, never at or before.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Transactions on disk, not counting the header.
    pub fn commits(&self) -> usize {
        self.commits
    }

    /// Bytes the file holds. A refused frame is refused before it is written, so this is always the file's
    /// real length *as this handle last saw it* — which is the question [`moved`](Journal::moved) asks about.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Whether the file has stopped being the bytes this handle left it at.
    ///
    /// One metadata call, and the answer that decides whether a caller has to read anything: a journal is only
    /// ever written by appending, so a file still this long is a file nobody else committed into. A *shorter*
    /// file counts as moved too — somebody restored an older log or truncated one — and a caller asking about a
    /// fact the log may no longer hold must not be answered from memory.
    ///
    /// Read-only, for the reason [`Journal::read`] states: asking whether the log moved must not be able to
    /// repair it.
    pub fn moved(&self) -> Result<bool, Error> {
        let standing = fs::metadata(&self.path)
            .map_err(|error| io(Kind::Unreadable, &self.path, &error))?
            .len();
        Ok(standing != self.bytes)
    }

    /// Locate a failure at the position in this file where the next frame would have begun.
    fn at(&self, offset: usize) -> Loc {
        Loc::key(vec![
            Key::name("journal"),
            Key::Index(self.bytes as usize + offset),
        ])
    }

    fn too_large(&self, got: usize) -> Error {
        Error::new(
            Kind::RecordTooLarge,
            self.at(0),
            "journal",
            format!("{got} bytes will not fit one {MAX_FRAME} byte transaction frame"),
        )
    }
}

/// A commit body's leading byte, then the header's own bytes. A header is a frame like any other, so damage
/// to it is reported the way damage to a transaction is.
fn header_frame(header: &StoreHeader) -> Vec<u8> {
    let mut body = Writer::new();
    body.u8(KIND_HEADER);
    body.raw(&header.encode());
    body.take()
}

/// `len | body | crc`, ready to append.
fn framed(body: &[u8]) -> Vec<u8> {
    let mut out = Writer::new();
    out.u32(
        u32::try_from(body.len())
            .expect("a frame body is bounded by MAX_FRAME, which is far below u32::MAX"),
    );
    out.raw(body);
    out.u32(crc32(body));
    out.take()
}

/// Write a journal's first bytes, refusing to touch a file that is already there.
fn init(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| io(Kind::Unwritable, path, &error))?;
    file.write_all(bytes)
        .map_err(|error| io(Kind::Unwritable, path, &error))?;
    file.flush()
        .map_err(|error| io(Kind::Unwritable, path, &error))?;
    file.sync_all()
        .map_err(|error| io(Kind::Unwritable, path, &error))?;
    Ok(())
}

/// Write a frame at the end of the log and make the operating system own it. Every commit pays this; nothing
/// batches it yet.
///
/// `append` is the whole positioning argument: opening in append mode makes "the end of the file" the
/// operating system's job rather than something this module has to remember a cursor for. That is the
/// difference between a journal that cannot write over a committed frame and a journal that has to be
/// careful about where its handle happens to be.
fn append(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|error| io(Kind::Unwritable, path, &error))?;
    file.write_all(bytes)
        .map_err(|error| io(Kind::Unwritable, path, &error))?;
    file.flush()
        .map_err(|error| io(Kind::Unwritable, path, &error))?;
    file.sync_all()
        .map_err(|error| io(Kind::Unwritable, path, &error))?;
    Ok(())
}

fn io(kind: Kind, path: &Path, error: &std::io::Error) -> Error {
    Error::io(kind, Loc::Whole, "journal", path, error)
}

/// What a log turned out to hold.
struct Scanned {
    header: StoreHeader,
    frames: Vec<Frame>,
    version: u64,
    good_bytes: u64,
    torn: Option<String>,
    /// Which version the frames carried the state to: the header's, followed by every step in the log.
    reached: AppVersion,
    upgrades: Vec<(AppVersion, AppVersion)>,
}

/// The step one record states, if it states one.
///
/// One function rather than an inline filter because both the fold at open and the adoption at commit need the
/// same answer, and two spellings of *which version did this record move* is how a store ends up at one version
/// in its handle and another in its replay.
fn upgrades_of(record: &Record) -> Option<(AppVersion, AppVersion)> {
    match record {
        Record::Upgraded { from, to } => Some((*from, *to)),
        _ => None,
    }
}

/// Walk the file, believing a frame only as far as it proves itself.
///
/// `path` appears in every refusal, because a person recovering a store needs the name and the byte offset
/// far more than they need the internal reason.
fn scan(path: &Path, bytes: &[u8]) -> Result<Scanned, Error> {
    let mut head = Reader::new(bytes);
    if head.u32() != Some(MAGIC) {
        return Err(Error::new(
            Kind::Unreadable,
            Loc::field(["journal"]),
            "journal",
            format!(
                "{} is not a journal: it does not begin with its magic",
                path.display()
            ),
        ));
    }
    let mut at = MAGIC_WIDTH;
    let mut header: Option<StoreHeader> = None;
    let mut frames: Vec<Frame> = Vec::new();
    let mut version: u64 = 0;
    loop {
        let rest = &bytes[at..];
        if rest.is_empty() {
            // The file ended exactly where a commit ended: an ordinary, clean tail.
            return stop(path, at, header, frames, version, None);
        }
        let Some(len) = frame_len(rest) else {
            // A frame needs its length, its body and its checksum. Anything shorter is the end of a write
            // that was interrupted, and is reported as the tail rather than as damage.
            return stop(path, at, header, frames, version, Some(rest.len()));
        };
        if len == 0 {
            return stop(path, at, header, frames, version, Some(rest.len()));
        }
        if len > MAX_FRAME {
            return Err(Error::new(
                Kind::RecordTooLarge,
                at_loc(at),
                "journal",
                format!(
                    "a frame at byte {at} of {} claims {len} bytes, past the {MAX_FRAME} byte limit",
                    path.display()
                ),
            ));
        }
        if rest.len() < 4 + len + 4 {
            return stop(path, at, header, frames, version, Some(rest.len()));
        }
        let body = &rest[4..4 + len];
        let promised =
            u32::from_le_bytes([rest[4 + len], rest[5 + len], rest[6 + len], rest[7 + len]]);
        if promised != crc32(body) {
            return Err(Error::new(
                Kind::RecordCorrupt,
                at_loc(at),
                "journal",
                format!(
                    "the {len} byte frame at byte {at} of {} fails its checksum, so it is not skipped",
                    path.display()
                ),
            ));
        }
        match body[0] {
            KIND_HEADER if header.is_none() => {
                header = Some(StoreHeader::decode(&body[1..]).ok_or_else(|| {
                    corrupt(path, at, "the store header is not one this build can read")
                })?);
            }
            KIND_HEADER => {
                return Err(corrupt(
                    path,
                    at,
                    "a second store header appears mid-log, so frames were spliced in",
                ));
            }
            KIND_COMMIT => {
                let frame = commit(path, at, body, version)?;
                version = frame.version;
                frames.push(frame);
            }
            other => {
                return Err(corrupt(
                    path,
                    at,
                    format!("a frame carries unknown kind {other}"),
                ));
            }
        }
        at += 4 + len + 4;
    }
}

/// A frame's claimed length, or `None` when the file has run out before saying one.
fn frame_len(rest: &[u8]) -> Option<usize> {
    let raw = Reader::new(rest).u32()?;
    usize::try_from(raw).ok()
}

fn at_loc(at: usize) -> Loc {
    Loc::key(vec![Key::name("journal"), Key::Index(at)])
}

/// Close the scan. `leftover` is the size of the tail that could not be believed, or `None` when there was
/// nothing left to believe about.
fn stop(
    path: &Path,
    at: usize,
    header: Option<StoreHeader>,
    frames: Vec<Frame>,
    version: u64,
    leftover: Option<usize>,
) -> Result<Scanned, Error> {
    let header = header.ok_or_else(|| {
        corrupt(
            path,
            0,
            "the log ends before a store header, so nothing about it can be trusted",
        )
    })?;
    // The version is folded here and not at the callers because this is the only place that has the header and
    // every believed frame together, and a fact derived from the whole log must not be re-derived twice.
    let upgrades: Vec<(AppVersion, AppVersion)> = frames
        .iter()
        .flat_map(|frame| frame.records.iter())
        .filter_map(upgrades_of)
        .collect();
    let reached = upgrades.last().map(|(_, to)| *to).unwrap_or(header.version);
    Ok(Scanned {
        header,
        frames,
        version,
        good_bytes: at as u64,
        upgrades,
        reached,
        torn: leftover.map(|bytes| {
            format!(
                "{bytes} byte(s) at byte {at} are the remains of a transaction that never finished"
            )
        }),
    })
}

/// Decode one commit body, holding the frame to its own promises before believing any record in it.
fn commit(path: &Path, at: usize, body: &[u8], seen: u64) -> Result<Frame, Error> {
    let mut src = Reader::new(body);
    // The kind byte, already matched by the caller. Consuming it here keeps every offset below relative to
    // the frame as it was written, which is what a byte offset in a report has to mean.
    let _kind = src.u8();
    let version = src
        .u64()
        .ok_or_else(|| corrupt(path, at, "a commit carries no version"))?;
    let expects = src
        .u64()
        .ok_or_else(|| corrupt(path, at, "a commit carries no expectation"))?;
    let count = src
        .u32()
        .ok_or_else(|| corrupt(path, at, "a commit carries no record count"))?;
    let digest = src
        .u64()
        .ok_or_else(|| corrupt(path, at, "a commit carries no digest"))?;
    if fingerprint(src.remaining_bytes()) != digest {
        return Err(Error::new(
            Kind::DigestMismatch,
            at_loc(at),
            "journal",
            format!(
                "the transaction at byte {at} of {} carries a digest its records do not match",
                path.display()
            ),
        ));
    }
    if version <= seen {
        return Err(corrupt(
            path,
            at,
            format!("version {version} follows committed version {seen}"),
        ));
    }
    // The expectation is arithmetic before it is a race: a transaction cannot have read from the state it is
    // about to produce, or from one after it. A *smaller* number than `seen` is the interesting case, and this
    // module does not judge it — it is a decision about a write set, which the transaction engine reports with
    // its own code after reading the whole sequence.
    if expects >= version {
        return Err(corrupt(
            path,
            at,
            format!(
                "the transaction producing version {version} claims it read from {expects}, which is that \
                 version or later"
            ),
        ));
    }
    let mut records: Vec<Record> = Vec::new();
    while !src.is_empty() {
        let record = Record::decode(&mut src).ok_or_else(|| {
            corrupt(
                path,
                at,
                format!(
                    "the record after {} is not one this build knows",
                    records.len()
                ),
            )
        })?;
        records.push(record);
    }
    if records.len() != usize::try_from(count).unwrap_or(usize::MAX) {
        return Err(corrupt(
            path,
            at,
            format!(
                "the transaction promised {count} records and holds {}",
                records.len()
            ),
        ));
    }
    Ok(Frame {
        version,
        expects,
        records,
    })
}

fn corrupt(path: &Path, at: usize, detail: impl Into<String>) -> Error {
    Error::new(
        Kind::RecordCorrupt,
        at_loc(at),
        "journal",
        format!("{} of {}", detail.into(), path.display()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::code;
    use crate::identity::{AppVersion, ObjId, SymbolId, fingerprint};
    use crate::memory::Scope;
    use crate::value::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// Each test gets its own directory under the system temp root. Borrowing a crate for a directory name
    /// is not worth a dependency, and a collision between two test threads would be a worse trade.
    fn scratch(tag: &str) -> PathBuf {
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-journal-{}-{tag}-{nth}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a scratch directory can be made");
        dir
    }

    fn sym(text: &str) -> SymbolId {
        fingerprint(text)
    }

    fn header() -> StoreHeader {
        StoreHeader::of(
            sym("shop.app"),
            AppVersion::parse("1.0.0").expect("a strict version"),
        )
    }

    fn obj(seq: u64) -> ObjId {
        ObjId::new(sym("shop.unit.product"), seq)
    }

    fn cell(seq: u64) -> Scope {
        Scope::Instance {
            obj: obj(seq),
            field: sym("shop.unit.product.name"),
        }
    }

    /// Open a fresh journal whose file sits at `dir/state.journal`.
    fn create(tag: &str) -> (PathBuf, Journal) {
        let dir = scratch(tag);
        let journal = Journal::create(&path(&dir), &header()).expect("a new journal can be made");
        (dir, journal)
    }

    fn path(dir: &Path) -> PathBuf {
        dir.join("state.journal")
    }

    fn opens(file: &Path) -> Vec<Record> {
        let (_, replay) = Journal::attach(file, &header()).expect("the log opens");
        replay.all().cloned().collect()
    }

    #[test]
    fn a_committed_log_comes_back_as_the_state_that_was_made() {
        let (dir, mut journal) = create("round");
        journal
            .commit(&[Record::create(obj(7))])
            .expect("the first commit");
        journal
            .commit(&[Record::create(obj(8)), Record::erase(obj(7))])
            .expect("the second commit");
        assert_eq!(journal.version(), 2);
        assert_eq!(journal.commits(), 2);
        drop(journal);

        let (_, replay) = Journal::attach(&path(&dir), &header()).expect("the log opens");
        assert_eq!(replay.commits(), 2);
        assert_eq!(replay.records(), 3);
        assert_eq!(replay.version, 2);
        assert_eq!(replay.torn, None, "a clean log says nothing about a tail");
        assert_eq!(
            replay.frames[1].records,
            vec![Record::create(obj(8)), Record::erase(obj(7))],
            "records keep the order they were staged in, which is what makes replay a fold"
        );
        assert_eq!(
            opens(&path(&dir)),
            vec![
                Record::create(obj(7)),
                Record::create(obj(8)),
                Record::erase(obj(7))
            ],
            "and the whole log reads back as one ordered sequence of facts"
        );
        fs::remove_dir_all(&dir).expect("scratch cleanup");
    }

    #[test]
    fn a_frame_reports_what_it_cost_and_the_file_agrees() {
        let (dir, mut journal) = create("size");
        let before = journal.bytes();
        let written = journal
            .commit(&[Record::create(obj(1)), Record::set(cell(1), Value::Int(9))])
            .expect("a small commit");
        assert_eq!(
            usize::try_from(journal.bytes() - before).ok(),
            Some(written)
        );
        assert_eq!(
            fs::metadata(path(&dir)).expect("the log is there").len(),
            journal.bytes(),
            "the journal's own count is the file's length, so a report needs no second read"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_torn_tail_is_dropped_and_everything_before_it_is_kept() {
        let (dir, mut journal) = create("torn");
        journal
            .commit(&[Record::create(obj(1)), Record::create(obj(2))])
            .expect("one full commit");
        journal
            .commit(&[Record::create(obj(3))])
            .expect("two full commits");
        let good = journal.bytes();
        drop(journal);

        // The exact shape a crash leaves: a length that arrived, and then nothing else did.
        let file = path(&dir);
        fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .and_then(|mut handle| handle.write_all(&[9, 0, 0, 0, 2, 3, 0]))
            .expect("a half frame can be appended");
        assert!(fs::metadata(&file).expect("the log is there").len() > good);

        let (mut reopened, replay) = Journal::attach(&file, &header()).expect("the log opens");
        assert_eq!(replay.commits(), 2, "both acknowledged commits survive");
        assert_eq!(replay.version, 2);
        let why = replay.torn.expect("the accident is reported as an event");
        assert!(why.contains("never finished"), "{why}");
        assert_eq!(replay.good_bytes, good);
        assert_eq!(
            fs::metadata(&file).expect("the log is there").len(),
            reopened.bytes(),
            "recovery truncates the file it repaired, so the next open sees the same log"
        );
        // And the log is usable afterwards, which is the whole point of repairing rather than refusing.
        reopened
            .commit(&[Record::create(obj(4))])
            .expect("a commit after recovery");
        drop(reopened);
        let (_, again) = Journal::attach(&file, &header()).expect("the repaired log opens");
        assert_eq!(again.commits(), 3);
        assert_eq!(again.version, 3);
        assert_eq!(again.torn, None, "the repair was real rather than cosmetic");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_whole_frame_with_a_bad_checksum_is_refused_rather_than_skipped() {
        let (dir, mut journal) = create("crc");
        journal
            .commit(&[Record::create(obj(1))])
            .expect("first commit");
        let start = usize::try_from(journal.bytes()).expect("a small log");
        journal
            .commit(&[Record::create(obj(2))])
            .expect("second commit");
        drop(journal);

        let file = path(&dir);
        let mut raw = fs::read(&file).expect("the log can be read");
        // Damage one byte of the last frame's body and leave the checksum alone: the frame is whole and
        // disbelieved, which is the case recovery must never treat as a tail.
        raw[start + 5] ^= 0xff;
        fs::write(&file, raw).expect("the damage can be written");

        let error = Journal::attach(&file, &header())
            .expect_err("a whole frame that fails its checksum is damage, not a crash");
        assert_eq!(error.kind, Kind::RecordCorrupt);
        assert_eq!(error.kind.code(), code::MEM_RECORD_CORRUPT);
        assert!(error.detail.contains("checksum"), "{error}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_frame_that_lies_about_its_records_is_reported_as_a_digest_mismatch() {
        let (dir, mut journal) = create("digest");
        let start = usize::try_from(journal.bytes()).expect("a header-sized log");
        journal
            .commit(&[Record::create(obj(1)), Record::create(obj(2))])
            .expect("one commit to rewrite honestly-badly");
        drop(journal);

        // Change a record's tag, then repair the checksum so the frame looks whole. What is left for the
        // digest to catch is exactly what a checksum cannot: bytes that arrived and then changed.
        let file = path(&dir);
        let mut raw = fs::read(&file).expect("the log can be read");
        let frame = &mut raw[start..];
        let len = usize::try_from(u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]))
            .expect("a sane length");
        frame[4 + COMMIT_HEAD] ^= 0x01;
        let crc = crc32(&frame[4..4 + len]).to_le_bytes();
        frame[4 + len..8 + len].copy_from_slice(&crc);
        fs::write(&file, raw).expect("the spliced frame can be written");

        let error = Journal::attach(&file, &header())
            .expect_err("a frame must hold the records it promised");
        assert_eq!(error.kind, Kind::DigestMismatch);
        assert_eq!(error.kind.code(), code::MEM_DIGEST_MISMATCH);
        assert!(error.detail.contains("digest"), "{error}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_spliced_log_that_runs_backwards_is_damage_and_not_a_rewind() {
        let (dir, mut journal) = create("order");
        journal
            .commit(&[Record::create(obj(1))])
            .expect("first commit");
        let start = usize::try_from(journal.bytes()).expect("a small log");
        journal
            .commit(&[Record::create(obj(2)), Record::create(obj(3))])
            .expect("second commit");
        drop(journal);

        // Renumber the second frame as version 1 and fix its checksum: only the ordering promise breaks,
        // which is what a splice that lost a frame looks like.
        let file = path(&dir);
        let mut raw = fs::read(&file).expect("the log can be read");
        let frame = &mut raw[start..];
        let len = usize::try_from(u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]))
            .expect("a sane length");
        frame[5..13].copy_from_slice(&1u64.to_le_bytes());
        let crc = crc32(&frame[4..4 + len]).to_le_bytes();
        frame[4 + len..8 + len].copy_from_slice(&crc);
        fs::write(&file, raw).expect("the reordered frame can be written");

        let error = Journal::attach(&file, &header()).expect_err("commits are appended in order");
        assert_eq!(error.kind, Kind::RecordCorrupt);
        assert!(error.detail.contains("version"), "{}", error.detail);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_transaction_larger_than_a_frame_never_reaches_the_file() {
        let (dir, mut journal) = create("large");
        let file = path(&dir);
        let before = fs::metadata(&file).expect("the header is written").len();
        let big = Value::text("x".repeat(crate::memory::codec::MAX_BLOB).as_str());
        let records: Vec<Record> = (0..8)
            .map(|nth| {
                Record::set(
                    Scope::Instance {
                        obj: obj(nth + 1),
                        field: sym("shop.unit.product.notes"),
                    },
                    big.clone(),
                )
            })
            .collect();
        let error = journal
            .commit(&records)
            .expect_err("eight megabytes is not one transaction");
        assert_eq!(error.kind, Kind::RecordTooLarge);
        assert_eq!(error.kind.code(), code::MEM_RECORD_TOO_LARGE);
        assert_eq!(journal.bytes(), before);
        assert_eq!(journal.version(), 0, "a refused commit is not counted");
        assert_eq!(
            fs::metadata(&file).expect("the log is there").len(),
            before,
            "and nothing of it reached the file, so the log is still readable"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn one_legal_field_always_fits_one_frame() {
        // The two limits have to agree with each other, or the smaller one is unreachable and the larger one
        // is a lie. A single value at the format's ceiling must be commitable.
        let (dir, mut journal) = create("fits");
        let big = Value::text("y".repeat(crate::memory::codec::MAX_BLOB).as_str());
        let record = Record::set(
            Scope::Instance {
                obj: obj(1),
                field: sym("shop.unit.product.notes"),
            },
            big,
        );
        journal
            .commit(std::slice::from_ref(&record))
            .expect("one legal field fits one frame");
        let file = path(&dir);
        drop(journal);
        assert_eq!(opens(&file), vec![record]);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_frame_claiming_more_than_the_limit_is_refused_without_being_read() {
        let (dir, journal) = create("greedy");
        let file = path(&dir);
        drop(journal);
        // A damaged length prefix must not become an allocation request. The bytes it claims need not exist.
        let mut raw = fs::read(&file).expect("the header is there");
        raw.extend_from_slice(&u32::MAX.to_le_bytes());
        fs::write(&file, raw).expect("the claim can be written");
        let error = Journal::attach(&file, &header()).expect_err("the claim is not believed");
        assert_eq!(error.kind, Kind::RecordTooLarge);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_empty_transaction_is_refused_because_it_would_commit_nothing() {
        let (dir, mut journal) = create("empty");
        let error = journal
            .commit(&[])
            .expect_err("a version must name a change, not a pause");
        assert_eq!(error.kind, Kind::RecordCorrupt);
        assert_eq!(journal.version(), 0);
        assert!(
            !error.kind.is_caller_fault(),
            "UAR036 is the log's own story"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn absence_cannot_be_carried_by_a_frame_either() {
        let (dir, mut journal) = create("missing");
        let before = journal.bytes();
        let smuggled = Record::set(cell(1), Value::List(vec![Value::Missing].into()));
        let error = journal
            .commit(&[smuggled])
            .expect_err("the record grammar refuses before the log sees it");
        assert_eq!(error.kind, Kind::ValueUnencodable);
        assert_eq!(journal.bytes(), before, "and nothing reached the file");
        assert_eq!(journal.version(), 0);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_log_that_is_not_a_journal_says_so_before_it_is_replayed() {
        let dir = scratch("notalog");
        let foreign = dir.join("other.journal");
        fs::write(&foreign, b"SQLite format 3").expect("another system's file can be placed here");
        let error = Journal::read_header(&foreign).expect_err("that is not our log");
        assert_eq!(error.kind, Kind::Unreadable);
        assert!(error.to_string().contains("magic"), "{error}");

        // Magic with nothing after it: not a torn transaction, but a log that never said who it belongs to.
        let bare = dir.join("bare.journal");
        fs::write(&bare, MAGIC.to_le_bytes()).expect("a headerless log can be placed here");
        let error = Journal::attach(&bare, &header()).expect_err("there is no header to believe");
        assert_eq!(error.kind, Kind::RecordCorrupt);

        let empty = dir.join("empty.journal");
        fs::write(&empty, []).expect("an empty file can be placed here");
        let error = Journal::attach(&empty, &header()).expect_err("an empty file is not a store");
        assert_eq!(error.kind, Kind::Unreadable);

        let gone = dir.join("absent.journal");
        let error = Journal::read_header(&gone).expect_err("a missing path is not a store either");
        assert_eq!(error.kind, Kind::Unreadable);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_stores_header_is_matched_on_open_and_every_mismatch_names_itself() {
        let dir = scratch("match");
        let file = path(&dir);
        let written = header();
        Journal::create(&file, &written).expect("a journal for shop");

        let cases = [
            (
                StoreHeader {
                    app: sym("crm.app"),
                    ..written.clone()
                },
                Kind::AppMismatch,
            ),
            (
                StoreHeader {
                    format: written.format + 1,
                    ..written.clone()
                },
                Kind::FormatUnsupported,
            ),
            (
                StoreHeader {
                    version: AppVersion::parse("2.0.0").expect("a strict version"),
                    ..written.clone()
                },
                Kind::VersionMismatch,
            ),
            (
                StoreHeader {
                    identity_scheme: written.identity_scheme + 1,
                    ..written.clone()
                },
                Kind::SchemeMismatch,
            ),
        ];
        for (claim, expected) in cases {
            let error = Journal::attach(&file, &claim)
                .expect_err("state cannot be opened as something it is not");
            assert_eq!(
                error.kind, expected,
                "{claim:?} was accepted as {written:?}"
            );
        }
        Journal::attach(&file, &written).expect("the store it is opens");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn creating_over_an_existing_log_is_a_refusal_not_an_overwrite() {
        let (dir, journal) = create("clobber");
        let file = path(&dir);
        let kept = journal.bytes();
        drop(journal);
        let error = Journal::create(&file, &header()).expect_err("the log holds a shop's history");
        assert_eq!(error.kind, Kind::Unwritable);
        assert_eq!(
            fs::metadata(&file).expect("the log is there").len(),
            kept,
            "and it is untouched"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_step_moves_the_version_the_log_is_at_without_rewriting_the_header() {
        // The whole claim of the design in one test: a migration is appended, so the file never passes through a
        // state where its header and its records disagree. Checked byte-for-byte, because *nothing* before the new
        // frame may move — a header rewrite would be the smallest case of a much larger broken promise.
        let (dir, mut journal) = create("upgrade");
        let created = header();
        let file = path(&dir);
        journal
            .commit(&[Record::create(obj(1))])
            .expect("an ordinary commit");
        assert_eq!(
            journal.reached(),
            created.version,
            "a log with no step is at the version it was created at"
        );
        let before = fs::read(&file).expect("the log can be read");
        let to = AppVersion::parse("1.1.0").expect("a strict version");
        journal
            .commit(&[
                Record::unset(cell(1)),
                Record::set(cell(1), Value::Int(4)),
                Record::upgraded(created.version, to),
            ])
            .expect("a migration rides one transaction, cells and step together");
        let after = fs::read(&file).expect("the log can be read");
        assert_eq!(
            &after[..before.len()],
            &before[..],
            "a migration appends, and a byte changed in the frames already written"
        );
        assert_eq!(journal.reached(), to);
        assert_eq!(
            journal.header().as_of(journal.reached()).version,
            to,
            "and the handle composes to what a reopen folds from the file"
        );
        assert_eq!(
            journal.header().version,
            created.version,
            "the handle still reports where the store came from"
        );
        drop(journal);

        // A reopen folds the same answer from the same frames, which is the only reason the header may stay put.
        let (again, replay) = Journal::attach(
            &file,
            &StoreHeader {
                version: to,
                ..created.clone()
            },
        )
        .expect("a migrated store opens as the version it reached");
        assert_eq!(
            again.reached(),
            to,
            "the reopened handle folds the step too"
        );
        assert_eq!(again.header().version, created.version);
        assert_eq!(replay.upgrades, vec![(created.version, to)]);
        assert_eq!(replay.reached(created.version), to);
        assert_eq!(
            replay.reached(to),
            to,
            "a step at the end is the answer, once"
        );
        assert_eq!(
            Journal::read_header(&file)
                .expect("the header still reads")
                .version,
            created.version,
            "what the file claims about its origin is unchanged"
        );
        assert_eq!(
            Journal::effective(&file).expect("the log says").version,
            to,
            "and what it is at is the header plus the steps"
        );
        // Every identity in the log survived the step, because the step moved no cell by itself.
        assert_eq!(
            replay.all().cloned().collect::<Vec<_>>(),
            vec![
                Record::create(obj(1)),
                Record::unset(cell(1)),
                Record::set(cell(1), Value::Int(4)),
                Record::upgraded(created.version, to),
            ]
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_migrated_store_refuses_the_definition_that_created_it() {
        // The refusal this design gives for free. After the step, a build still believing 1.0.0 cannot open the
        // store: the version a store holds is now the replayed one, so an old definition is stopped at the header
        // check rather than allowed to write cells the migration moved.
        let (dir, mut journal) = create("stale");
        let created = header();
        let to = AppVersion::parse("1.1.0").expect("a strict version");
        journal
            .commit(&[Record::upgraded(created.version, to)])
            .expect("a step is a record like any other");
        drop(journal);
        let error = Journal::attach(&path(&dir), &created)
            .expect_err("1.0.0 is no longer the version this store is at");
        assert_eq!(error.kind, Kind::VersionMismatch);
        // And it still opens as the application it belongs to: only the version moved.
        Journal::attach(
            &path(&dir),
            &StoreHeader {
                version: to,
                ..created.clone()
            },
        )
        .expect("the migrated store is readable");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn several_steps_leave_the_last_one_standing() {
        // A chain of migrations is the ordinary case after two releases, and the answer must be the destination
        // rather than the first step or the count of them.
        let (dir, mut journal) = create("chain");
        let at = |text: &str| AppVersion::parse(text).expect("a strict version");
        journal
            .commit(&[Record::upgraded(at("1.0.0"), at("1.1.0"))])
            .expect("the first step");
        journal
            .commit(&[Record::upgraded(at("1.1.0"), at("2.0.0"))])
            .expect("the second step");
        assert_eq!(journal.reached(), at("2.0.0"));
        assert_eq!(
            journal.header().as_of(journal.reached()).version,
            at("2.0.0"),
            "and not the sum of the steps"
        );
        drop(journal);
        let (_, replay) = Journal::attach(
            &path(&dir),
            &StoreHeader {
                version: at("2.0.0"),
                ..header()
            },
        )
        .expect("the chain opens at its end");
        assert_eq!(
            replay.upgrades,
            vec![(at("1.0.0"), at("1.1.0")), (at("1.1.0"), at("2.0.0"))],
            "a report can still name every step the store came through"
        );
        assert_eq!(replay.reached(at("1.0.0")), at("2.0.0"));
        fs::remove_dir_all(&dir).ok();
    }
}
