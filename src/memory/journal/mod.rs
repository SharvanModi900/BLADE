//! The write-ahead log: an append-only sequence of transaction frames.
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
//! | a frame ends past the file, or the file stops mid-header | drop the tail, truncate, report the event — or, for a handle that only reads, report it and leave the bytes alone | nothing after an unfinished frame was ever acknowledged, so this is a crash and not a loss |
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
//! * Nothing in this file is a lock. The journal format carries no claim, and a process that opens `state.uamj`
//!   directly is stopped by nothing here. Preventing the ordinary accident lives one level up:
//!   [`Store`](super::Store) holds the directory's claim ([`Lock`](super::Lock)), so a second process is refused
//!   before it reaches a byte of this log. What milestone 5 chose deliberately stays this module's own job —
//!   refusing to be lied to *afterwards* — because that is the only thing that catches the writers a claim
//!   cannot see.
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
use std::path::{Path, PathBuf};

use crate::diagnostic::{Key, Loc};
use crate::identity::AppVersion;
use crate::memory::codec::{Writer, fingerprint};
use crate::memory::error::{Error, Kind};
use crate::memory::record::Record;
use crate::memory::store::StoreHeader;

mod format;
#[cfg(test)]
mod tests;

use format::{append, framed, header_frame, init, io, scan, upgrades_of};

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
    /// Whether this handle is standing in front of a torn tail it did not remove. Only an
    /// [`observe`](Journal::observe) opening can hold one, and it is what makes that handle refuse to append
    /// rather than burying bytes it was never entitled to decide over.
    torn_left: bool,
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
            torn_left: false,
        })
    }

    /// Open an existing journal and bring back the transactions it holds, repairing a torn tail.
    ///
    /// `expect` is what the caller believes this store belongs to. A mismatch is a refusal rather than a
    /// warning: identities minted by another fingerprinting scheme cannot be translated, since every symbol
    /// in the log would mean something else, and the graph that came back would look plausible.
    ///
    /// A torn tail is repaired here by truncation, which is the only write this method performs — and so this
    /// is the opening for the process that intends to write. Whoever only means to look uses
    /// [`observe`](Journal::observe), which reads the same log and leaves the same tail standing.
    pub fn attach(path: &Path, expect: &StoreHeader) -> Result<(Journal, Replay), Error> {
        Self::open_at(path, expect, true)
    }

    /// Open an existing journal and bring back the transactions it holds, writing nothing.
    ///
    /// The acknowledged version, the believed frames and the torn tail are all reported exactly as
    /// [`attach`](Journal::attach) reports them. The difference is that a tail is left where it lies: it is
    /// bytes nobody acknowledged, and the process that finds them while only asking has no more right to
    /// destroy them than the process that was curious about a header has. The handle that comes back therefore
    /// also refuses to [`commit`](Journal::commit) — appending past a tail it was not allowed to settle would
    /// turn a recoverable accident into a log nobody can replay.
    pub fn observe(path: &Path, expect: &StoreHeader) -> Result<(Journal, Replay), Error> {
        Self::open_at(path, expect, false)
    }

    fn open_at(
        path: &Path,
        expect: &StoreHeader,
        repair: bool,
    ) -> Result<(Journal, Replay), Error> {
        let bytes = fs::read(path).map_err(|error| io(Kind::Unreadable, path, &error))?;
        let scanned = scan(path, &bytes)?;
        scanned.header.as_of(scanned.reached).check(expect)?;
        if repair && scanned.torn.is_some() {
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
            torn_left: !repair && replay.torn.is_some(),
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
        if self.torn_left {
            // Appending here would write a frame *past* bytes the log cannot show it reached, and the next open
            // would refuse the whole file. A handle that was not allowed to repair a tail is not allowed to
            // build on one either: the repair belongs to the opening that took the store for writing.
            return Err(Error::new(
                Kind::Unwritable,
                self.at(0),
                "journal",
                "this handle read a log whose unfinished tail it left in place, so it may not append to it — \
                 open the store for writing, which is the opening that may repair it",
            ));
        }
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
