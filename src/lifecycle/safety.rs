//! The destructive half of this engine's job: what a store may lose, on whose authority, and what it must keep.
//!
//! # Why this file exists at all
//!
//! Most of UAR's safety guarantees are prohibitions — a write set that is refused, a budget that runs out, a
//! directory that is not this application's. Two of them are not prohibitions but *permissions*, and permissions
//! are the ones a runtime quietly grows. So this module states both, in code, rather than leaving them to be
//! inferred from whatever a command happened to need:
//!
//! | act | authority | confirmation |
//! |---|---|---|
//! | erase one instance | declared operation + capability + footprint | none — it is a business act, and `MEM.DROP` is bound three ways before it runs |
//! | remove a relationship | declared operation + capability | none, for the same reason |
//! | erase a store | [`erase`], reached by `uar erase --state <dir> --confirm <app>` | required, and the name must be the application the header states |
//! | destroy persisted history | not offered in this build | — |
//!
//! The third row is the only path in this build that deletes a store's files, and the fourth is deliberately
//! absent: the log is append-only, there is no truncation, compaction or `--purge`, and a caller who wants one has
//! to say so in a design rather than find it behind a flag. A runtime that can quietly shorten a history cannot
//! promise that a state digests the same way tomorrow.
//!
//! # Why `--confirm` is not a capability
//!
//! Capabilities are *internal* to an application: they are declared in a definition, minted as symbols, held by a
//! [`Caller`](crate::execution::Caller) and checked against an operation's declaration
//! ([`UAR012`](crate::diagnostic::code::EXEC_CAPABILITY_DENIED)). Erasing a store is external to every
//! application — it asks whether a *directory* should stop existing, which no operation declares and no holder of
//! a capability inside the application could answer. So the confirmation is a name typed by a person, compared
//! against the identity the header records, and nothing is invented called `cap:erase`. Anyone tempted to unify
//! the two should note what would be lost: a definition would then be able to authorize its own destruction, and
//! the compiler would be the only thing checking it.
//!
//! # Why retention sits here and not in the Memory Engine
//!
//! [`crate::memory::Snapshot::prune`] already knows how to delete a checkpoint file, and it is the right level for
//! that: a file is memory's. What memory has no business deciding is *how many* recovery points a store owes its
//! next process, because the answer depends on a policy about sessions and not on a format. [`retain`] is that
//! decision, and it is the only pruning authority in this build: [`shutdown`](super::shutdown::shutdown) closes a
//! session through it, and `uar memory --keep <n>` maintains a directory through it. Both therefore hold a store
//! to the same floor, and the floor is one number ([`KEEP_CHECKPOINTS`]) rather than one per
//! caller.
//!
//! Pruning a checkpoint is safe in a way erasing a log is not, and the difference is the whole subject of this
//! file: a checkpoint is *derived* in the durability sense — the journal plus replay always produces the same
//! state, which is why `tests/memory.rs` may delete one and expect the store to reopen.
//! So `retain` removes speed and never removes truth, while `erase` removes truth and is therefore the louder,
//! rarer call.

use std::fs;
use std::path::{Path, PathBuf};

use crate::definition::ir::app_path;
use crate::diagnostic::Loc;
use crate::identity::{AppVersion, SymbolId, fingerprint};
use crate::lifecycle::error::Failure;
use crate::memory::{Error, Journal, KEEP_CHECKPOINTS, Snapshot, Store};

/// What a person typed into `--confirm`, and what the directory answered.
///
/// Held apart from [`Erased`] because every failure here is a refusal to destroy, and a refusal has to name both
/// sides of the comparison it made: the store's own identity, and the identity the caller meant.
fn mismatch(dir: &Path, stated: SymbolId, confirm: &str) -> Failure {
    Failure::Store(Error::new(
        crate::memory::Kind::AppMismatch,
        Loc::field(["store", "erase"]),
        "erase",
        format!(
            "'{}' belongs to the application whose identity is {:#018x}; `--confirm {confirm}` means {:#018x}, \
             so this is not the store that name describes",
            dir.display(),
            stated,
            fingerprint(&app_path(confirm)),
        ),
    ))
}

/// A directory that offered no store to destroy.
fn absent(dir: &Path, detail: impl Into<String>) -> Failure {
    Failure::Store(Error::new(
        crate::memory::Kind::Unreadable,
        Loc::field(["store", "erase"]),
        "erase",
        format!(
            "'{}' holds no store to erase: {}",
            dir.display(),
            detail.into()
        ),
    ))
}

/// What one store cost to destroy, said before it went.
///
/// Every field is a fact about the file read while it still existed, because after the deletion there is nothing
/// left to describe and a report that said only `done` would leave a caller unable to tell which directory it had
/// emptied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Erased {
    /// The directory the store was removed from — still there, and still holding whatever else it held.
    pub dir: PathBuf,
    /// The application identity the header stated, which is the thing `--confirm` was compared against.
    pub app: SymbolId,
    /// The version the header recorded, meaning where the store was created. A carried store's later steps are in
    /// its log, and its log is what just went.
    pub version: AppVersion,
    /// Bytes of journal removed with it.
    pub journal_bytes: u64,
    /// How many checkpoints were removed alongside the log.
    pub checkpoints: usize,
}

impl Erased {
    /// The one line the command prints. Owned here so the second caller that destroys a store says the same thing.
    pub fn line(&self) -> String {
        format!(
            "erased     '{}' ({:#018x} at {}): {} byte(s) of journal, {} checkpoint(s)",
            self.dir.display(),
            self.app,
            self.version,
            self.journal_bytes,
            self.checkpoints
        )
    }
}

/// Destroy a store: its journal and its checkpoints, and nothing else in the directory.
///
/// Three promises, in this order:
///
/// * **The header is read before anything is deleted**, and its application identity must be the one
///   `confirm` names. A confirmation that does not match is a refusal — exit `1`, files untouched — and not a
///   warning, because the only mistake this path can make is the unrecoverable one.
/// * **A directory that will not say what it is gets refused rather than deleted.** The header read goes through
///   [`Journal::read_header`], so a torn first frame, a foreign magic number and a layout this build cannot read
///   all stop the call. That is deliberate even though the damaged store is probably worthless: erase-by-typo is
///   a worse accident than a person having to remove a directory themselves, and the build that *can* read a
///   future layout is the one that should be deciding about its bytes.
/// * **Only the store's own files go.** The journal named by [`Store::journal_path`] and the checkpoints named by
///   [`Snapshot::find`] are removed; anything else sharing the directory is left alone, including a `.part` file
///   from an interrupted checkpoint, which is not a checkpoint and is not this call's to judge.
pub fn erase(dir: &Path, confirm: &str) -> Result<Erased, Failure> {
    let journal = Store::journal_path(dir);
    if !journal.exists() {
        return Err(absent(
            dir,
            "there is no journal file to read a store's identity from",
        ));
    }
    let header = Journal::read_header(&journal)?;
    // The comparison is with the identity rather than a string, because the header stores a fingerprint and a
    // name would have to come from the definition this command deliberately does not require.
    if header.app != fingerprint(&app_path(confirm)) {
        return Err(mismatch(dir, header.app, confirm));
    }
    let journal_bytes = fs::metadata(&journal)
        .map(|meta| meta.len())
        .map_err(|error| io(dir, &error))?;
    let checkpoints = Snapshot::find(dir)?;
    // Log first: if the removal of the file that holds the facts fails, the checkpoints are still there to be
    // reported by `uar memory`, and the caller is left with a store rather than with half of one.
    fs::remove_file(&journal).map_err(|error| io(dir, &error))?;
    let removed = checkpoints.len();
    for path in checkpoints {
        fs::remove_file(&path).map_err(|error| io(dir, &error))?;
    }
    Ok(Erased {
        dir: dir.to_path_buf(),
        app: header.app,
        version: header.version,
        journal_bytes,
        checkpoints: removed,
    })
}

fn io(dir: &Path, error: &std::io::Error) -> Failure {
    Failure::Store(Error::io(
        crate::memory::Kind::Unwritable,
        Loc::field(["store", "erase"]),
        "erase",
        dir,
        error,
    ))
}

/// What pruning a directory's checkpoints produced.
///
/// The numbers are all post-operation except `asked`, which is kept so that a report can show the caller the
/// difference between what it requested and what this build allows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retained {
    /// The count the caller asked to keep.
    pub asked: usize,
    /// The floor this build enforces, which is what `asked` was raised to when it was below it.
    pub floor: usize,
    /// Checkpoints left in the directory afterwards.
    pub kept: usize,
    /// Files this call removed.
    pub removed: usize,
    /// The version of the newest checkpoint that can still be believed, and therefore the version the next open
    /// starts from. `None` when the directory holds none that parse — which costs replay and not truth.
    pub believed: Option<u64>,
    /// The version the log proved at the moment of pruning, and the digest of the state it produces. Both are
    /// read *before* anything is removed: a directory that does not replay is not pruned.
    pub version: u64,
    pub digest: u64,
    /// Bytes of journal, unchanged by this call — the log is never what retention touches.
    pub journal_bytes: u64,
}

impl Retained {
    /// Whether the ask was honoured as stated or raised to the floor.
    pub fn clamped(&self) -> bool {
        self.asked < self.floor
    }

    /// The one line a report prints, including the awkward case where the caller asked for less than this build
    /// allows: silence there would let a person believe they had a one-checkpoint store.
    ///
    /// Indented, unlike [`Erased::line`], because retention is never a report of its own — it is a line inside
    /// `uar memory`'s store report, whose detail lines all sit in the same column.
    pub fn line(&self) -> String {
        let mut line = format!(
            "  retention  kept {} checkpoint(s), removed {} (asked {}; floor {})",
            self.kept, self.removed, self.asked, self.floor,
        );
        match self.believed {
            Some(version) => line.push_str(&format!(", recovery starts from version {version}")),
            None => line.push_str(", no checkpoint survives: the next open replays the whole log"),
        }
        line
    }
}

/// Bring a store's checkpoints down to `keep`, and prove the directory still recovers afterwards.
///
/// This is the only pruning authority: [`shutdown`](super::shutdown::shutdown) reaches it, `uar memory --keep`
/// reaches it, and nothing else removes a checkpoint file. Two guarantees, both checked rather than intended:
///
/// * **A fallback survives.** `keep` is raised to [`KEEP_CHECKPOINTS`] before it is used, so a checkpoint is
///   always there to fall back to if the newest turns out to be the damaged one. A request that would remove the
///   last recovery point is therefore refused *as a request*: the ask is reported, raised to the floor, and the
///   newest files stay — which is exactly when `asked`, `kept` and `removed` disagree in a report. Since the
///   journal is append-only and never pruned here, "enough log to replay" is not something this function has to
///   preserve; it is something it is forbidden from touching.
/// * **The log is the thing being kept.** The store is audited *first*, so a directory whose frames cannot be
///   believed is refused before a file is removed, and the report carries the version and digest that audit
///   proved. Idempotency keys live in the log for the same reason they outlive any number of pruned frames: a
///   request the journal proves was answered stays answered, and
///   [`Store::proven`](crate::memory::Store::proven) is answered from it rather than from a checkpoint.
pub fn retain(store: &mut Store, keep: usize) -> Result<Retained, Failure> {
    // Owned, because the pruning below needs the handle mutably and a path outlives the borrow it came from.
    let dir = store.dir().to_path_buf();
    let expect = store.header().clone();
    // Read the file's own facts before changing the file. This is the guard, and it is the reason a failed retain
    // leaves a usable log: the removals below happen only to a directory that has just been replayed.
    let proved = Store::audit(&dir, &expect)?;
    let floor = KEEP_CHECKPOINTS;
    let removed = store.prune(keep)?;
    let kept = Snapshot::find(&dir)?.len();
    let believed = Snapshot::newest(&dir, &expect)?
        .checkpoint
        .map(|head| head.version);
    Ok(Retained {
        asked: keep,
        floor,
        kept,
        removed,
        believed,
        version: proved.version,
        digest: proved.digest()?,
        journal_bytes: proved.journal_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::execution::Host;
    use crate::memory::StoreHeader;
    use crate::value::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn shelf(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-safety-{}-{tag}-{nth}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// The application name a store's header is made from, and the identity `--confirm` has to reproduce.
    fn app(name: &str) -> SymbolId {
        fingerprint(&app_path(name))
    }

    fn product() -> SymbolId {
        fingerprint("shop.unit.product")
    }

    fn sku() -> SymbolId {
        fingerprint("shop.unit.product.prop.sku")
    }

    /// A store with `commits` transactions and a checkpoint after each one, which is the shape retention exists
    /// to bring back down.
    fn stocked(dir: &Path, name: &str, commits: usize) -> Store {
        let header = StoreHeader::of(
            app(name),
            AppVersion::parse("1.0.0").expect("a strict version"),
        );
        let mut store = Store::create(dir, &header).expect("a store can be initialized");
        for nth in 0..commits {
            let row = store.create(product());
            store.write(row, sku(), Value::text(format!("MUG-{nth}")));
            store.commit().expect("each row is one transaction");
            store.checkpoint().expect("and gets a recovery point");
        }
        store
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut listed: Vec<String> = fs::read_dir(dir)
            .expect("a directory that exists can be listed")
            .map(|entry| {
                entry
                    .expect("one readable entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        listed.sort();
        listed
    }

    #[test]
    fn a_store_is_erased_only_by_a_confirmation_naming_its_own_application() {
        let dir = shelf("erase");
        let store = stocked(&dir, "shop", 2);
        let header = store.header().clone();
        drop(store);
        let journal = Store::journal_path(&dir);
        assert!(journal.exists() && !names(&dir).is_empty());

        let erased = erase(&dir, "shop").expect("the right name destroys the store");
        assert_eq!(erased.app, header.app);
        assert_eq!(erased.version, header.version);
        assert!(erased.journal_bytes > 0);
        assert_eq!(
            erased.checkpoints, 2,
            "both recovery points went with the log"
        );
        assert!(!journal.exists(), "the journal is gone");
        assert!(
            !names(&dir).iter().any(|name| name.starts_with("snapshot-")),
            "{:?} — a store with no log has no use for its checkpoints",
            names(&dir)
        );
        let line = erased.line();
        assert!(line.starts_with("erased"), "{line}");
        assert!(line.contains("2 checkpoint(s)"), "{line}");

        // And the second call has nothing to destroy, which is a refusal rather than a success: an operation that
        // reports `done` twice reads as though it had been needed both times.
        let again = erase(&dir, "shop").expect_err("the store is already gone");
        assert_eq!(again.code(), crate::diagnostic::code::MEM_UNREADABLE);
        assert!(again.to_string().contains("no store to erase"), "{again}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_confirmation_naming_the_wrong_application_costs_the_store_nothing() {
        let dir = shelf("wrong-name");
        let store = stocked(&dir, "shop", 3);
        let header = store.header().clone();
        drop(store);
        let journal = Store::journal_path(&dir);
        let before = fs::read(&journal).expect("the log is readable");

        let error = erase(&dir, "crm").expect_err("crm does not own this directory");
        assert_eq!(error.code(), crate::diagnostic::code::MEM_APP_MISMATCH);
        let said = error.to_string();
        assert!(said.contains("crm"), "{said}");
        assert!(
            said.contains(&format!("{:#018x}", header.app)),
            "the refusal has to show what the store states, not only what was typed: {said}"
        );
        assert_eq!(
            fs::read(&journal).expect("still there"),
            before,
            "a refused erase left no byte different"
        );
        assert_eq!(names(&dir).len(), 4, "log plus three checkpoints");
        let untouched = Store::open(&dir, &header).expect("and it is still a store");
        assert_eq!(untouched.commits(), 3);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_directory_whose_header_cannot_be_read_is_refused_rather_than_deleted() {
        // The case the design refuses to be helpful about. Half of this log is garbage, and garbage is exactly what
        // a person might have in a directory they meant to destroy — so the call that cannot say whose store it is
        // may not delete it either.
        let dir = shelf("unreadable");
        let store = stocked(&dir, "shop", 1);
        drop(store);
        let journal = Store::journal_path(&dir);
        fs::write(&journal, b"not a journal at all").expect("the damage can be written");
        let listing = names(&dir);

        let error = erase(&dir, "shop").expect_err("an unreadable store is not an anonymous one");
        assert_eq!(error.code(), crate::diagnostic::code::MEM_UNREADABLE);
        assert_eq!(names(&dir), listing, "and nothing went");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn retention_keeps_a_fallback_and_reports_the_floor_it_applied() {
        let dir = shelf("retain");
        let mut store = stocked(&dir, "shop", 5);
        let digest = store.digest().expect("the state digests");
        assert_eq!(Snapshot::find(&dir).expect("listed").len(), 5);

        let kept = retain(&mut store, 2).expect("a store that replays can be pruned");
        assert_eq!(kept.asked, 2);
        assert_eq!(kept.floor, KEEP_CHECKPOINTS);
        assert!(!kept.clamped(), "and this ask was honoured as stated");
        assert_eq!(kept.removed, 3);
        assert_eq!(kept.kept, 2);
        assert_eq!(
            kept.believed,
            Some(5),
            "the newest checkpoint is the one recovery keeps"
        );
        assert_eq!(kept.version, 5);
        assert_eq!(kept.digest, digest, "and the state it proves is unchanged");
        assert_eq!(
            kept.journal_bytes,
            store.journal_bytes(),
            "retention removed checkpoints and not one byte of log"
        );
        assert!(
            kept.line().contains("kept 2 checkpoint(s)"),
            "{}",
            kept.line()
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_ask_below_the_floor_is_raised_and_the_last_fallback_survives() {
        // "refuses to remove the last fallback", implemented as a floor rather than a failure: the caller asked for
        // something this build will not do, so the report states both numbers instead of pretending the ask won.
        let dir = shelf("floor");
        let mut store = stocked(&dir, "shop", 3);

        let kept = retain(&mut store, 0).expect("an impossible ask is answered at the floor");
        assert!(
            kept.clamped(),
            "the ask was raised, and the report says which ask"
        );
        assert_eq!(kept.asked, 0);
        assert_eq!(kept.floor, KEEP_CHECKPOINTS);
        assert_eq!(
            kept.kept, KEEP_CHECKPOINTS,
            "so two survived, which is the whole of the guarantee"
        );
        assert_eq!(
            kept.removed, 1,
            "the floor is why one went rather than three"
        );
        assert_eq!(
            kept.believed,
            Some(3),
            "and the newest is never the one that goes"
        );

        // Already at the floor, any ask is a no-op: there is no request that reaches the fallback.
        let again = retain(&mut store, 0).expect("asking again changes nothing");
        assert_eq!(again.removed, 0);
        assert_eq!(again.kept, KEEP_CHECKPOINTS);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_pruned_directory_still_opens_to_the_state_the_log_proves() {
        // The claim retention rests on: checkpoints are a short cut. Take the short cut away and the same state
        // must still be there, or a maintenance command has become a data-loss event.
        let dir = shelf("reopen");
        let mut store = stocked(&dir, "shop", 4);
        let digest = store.digest().expect("the state digests");
        retain(&mut store, KEEP_CHECKPOINTS).expect("pruning runs");
        drop(store);

        let reopened = Store::open(
            &dir,
            &StoreHeader::of(
                app("shop"),
                AppVersion::parse("1.0.0").expect("a strict version"),
            ),
        )
        .expect("a pruned store is still a store");
        assert_eq!(reopened.commits(), 4);
        assert_eq!(
            reopened.digest().expect("the state digests"),
            digest,
            "the same state, reached by replaying more of the log"
        );
        fs::remove_dir_all(&dir).ok();
    }
}
