//! Bringing a directory up: the recovery report and the routine that reads a checkpoint plus a log.
//!
//! [`Recovery`] is the public answer `uar memory` and the startup path report; [`recover`] and [`Opened`] are
//! internal because only [`Store::open`](super::Store::open) and [`Store::audit`](super::Store::audit) ask for
//! them, and both must agree about what recovery means.

use std::path::{Path, PathBuf};

use crate::memory::error::{Error, Kind};
use crate::memory::graph::Graph;
use crate::memory::journal::{Journal, Replay};
use crate::memory::snapshot::Snapshot;
use crate::memory::store::{Store, StoreHeader};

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
    /// A torn tail that was dropped and truncated, in the log's own words. On a read-only handle the tail is
    /// reported and left in place, and the words say so.
    pub torn: Option<String>,
}

impl Recovery {
    /// Whether the state came back from the log alone, with nothing to fall back on.
    pub fn replayed_from_the_beginning(&self) -> bool {
        self.checkpoint.is_none()
    }
}

/// What reading a store's directory produced. Internal because only [`Store::open`] and [`Store::audit`] can
/// ask for it, and both have to agree about what recovery means.
pub(super) struct Opened {
    pub(super) journal: Journal,
    pub(super) replay: Replay,
    pub(super) state: Graph,
    pub(super) recovery: Recovery,
}

/// Recover the state a directory committed.
///
/// Checkpoint first, then the log from that version on. Both halves are needed and neither is trusted alone:
/// a checkpoint older than the log is normal and costs a little replay, while a checkpoint *newer* than the log
/// is a directory whose two files came from different histories and cannot be reconciled by guessing.
///
/// `repair` says whether this recovery may write. It is true only for a handle that holds the store for writing,
/// because the repair of a torn tail is a truncation of the file: a reader says what it found and changes nothing.
pub(super) fn recover(dir: &Path, expect: &StoreHeader, repair: bool) -> Result<Opened, Error> {
    let (journal, replay) = if repair {
        Journal::attach(&Store::journal_path(dir), expect)?
    } else {
        Journal::observe(&Store::journal_path(dir), expect)?
    };
    let selection = Snapshot::newest(dir, expect)?;
    let mut recovery = Recovery {
        refused: selection.skipped.clone(),
        torn: match replay.torn.clone() {
            Some(torn) if repair => Some(torn),
            Some(torn) => Some(format!(
                "{torn}, and it is left in place because this handle only reads"
            )),
            None => None,
        },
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
                    crate::diagnostic::Loc::field(["store", "checkpoint"]),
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
            error.at = crate::diagnostic::Loc::key(vec![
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
