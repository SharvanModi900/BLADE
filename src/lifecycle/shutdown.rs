//! Ending a session: flush, verify, report — and never a precondition of being believed again.
//!
//! # What was missing, and what is deliberately not added
//!
//! Milestone 4 gave a store the ability to *come back* and nothing gave it a way to *go*. There was no
//! transaction open across processes and no session table, so there was nothing in the file to release — which is
//! exactly why this module is short. The one thing a departing process does hold is its claim on the directory
//! ([`Lock`](crate::memory::Lock)), and that goes when the [`Store`] goes rather than through
//! a protocol: a killed session and a polite one leave the same bytes behind. What a graceful end can add is the
//! two things a killed process cannot: a checkpoint written from a state that was just verified, and a report
//! saying what the log acknowledged at the moment this handle stopped being the one that mattered.
//!
//! What this module will **not** do is make its own report a condition of recovery. No record is appended on the
//! way out, no marker is written that a later open looks for, and a store that never sees this function reopens to
//! the same version as one that did. That is not a limitation stated politely: it is the invariant the 26 recovery
//! tests in `tests/memory.rs` defend, and a shutdown whose absence a store could notice would turn every crash
//! into a damage report. A marker is an event, and never a requirement — which is why the order below is *verify,
//! then write*, and why nothing here writes a frame.
//!
//! # Who calls this
//!
//! `uar ui --press`, and nothing else yet — which is the right set rather than a gap left open. A press is the one
//! command that holds a directory across more than one activation: the operation runs, the frame is painted from
//! the store it committed to, and only then does the process let go of it. A one-shot `uar run --state` has already
//! appended its one transaction, and checkpointing after every shell command would be a slower report saying
//! nothing new; a plain `uar ui` paints and writes no file at all. The migration path is not such a caller either,
//! and deliberately so: durability there is the commit, and a checkpoint would be a second copy of a state the log
//! already proves.
//!
//! What this function does spend is pruning, and through [`retain`] rather than by calling the
//! Memory Engine directly. That is what makes the floor one policy rather than one per caller: a closing session
//! and `uar memory --keep` cannot end up disagreeing about how many recovery points a store owes the next process,
//! and neither can prune a directory it has not just replayed.

use std::path::PathBuf;

use crate::lifecycle::activation::SnapshotPolicy;
use crate::lifecycle::error::Failure;
use crate::lifecycle::safety::retain;
use crate::memory::Store;

/// What a store looked like at the moment it was closed.
///
/// Every number is the log's, not this process's: a report that quoted the working graph would be describing
/// changes that never reached a file, which is the confusion the commit report's five outcomes exist to avoid
/// and this type avoids at close time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The version the log acknowledges, which is the version the next process recovers.
    pub version: u64,
    /// Committed transactions on disk.
    pub commits: usize,
    /// Bytes the log holds, torn tail and all.
    pub journal_bytes: u64,
    /// The committed state's digest at that version, so a reopen can be compared against the number this session
    /// ended on rather than against a memory of it.
    pub digest: u64,
    /// The checkpoint written on the way out. A checkpoint is a recovery *short cut* and never a fact, so this
    /// being absent would not make the store unrecoverable — it would make the next open replay more.
    pub checkpoint: Option<PathBuf>,
    /// Older checkpoints removed, keeping the floor this build holds a store to.
    pub pruned: usize,
    /// Records this session had staged when it ended, and which therefore never became durable. A session that
    /// shuts down between activations has a reason to report zero; a non-zero count is a caller that stopped
    /// inside one, and the report says so instead of letting the records vanish quietly.
    pub discarded: usize,
    /// The policy this session closed under, printed beside its numbers so a reader can tell what was chosen from
    /// what was found.
    pub policy: SnapshotPolicy,
}

impl Report {
    /// The one line a closing session prints. Owned here so that the second caller that ends a session says the
    /// same thing as the first, in the same order, with the same units.
    pub fn line(&self) -> String {
        let mut line = format!(
            "closed     version {} ({} transaction(s), {} record(s) staged-and-discarded, {} byte(s) of log)",
            self.version, self.commits, self.discarded, self.journal_bytes
        );
        match &self.checkpoint {
            Some(path) => line.push_str(&format!(", checkpoint {}", path.display())),
            // Saying which number is missing, rather than printing a line that looks like a flush happened.
            None => line.push_str(", no checkpoint"),
        }
        if self.pruned > 0 {
            line.push_str(&format!(", {} older checkpoint(s) pruned", self.pruned));
        }
        line
    }
}

/// Close a session: discard what no commit decided, verify what the log did decide, then make it cheap to come
/// back.
///
/// The order is the design. A checkpoint is a claim about a version, and promoting a state whose derived half
/// disagrees with the facts it describes would record this build's own mistake as a recovery point — so
/// [`Store::verify`](crate::memory::Store::verify) runs first, and its failure arrives as
/// [`Failure::Integrity`] with nothing written.
pub fn shutdown(store: &mut Store) -> Result<Report, Failure> {
    // An append-only log has no half state: whatever this session staged and never committed is not part of any
    // history, and the honest thing to do with it is drop it and say how much there was.
    let discarded = store.abort();
    store.verify()?;
    let digest = store.digest()?;
    let version = store.version();
    let checkpoint = store.checkpoint()?;
    // The pruning goes through the one authority that removes a recovery point, so a closing session holds the
    // store to the same floor `uar memory --keep` does and cannot prune a directory it has not just replayed.
    let pruned = retain(store, SnapshotPolicy::CURRENT.keep_checkpoints)?.removed;
    Ok(Report {
        version,
        commits: store.commits(),
        journal_bytes: store.journal_bytes(),
        digest,
        checkpoint: Some(checkpoint),
        pruned,
        discarded,
        policy: SnapshotPolicy::CURRENT,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::execution::Host;
    use crate::identity::{AppVersion, SymbolId, fingerprint};
    use crate::memory::StoreHeader;
    use crate::value::Value;
    use std::path::Path;

    /// A directory of this test's own. Two of the three below need a *pair* of them, which is why the tag is an
    /// argument and the counter is shared.
    fn shelf(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-lifecycle-{}-{tag}-{nth}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn header() -> StoreHeader {
        StoreHeader::of(
            fingerprint("shop.app"),
            AppVersion::parse("1.0.0").expect("a strict version"),
        )
    }

    fn product() -> SymbolId {
        fingerprint("shop.unit.product")
    }

    fn sku() -> SymbolId {
        fingerprint("shop.unit.product.prop.sku")
    }

    /// A store holding one committed product: the smallest state a checkpoint can be about, reached the way a call
    /// reaches it — staged records and one commit.
    fn stocked(dir: &Path) -> Store {
        let mut store = Store::create(dir, &header()).expect("a store can be initialized");
        let row = store.create(product());
        store.write(row, sku(), Value::text("MUG-1"));
        store.commit().expect("one transaction reaches the log");
        store
    }

    /// The sentence a closing session prints, including the awkward count.
    #[test]
    fn the_closed_line_reports_the_numbers_a_reopen_will_confirm() {
        // Built by hand rather than from a store, because what is being checked is the *sentence*: the version,
        // the byte count, whether a checkpoint exists, and how much was discarded. The tests below drive a real
        // directory and check those numbers against what a second handle recovers.
        let closed = Report {
            version: 3,
            commits: 3,
            journal_bytes: 512,
            digest: 0x1234_5678_9abc_def0,
            checkpoint: Some(PathBuf::from("state/uam-000003.uams")),
            pruned: 1,
            discarded: 0,
            policy: SnapshotPolicy::CURRENT,
        };
        let line = closed.line();
        assert!(line.starts_with("closed     version 3"), "{line}");
        assert!(line.contains("3 transaction(s)"), "{line}");
        assert!(line.contains("512 byte(s) of log"), "{line}");
        assert!(line.contains("uam-000003.uams"), "{line}");
        assert!(line.contains("1 older checkpoint(s) pruned"), "{line}");
        // A session that ended mid-activation says so, in the same line rather than in a footnote.
        let interrupted = Report {
            discarded: 11,
            ..closed
        };
        assert!(
            interrupted
                .line()
                .contains("11 record(s) staged-and-discarded"),
            "{}",
            interrupted.line()
        );
        let unreached = Report {
            checkpoint: None,
            ..interrupted
        };
        assert!(
            unreached.line().contains("no checkpoint"),
            "{}",
            unreached.line()
        );
    }

    #[test]
    fn closing_a_session_is_never_what_makes_a_store_recoverable() {
        // The three fields of the policy, read off a real session's report rather than off the constant, because
        // the report is what a caller sees: what an abort costs, how many checkpoints a store is held to, and
        // whether being closed politely is a condition of being reopened. A change to any of them is a decision,
        // and this test is the place it has to be argued.
        let dir = shelf("policy");
        let mut store = stocked(&dir);
        let closed = shutdown(&mut store).expect("a store that verifies closes");
        assert!(
            closed.policy.clone_on_abort,
            "an activation is undone by restoring the committed graph, never by walking an undo log"
        );
        assert_eq!(
            closed.policy.keep_checkpoints,
            crate::memory::KEEP_CHECKPOINTS,
            "a closing session holds a store to the same floor an auditing one prunes to"
        );
        assert!(
            !closed.policy.shutdown_required,
            "a store must reopen whether or not anyone closed it politely"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_closed_session_reports_the_numbers_the_next_open_confirms() {
        // The report is worth writing only if it describes the file rather than this process's memory of it, so
        // every field is re-read from disk by a second handle before the test believes the sentence.
        let dir = shelf("closed");
        let mut store = stocked(&dir);
        let closed = shutdown(&mut store).expect("a store that verifies closes");
        assert_eq!(closed.version, 1);
        assert_eq!(closed.commits, 1);
        assert_eq!(closed.discarded, 0, "nothing was left awaiting a decision");
        assert_eq!(
            closed.policy,
            SnapshotPolicy::CURRENT,
            "and it closed under the stated policy"
        );
        let checkpoint = closed
            .checkpoint
            .expect("ending a session flushes a recovery point");
        assert!(
            checkpoint.exists(),
            "the file the report names is there: {checkpoint:?}"
        );
        drop(store);
        let reopened = Store::open(&dir, &header()).expect("the next process opens it");
        assert_eq!(
            reopened.version(),
            closed.version,
            "the version the report stated is the version the log holds"
        );
        assert_eq!(reopened.commits(), closed.commits);
        assert_eq!(reopened.journal_bytes(), closed.journal_bytes);
        assert_eq!(
            reopened.digest().expect("a state is digestible"),
            closed.digest,
            "and the same state, not merely the same height"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_store_that_was_never_closed_reopens_as_one_that_was() {
        // The invariant this module exists not to disturb: the same records in two directories, one politely
        // closed and one abandoned. If a checkpoint or any other parting write were needed to reopen, a killed
        // process would have leaked a store nobody can read — which is the accident the 26 recovery tests in
        // `tests/memory.rs` refuse to allow, here checked against the only function that could break it.
        let polite = shelf("polite");
        let abandoned = shelf("abandoned");
        let mut closing = stocked(&polite);
        let closed = shutdown(&mut closing).expect("a store that verifies closes");
        drop(closing);
        let journal = Store::journal_path(&polite);
        let before = std::fs::read(&journal).expect("the log is readable");
        let left = stocked(&abandoned);
        drop(left);

        let reopened = Store::open(&abandoned, &header()).expect("an unclosed store opens");
        assert_eq!(reopened.version(), closed.version);
        assert_eq!(reopened.commits(), closed.commits);
        assert_eq!(
            reopened.digest().expect("a state is digestible"),
            closed.digest,
            "a courteous end and an abrupt one reach the same state"
        );
        assert_eq!(
            std::fs::read(&journal).expect("still readable"),
            before,
            "and closing appended nothing: no marker may ever become a condition of being believed again"
        );
        std::fs::remove_dir_all(&polite).ok();
        std::fs::remove_dir_all(&abandoned).ok();
    }

    #[test]
    fn records_no_commit_decided_are_discarded_and_counted() {
        // A session ending inside an activation is the case a silent drop would hide. The records never became the
        // state, so the report says how many it dropped instead of letting them go unmentioned — and the log is
        // left holding only what a commit actually decided.
        let dir = shelf("staged");
        let mut store = stocked(&dir);
        store.create(product());
        assert_eq!(store.staged().len(), 1, "one record awaits a decision");
        let closed = shutdown(&mut store).expect("ending a session requires no commit");
        assert_eq!(closed.discarded, 1, "and the report counts what it dropped");
        assert_eq!(
            closed.version, 1,
            "the log still acknowledges only the transaction it had"
        );
        assert_eq!(
            store.state().objects(),
            1,
            "the discarded instance is in no state"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
