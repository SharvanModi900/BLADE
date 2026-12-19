//! The journal's on-disk frame format: writing frames and reading a whole log back.
//!
//! [`Journal`](super::Journal) is the acknowledged state of a file; this child is the byte-level contract
//! that produces and consumes it. Writing is `header_frame`/`framed`/`init`/`append`; reading is `scan`,
//! which folds every frame that proves itself and stops at the first that cannot. The recovery rules the
//! module documentation states live here, in `scan`/`stop`/`commit`.

use std::fs;
use std::io::Write;
use std::path::Path;

use crate::diagnostic::{Key, Loc};
use crate::identity::AppVersion;
use crate::memory::codec::{Reader, Writer, crc32, fingerprint};
use crate::memory::error::{Error, Kind};
use crate::memory::record::Record;
use crate::memory::store::StoreHeader;

use super::{Frame, KIND_COMMIT, KIND_HEADER, MAGIC, MAGIC_WIDTH, MAX_FRAME};

/// A commit body's leading byte, then the header's own bytes. A header is a frame like any other, so damage
/// to it is reported the way damage to a transaction is.
pub(super) fn header_frame(header: &StoreHeader) -> Vec<u8> {
    let mut body = Writer::new();
    body.u8(KIND_HEADER);
    body.raw(&header.encode());
    body.take()
}

/// `len | body | crc`, ready to append.
pub(super) fn framed(body: &[u8]) -> Vec<u8> {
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
pub(super) fn init(path: &Path, bytes: &[u8]) -> Result<(), Error> {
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
pub(super) fn append(path: &Path, bytes: &[u8]) -> Result<(), Error> {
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

pub(super) fn io(kind: Kind, path: &Path, error: &std::io::Error) -> Error {
    Error::io(kind, Loc::Whole, "journal", path, error)
}

/// What a log turned out to hold.
pub(super) struct Scanned {
    pub(super) header: StoreHeader,
    pub(super) frames: Vec<Frame>,
    pub(super) version: u64,
    pub(super) good_bytes: u64,
    pub(super) torn: Option<String>,
    /// Which version the frames carried the state to: the header's, followed by every step in the log.
    pub(super) reached: AppVersion,
    pub(super) upgrades: Vec<(AppVersion, AppVersion)>,
}

/// The step one record states, if it states one.
///
/// One function rather than an inline filter because both the fold at open and the adoption at commit need the
/// same answer, and two spellings of *which version did this record move* is how a store ends up at one version
/// in its handle and another in its replay.
pub(super) fn upgrades_of(record: &Record) -> Option<(AppVersion, AppVersion)> {
    match record {
        Record::Upgraded { from, to } => Some((*from, *to)),
        _ => None,
    }
}

/// Walk the file, believing a frame only as far as it proves itself.
///
/// `path` appears in every refusal, because a person recovering a store needs the name and the byte offset
/// far more than they need the internal reason.
pub(super) fn scan(path: &Path, bytes: &[u8]) -> Result<Scanned, Error> {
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
