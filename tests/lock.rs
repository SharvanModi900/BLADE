//! Stage 2's locking contract, tested where it exists: between two processes.
//!
//! # Why a second process is started rather than a second handle taken
//!
//! A share mode binds *handles*, and [`Lock`]'s registry answers this process's own second claim before the
//! operating system ever sees it — deliberately, because [`Store`] is `Clone` and `uar memory` audits a directory
//! it is also reading. So the unit tests in `src/memory/lock.rs` prove the matrix by going around that registry,
//! but they cannot prove the promise a caller actually cares about: that the window already showing a dashboard
//! stops a script from committing into the same directory. That needs a stranger, and a stranger means a second
//! process.
//!
//! So these tests start this same test binary again with `--exact` naming
//! [`the_child_that_holds_or_probes_a_store`], which does the holding when the parent marks the run and passes
//! instantly when nobody does. A helper binary would add a second executable to a runtime whose entire argument is
//! that it is one, and a `sleep`-shaped window would make the suite depend on how fast the machine happens to be.
//! Signalling is done through files rather than a pipe so that the harness's own stdout capture cannot hide a
//! child's readiness, and so nobody has to drain a stream to keep a process moving.
//!
//! # What is pinned
//!
//! * **Exclusion across processes**, through [`Store::open`], through [`Lock::acquire`], and through the command
//!   line — the refusal a caller meets is [`UAR047`](uar::diagnostic::code::MEM_STORE_LOCKED), and it arrives
//!   before a byte of the journal is interpreted.
//! * **Normal shutdown releases**: a child that is told to leave, and then returns through its own `Drop`, hands
//!   the store to the next process.
//! * **Abnormal termination releases**, two ways: `Child::kill` (a termination that runs no code of ours at all)
//!   and `abort` (the child destroying itself from inside). Both must leave the store openable, which is only
//!   true because the claim is a handle the kernel owns. The claim file is still in the directory afterwards —
//!   that is the evidence that a file is not a claim.
//! * **A store holds its claim for its whole lifetime**, and not until the first of its clones drops.
//! * **Readers coexist where a writer does not**, on Windows, where a shared claim shares reading; elsewhere the
//!   fallback's weaker truth is asserted instead, in [`an_abandoned_claim_is_honest_about_what_it_cannot_know`].
//! * **The destructive and the carrying command obey the same claim**: `uar erase` is refused by a living holder
//!   and `uar run` is refused before a migration step is spent, both under
//!   [`UAR047`](uar::diagnostic::code::MEM_STORE_LOCKED) and both costing the directory no byte.
//! * **A claim this process never took is never removed by it.** The refused erase leaves the holder's file alone,
//!   which matters most on the fallback, where that file *is* the claim and unlinking it would admit a stranger
//!   beside a writer. The successful erase may clean up a file nobody holds — see
//!   [`a_claim_this_process_never_held_survives_every_refusal_that_came_to_it`].
//!
//! Every wait here is bounded and generous: bounded because a lock that never releases is exactly the bug this
//! stage could introduce, and a hanging test reports that as a hang rather than as a failure; generous because a
//! child process is started by an operating system that may be busy.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;
use uar::diagnostic::code;
use uar::memory::{Access, JOURNAL_FILE, Kind, LOCK_FILE, Lock, Store, StoreHeader};

/// What the child is told through its environment. Variables rather than arguments, because the child is reached
/// through the test harness's name filter, where an extra positional argument would read as a second filter.
const ENV_STORE: &str = "UAR_LOCK_STORE";
const ENV_SIGNALS: &str = "UAR_LOCK_SIGNALS";
const ENV_ROLE: &str = "UAR_LOCK_ROLE";
const ENV_ACCESS: &str = "UAR_LOCK_ACCESS";
const ENV_WAY: &str = "UAR_LOCK_WAY";

/// This file's child entry point, which is also its name so that `--exact` selects nothing else.
const CHILD: &str = "the_child_that_holds_or_probes_a_store";

/// How long a child is given to report that it is inside the store.
const STARTUP: Duration = Duration::from_secs(20);

/// How long the fallback is given to keep refusing a dead owner, which is a *negative* expectation and so can be
/// short: what is being proved is that nothing releases the claim by itself.
const PERSISTENT: Duration = Duration::from_secs(3);

// ---------------------------------------------------------------------------
// the parent's side
// ---------------------------------------------------------------------------

/// The shop, compiled once. `run` and `memory` refuse a directory whose header contradicts the definition they
/// were handed, so a header invented here would be refused for the wrong reason and the test would prove nothing.
static SHOP: LazyLock<(PathBuf, StoreHeader)> = LazyLock::new(|| {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shop.uar");
    let source = fs::read_to_string(&file).expect("the shop example ships with the crate");
    let (artifact, diagnostics) = uar::build_verbose(&source);
    assert!(
        !diagnostics.has_errors(),
        "shop must build: {:?}",
        diagnostics.items()
    );
    let runtime = uar::execution::Runtime::new(
        artifact.expect("an accepted definition produces an artifact"),
    )
    .expect("it loads");
    let header = StoreHeader::of(runtime.ir.app.id, runtime.ir.app.version);
    (file, header)
});

fn shop() -> String {
    SHOP.0
        .to_str()
        .expect("fixture paths are unicode")
        .to_string()
}

fn header() -> &'static StoreHeader {
    &SHOP.1
}

/// The same application one storage version on, which is what makes a directory a store that needs carrying.
/// `tests/lifecycle.rs` owns the migration's semantics; this file only needs a command line that has to claim
/// before it can write.
fn v2() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples/shop_v2.uar")
        .to_str()
        .expect("fixture paths are unicode")
        .to_string()
}

/// A store directory of one test's own, holding a journal that nobody is standing in.
struct Shelf {
    root: PathBuf,
    dir: PathBuf,
}

impl Shelf {
    fn new(tag: &str) -> Shelf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("uar-process-{}-{tag}-{nth}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("state");
        // `Store::create` claims the directory and releases it, so every child below finds a real store and no
        // live claim — which is the situation a second process arrives at in practice.
        let store = Store::create(&dir, header()).expect("a fresh store");
        drop(store);
        assert!(
            Store::journal_path(&dir).exists(),
            "the fixture is a store, not an empty directory"
        );
        Shelf { root, dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    fn text(&self) -> String {
        self.dir.display().to_string()
    }

    /// A signal directory for one child, so that two children of one shelf cannot read each other's messages.
    fn signals(&self) -> PathBuf {
        static CHILDREN: AtomicUsize = AtomicUsize::new(0);
        let nth = CHILDREN.fetch_add(1, Ordering::Relaxed);
        let dir = self.root.join(format!("child-{nth}"));
        fs::create_dir_all(&dir).expect("the signal directory is this test's");
        dir
    }
}

impl Drop for Shelf {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// How a holder leaves, which is the whole difference between the two abnormal-termination tests.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Way {
    /// Wait to be told, then drop the guard and return normally: the release `Drop` performs.
    Graceful,
    /// `std::process::abort` the moment the claim is held. No destructor of ours, no unwinding, no atexit list.
    Abort,
}

/// A second process standing in a store, holding `access` until it leaves.
struct Held {
    child: Child,
    signals: PathBuf,
}

impl Held {
    /// Start a holder and wait until it has said whether it got in.
    fn claim(shelf: &Shelf, access: Access, way: Way) -> Held {
        let signals = shelf.signals();
        let mut child = start(&signals, shelf.path(), access, Some(way));
        let failed = signals.join("failed");
        let held = signals.join("held");
        assert!(
            within(STARTUP, || held.exists() || failed.exists()),
            "the child never reported whether it was inside {}",
            shelf.text()
        );
        if failed.exists() {
            panic!(
                "the child could not claim {}: {}",
                shelf.text(),
                fs::read_to_string(&failed).expect("the refusal was written there")
            );
        }
        if way == Way::Abort {
            // The child is already gone. Reaping it here is how the parent learns the abort happened, so that a
            // later assertion is about a dead owner rather than about a race with a living one.
            let status = child.wait().expect("the child was started by this test");
            assert!(
                !status.success(),
                "a child that aborts must not report success: {status}"
            );
        }
        Held { child, signals }
    }

    /// Ask a stranger whether it would be let in, and report the word it used: `accepted`, or the band code it
    /// was refused under. The child has exited by the time this returns, so the answer costs the store nothing.
    fn probe(shelf: &Shelf, access: Access) -> String {
        let signals = shelf.signals();
        let mut child = start(&signals, shelf.path(), access, None);
        let outcome = signals.join("outcome");
        let status = child.wait().expect("the child was started by this test");
        assert!(
            status.success(),
            "the prober died instead of reporting: {status}"
        );
        assert!(
            within(PERSISTENT, || outcome.exists()),
            "the prober exited without writing an outcome"
        );
        fs::read_to_string(&outcome)
            .expect("the outcome was written there")
            .trim()
            .to_string()
    }

    /// Tell the holder to leave, and wait for it to go. This is a normal shutdown: the guard's `Drop` runs, and
    /// on the fallback the file goes with it.
    fn release(mut self) {
        fs::write(self.signals.join("release"), b"leave").expect("the release signal is writable");
        let status = self
            .child
            .wait()
            .expect("the child was started by this test");
        assert!(
            status.success(),
            "a polite holder must exit cleanly: {status}"
        );
    }

    /// Terminate the holder from outside — the harshest exit there is, and the case requirement seven is really
    /// about. Nothing this crate runs can be credited with the release that follows.
    fn kill(mut self) {
        self.child
            .kill()
            .expect("a child this test started can be killed");
        self.child
            .wait()
            .expect("the child was started by this test");
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // A test that panics mid-claim must not leave a process holding a directory on this machine.
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// Start the child. `way` is `None` for a prober, which reports and returns rather than holding.
fn start(signals: &Path, store: &Path, access: Access, way: Option<Way>) -> Child {
    Command::new(std::env::current_exe().expect("a test knows its own binary"))
        .arg(CHILD)
        .arg("--exact")
        .arg("--nocapture")
        .env(ENV_STORE, store)
        .env(ENV_SIGNALS, signals)
        .env(ENV_ROLE, if way.is_some() { "hold" } else { "probe" })
        .env(
            ENV_ACCESS,
            match access {
                Access::Exclusive => "exclusive",
                Access::Shared => "shared",
            },
        )
        .env(
            ENV_WAY,
            match way {
                Some(Way::Graceful) => "graceful",
                Some(Way::Abort) => "abort",
                None => "",
            },
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the test binary runs as a child process")
}

/// Wait for a fact to become true, without hanging on one that never does.
fn within(allowance: Duration, mut probe: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + allowance;
    loop {
        if probe() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A command line, run as the separate process it is.
struct Said {
    code: i32,
    out: String,
}

impl Said {
    fn of(args: &[&str]) -> Said {
        let run = Command::new(env!("CARGO_BIN_EXE_uar"))
            .args(args)
            .output()
            .expect("cargo builds the `uar` binary before this test runs");
        Said {
            code: run
                .status
                .code()
                .expect("the process exits with a code rather than dying on a signal"),
            out: String::from_utf8_lossy(&run.stdout).into_owned(),
        }
    }

    fn document(&self) -> Value {
        serde_json::from_str(self.out.trim()).unwrap_or_else(|error| {
            panic!("stdout is not one JSON document: {error}\n{}", self.out)
        })
    }
}

/// Does the report carry this code anywhere? Which key a command files a refusal under is a reporting choice
/// these tests have no business pinning; that the band code reaches the caller is the promise.
fn reports(document: &Value, wanted: &str) -> bool {
    match document {
        Value::Object(fields) => fields.values().any(|value| reports(value, wanted)),
        Value::Array(items) => items.iter().any(|value| reports(value, wanted)),
        Value::String(text) => text == wanted,
        _ => false,
    }
}

/// The directory's state files, without the claim. These tests are about processes; `tests/memory.rs` is where
/// a store directory's exact contents are pinned.
fn state(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("the directory is readable")
        .map(|entry| {
            entry
                .expect("one readable entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name != LOCK_FILE)
        .collect();
    names.sort();
    names
}

// ---------------------------------------------------------------------------
// exclusion, and the releases that follow
// ---------------------------------------------------------------------------

#[test]
fn a_store_held_by_another_process_refuses_a_writer_and_says_why() {
    let shelf = Shelf::new("refused");
    let holder = Held::claim(&shelf, Access::Exclusive, Way::Graceful);
    let dir = shelf.path().to_path_buf();

    // The library's answer, from this process. The stranger inside the directory is met before its bytes are
    // interpreted, so the refusal is about the claim and not about the journal.
    let error = Store::open(&dir, header()).expect_err("another process is standing in the store");
    assert_eq!(error.kind, Kind::InUse, "{error}");
    assert_eq!(error.kind.code(), code::MEM_STORE_LOCKED);
    assert!(error.detail.contains(LOCK_FILE), "{error}");
    if cfg!(windows) {
        assert!(
            error
                .detail
                .contains("another process holds the store open"),
            "the platform's sharing violation has to reach the caller as a fact about a process: {error}"
        );
    }
    let also =
        Lock::acquire(&dir, Access::Exclusive).expect_err("and the claim itself refuses too");
    assert_eq!(also.kind, Kind::InUse, "{also}");

    // The command line's answer, which is what a script branches on. Both the acting command and the reporting
    // one are refused, because an exclusive claim excludes a reader as well — that is what the write access it
    // never uses is for — and both say so under the one code, whatever key each command files it under.
    //
    // Exit `2` for `run` and `1` for `memory`, which is milestone 3's distinction kept intact: a command that
    // never got as far as a store says so with 2, and the reporting command — which did reach the directory, ran
    // its own checks on it and is answering about the file — says `not believed` with 1. Both carry UAR047.
    const CANNOT_RUN: i32 = 2;
    const REJECTED: i32 = 1;
    let acting = Said::of(&[
        "run",
        &shop(),
        "list_products",
        "--as",
        "shopper",
        "--state",
        &shelf.text(),
        "--json",
    ]);
    assert_eq!(acting.code, CANNOT_RUN, "stdout held {}", acting.out);
    assert!(
        reports(&acting.document(), code::MEM_STORE_LOCKED),
        "{}",
        acting.out
    );
    assert!(
        acting.out.contains("another process holds the store open"),
        "{}",
        acting.out
    );
    let reporting = Said::of(&["memory", &shop(), "--state", &shelf.text(), "--json"]);
    assert_eq!(reporting.code, REJECTED, "stdout held {}", reporting.out);
    assert!(
        reports(&reporting.document(), code::MEM_STORE_LOCKED),
        "{}",
        reporting.out
    );

    // Refusing is not the same as damaging: the store is exactly what the other process left.
    assert_eq!(state(&dir), vec![JOURNAL_FILE.to_string()], "{dir:?}");

    // And a normal shutdown is the release.
    holder.release();
    let opened = Store::open(&dir, header())
        .expect("the holder went through its own Drop, so the store is free");
    assert!(opened.writes(), "and it may write");
    drop(opened);
}

#[test]
fn a_killed_process_releases_the_store_without_running_any_code() {
    // Requirement seven in its harshest form. `Child::kill` leaves the owner no chance to release anything: the
    // store comes back because the handle was never ours to close, and the claim file is still sitting in the
    // directory to prove that a file is not a lock.
    let shelf = Shelf::new("killed");
    let dir = shelf.path().to_path_buf();
    let holder = Held::claim(&shelf, Access::Exclusive, Way::Graceful);
    let refused = Store::open(&dir, header()).expect_err("the child is inside the store");
    assert_eq!(refused.kind, Kind::InUse, "{refused}");
    holder.kill();

    if cfg!(windows) {
        assert!(
            Lock::path(&dir).exists(),
            "the abandoned claim file is still there, and nobody holds it"
        );
        let opened = Store::open(&dir, header())
            .expect("a killed owner is out of the store the moment the kernel closes its handle");
        assert_eq!(opened.commits(), 0, "and it found the store as it was left");
        drop(opened);
    } else {
        // The fallback's limitation, asserted rather than promised: here the claim *is* the file, and a process
        // that died cannot remove it. So the refusal admits what it cannot know and names the remedy.
        let error = Store::open(&dir, header()).expect_err("a leftover file is a claim here");
        assert_eq!(error.kind, Kind::InUse, "{error}");
        assert!(error.detail.contains(LOCK_FILE), "{error}");
        assert!(error.detail.contains("remove"), "{error}");
        fs::remove_file(Lock::path(&dir)).expect("the remedy the refusal named works");
        Store::open(&dir, header()).expect("and the store is openable afterwards");
    }
}

#[test]
fn an_abort_that_skipped_every_destructor_still_releases_the_store() {
    // The other half of abnormal termination, driven from inside the owner: `abort` cannot be caught and runs no
    // `Drop`. A claim that survived it would be a directory nobody can open until a person deletes a file — the
    // failure this design refuses to create.
    let shelf = Shelf::new("aborted");
    let dir = shelf.path().to_path_buf();
    let holder = Held::claim(&shelf, Access::Exclusive, Way::Abort);
    // The child is already reaped. Dropping the guard asks a dead process to release nothing, so the only thing
    // left to test is whether the store came back on its own.
    drop(holder);

    if cfg!(windows) {
        let back = within(STARTUP, || Store::open(&dir, header()).is_ok());
        let said = Store::open(&dir, header())
            .err()
            .map(|error| error.to_string());
        assert!(
            back,
            "an aborted owner's claim should have died with it: {said:?}"
        );
    } else {
        assert!(
            !within(PERSISTENT, || Store::open(&dir, header()).is_ok()),
            "the fallback documents that a dead owner's file keeps blocking"
        );
        fs::remove_file(Lock::path(&dir)).ok();
        Store::open(&dir, header()).expect("and the remedy its refusal names does work");
    }
}

#[test]
fn a_store_holds_its_claim_for_its_whole_lifetime_and_not_until_a_clone_drops() {
    // Requirement four, measured from outside: a stranger is refused for as long as *any* handle to the store
    // lives, which is what putting the claim behind an `Arc` rather than in each guard buys.
    let shelf = Shelf::new("lifetime");
    let dir = shelf.path().to_path_buf();
    let store = Store::open(&dir, header()).expect("this process is the writer");
    let also = store.clone();

    assert_eq!(
        Held::probe(&shelf, Access::Exclusive),
        code::MEM_STORE_LOCKED,
        "a clone is not a release"
    );
    drop(store);
    assert_eq!(
        Held::probe(&shelf, Access::Exclusive),
        code::MEM_STORE_LOCKED,
        "and the first guard's drop is not one either"
    );
    drop(also);

    // With the store gone the next process is in, and the journal it finds is the one this build left.
    assert_eq!(Held::probe(&shelf, Access::Exclusive), "accepted");
    assert_eq!(state(&dir), vec![JOURNAL_FILE.to_string()], "{dir:?}");
}

#[cfg(windows)]
#[test]
fn a_reader_in_another_process_is_admitted_where_a_writer_is_refused() {
    // Requirement five across processes: shared read-only access is what lets `uar memory` certify a state while
    // the window that owns it stays open. The child holds a *read-only* claim, so a second reader is let in and a
    // writer is not, and nobody in this exchange asked for that rule by name.
    let shelf = Shelf::new("readers");
    let dir = shelf.path().to_path_buf();
    let holder = Held::claim(&shelf, Access::Shared, Way::Graceful);

    assert_eq!(
        Held::probe(&shelf, Access::Shared),
        "accepted",
        "a reader lets another reader in"
    );
    assert_eq!(
        Held::probe(&shelf, Access::Exclusive),
        code::MEM_STORE_LOCKED,
        "and no reader lets a writer in"
    );

    // The same from this process, through the store's own doors.
    let mut reading = Store::open_shared(&dir, header()).expect("a second reader is admitted");
    assert_eq!(
        reading.access(),
        Access::Shared,
        "and it says which door it came in by"
    );
    assert!(!reading.writes(), "and it knows it may not write");
    let error = reading
        .checkpoint()
        .expect_err("a read-only handle may not put a byte in the store it is reporting");
    assert_eq!(error.kind, Kind::ReadOnly, "{error}");
    assert_eq!(error.kind.code(), code::MEM_READ_ONLY);
    drop(reading);

    holder.release();
    Store::open(&dir, header()).expect("the last reader's going is the release");
}

#[test]
fn an_abandoned_claim_is_honest_about_what_it_cannot_know() {
    // What each platform is allowed to say, and what neither is allowed to hide. On Windows a claim file that
    // nobody holds proves nothing, so the store opens and no byte is written into the file to claim it.
    // Elsewhere that file *is* the claim, so the refusal admits it cannot tell whether the owner lives and names
    // what to remove — deleting another process's claim on a guess is the mistake this test keeps impossible.
    let shelf = Shelf::new("abandoned");
    let dir = shelf.path().to_path_buf();
    let claim = Lock::path(&dir);
    fs::write(&claim, b"").expect("an abandoned claim holds no authority");

    if cfg!(windows) {
        let opened = Store::open(&dir, header()).expect("an unheld file is not an occupant");
        assert_eq!(
            fs::metadata(&claim).expect("still there").len(),
            0,
            "and the claim was taken without writing a byte into the file that names it"
        );
        drop(opened);
    } else {
        let error = Store::open(&dir, header()).expect_err("here the file is the claim");
        assert_eq!(error.kind, Kind::InUse, "{error}");
        assert!(
            error.detail.contains("cannot tell whether its owner is"),
            "the refusal must not pretend to know: {error}"
        );
        assert!(error.detail.contains(LOCK_FILE), "{error}");
        fs::remove_file(&claim).expect("and the file it names is what was in the way");
        Store::open(&dir, header()).expect("the store, not a repair, was all that was needed");
    }
}

#[test]
fn an_erase_refuses_a_store_another_process_holds_and_leaves_its_claim_alone() {
    // The destructive command meets the same claim as the constructive ones, and it meets it *before* it deletes
    // anything. The second half is the finding: a refused erase must leave the holder's claim file where it is,
    // because on the fallback that file is the claim, and unlinking it would hand the next process a store another
    // process still believes it owns.
    let shelf = Shelf::new("erase_held");
    let dir = shelf.path().to_path_buf();
    let holder = Held::claim(&shelf, Access::Exclusive, Way::Graceful);
    const REJECTED: i32 = 1;
    const ACCEPTED: i32 = 0;

    let said = Said::of(&[
        "erase",
        "--state",
        &shelf.text(),
        "--confirm",
        "shop",
        "--json",
    ]);
    assert_eq!(said.code, REJECTED, "stdout held {}", said.out);
    let refused = said.document();
    assert_eq!(refused["status"], "not erased", "{refused}");
    assert!(
        reports(&refused, code::MEM_STORE_LOCKED),
        "the erase refuses under the one code a living claim gets: {}",
        said.out
    );
    assert_eq!(
        state(&dir),
        vec![JOURNAL_FILE.to_string()],
        "and a refusal deleted no part of the store"
    );
    assert!(
        Lock::path(&dir).exists(),
        "nor did it remove the claim it was refused: that file is the holder's, not this command's to tidy"
    );
    assert_eq!(
        Held::probe(&shelf, Access::Exclusive),
        code::MEM_STORE_LOCKED,
        "the store is still held, which a third process can see for itself"
    );

    // The holder leaves of its own accord, and the identical command is then accepted: the refusal was about the
    // claim, and not about the directory or the confirmation.
    holder.release();
    let gone = Said::of(&[
        "erase",
        "--state",
        &shelf.text(),
        "--confirm",
        "shop",
        "--json",
    ]);
    assert_eq!(gone.code, ACCEPTED, "stdout held {}", gone.out);
    assert_eq!(gone.document()["status"], "erased", "{}", gone.out);
    assert_eq!(
        state(&dir),
        Vec::<String>::new(),
        "and it removed the store it had been refused"
    );
    assert!(
        !Lock::path(&dir).exists(),
        "a finished erase leaves no claim behind: on Windows the file is unlinked after the release, because no \
         handle holds it, and on the fallback the release itself is the unlink"
    );
}

#[test]
fn a_claim_this_process_never_held_survives_every_refusal_that_came_to_it() {
    // The claim file a stranger left is the one file this build must never remove on a guess. On the fallback that
    // file *is* the claim, so every refusal below has to walk away from it; on Windows an unheld file proves
    // nothing, so the erase is allowed to finish and to clean the name up. Two platforms, two honest assertions,
    // one rule: removal follows ownership.
    let shelf = Shelf::new("claim_theft");
    let dir = shelf.path().to_path_buf();
    let claim = Lock::path(&dir);
    let abandoned = b"someone else is inside this store";
    fs::write(&claim, abandoned).expect("an abandoned claim is a file anyone could have left");
    const ACCEPTED: i32 = 0;

    // Two refusals taken through this process's own doors, either of which could have removed the name on its way
    // out — and on the platform where the file is the claim, neither of which does.
    if cfg!(windows) {
        // Windows first, because there an unheld file proves nothing: the store opens past it, the erase finishes,
        // and the cleanup is allowed precisely because no handle holds the name.
        let opened = Store::open(&dir, header()).expect("an unheld file is not an occupant here");
        drop(opened);
        assert_eq!(
            fs::read(&claim).expect("the file was left alone"),
            abandoned,
            "and the claim this process took and released wrote no byte into the file that names it"
        );
        let gone = Said::of(&[
            "erase",
            "--state",
            &shelf.text(),
            "--confirm",
            "shop",
            "--json",
        ]);
        assert_eq!(gone.code, ACCEPTED, "stdout held {}", gone.out);
        assert!(!Store::journal_path(&dir).exists());
        assert!(
            !claim.exists(),
            "the unlink this platform is offered is offered to a file nobody holds"
        );
        return;
    }

    let error = Store::open(&dir, header()).expect_err("here the file is the claim");
    const REJECTED: i32 = 1;
    assert_eq!(error.kind, Kind::InUse, "{error}");
    assert_eq!(
        fs::read(&claim).expect("the stranger's claim is still there"),
        abandoned,
        "and the refusal that could not enter did not empty what it could not enter"
    );
    let also = Said::of(&[
        "erase",
        "--state",
        &shelf.text(),
        "--confirm",
        "shop",
        "--json",
    ]);
    assert_eq!(also.code, REJECTED, "stdout held {}", also.out);
    assert!(
        reports(&also.document(), code::MEM_STORE_LOCKED),
        "{}",
        also.out
    );
    assert!(
        Store::journal_path(&dir).exists(),
        "the store stands, because the erase never got a claim of its own"
    );
    assert_eq!(
        fs::read(&claim).expect("still the stranger's"),
        abandoned,
        "and an erase that was turned away unlinks nothing, which is the theft this path used to commit"
    );
}

#[test]
fn a_migration_needs_the_claim_before_it_needs_the_definition() {
    // Carrying a store across a version is a write, so it is met by the same claim as any other `run` — refused,
    // and refused before a migration step is spent. That the handle the migration comes back with is *continuously*
    // held is a fact about two guards in one process, which is what the handover tests in
    // `src/memory/lock.rs` prove; what this test can see from outside is that a stranger's claim stops the carry
    // and costs the directory no byte.
    let shelf = Shelf::new("migration");
    let dir = shelf.path().to_path_buf();
    let journal = Store::journal_path(&dir);
    let written = fs::metadata(&journal)
        .expect("the fixture is a store")
        .len();
    let holder = Held::claim(&shelf, Access::Exclusive, Way::Graceful);
    const CANNOT_RUN: i32 = 2;
    const ACCEPTED: i32 = 0;

    let refused = Said::of(&[
        "run",
        &v2(),
        "list_products",
        "--as",
        "shopper",
        "--state",
        &shelf.text(),
        "--json",
    ]);
    assert_eq!(refused.code, CANNOT_RUN, "stdout held {}", refused.out);
    assert!(
        reports(&refused.document(), code::MEM_STORE_LOCKED),
        "{}",
        refused.out
    );
    assert_eq!(
        fs::metadata(&journal).expect("still there").len(),
        written,
        "a carry that was refused wrote no migration record"
    );

    // Released, the same command line carries — and the store the child leaves behind is at the version the step
    // declares, which is what a second process reads off the file rather than off a handle.
    holder.release();
    let carried = Said::of(&[
        "run",
        &v2(),
        "list_products",
        "--as",
        "shopper",
        "--state",
        &shelf.text(),
        "--json",
    ]);
    assert_eq!(carried.code, ACCEPTED, "stdout held {}", carried.out);
    assert!(
        fs::metadata(&journal)
            .expect("the carry appended to it")
            .len()
            > written,
        "a carried store says so in its log, which is the only place it can"
    );
    let audited = Said::of(&["memory", &v2(), "--state", &shelf.text(), "--json"]).document();
    assert_eq!(audited["header"]["schema"], "0.2.0", "{audited}");
    assert_eq!(audited["lifecycle"]["verdict"], "current", "{audited}");
}

// ---------------------------------------------------------------------------
// the child's side
// ---------------------------------------------------------------------------

/// This test is the child's entry point, and asserts nothing when the suite runs it on its own.
///
/// The parent marks the run through [`ENV_STORE`], so one binary serves both roles: no second executable ships,
/// and no assumption is made about how long a process takes to start.
#[test]
fn the_child_that_holds_or_probes_a_store() {
    let Ok(store) = std::env::var(ENV_STORE) else {
        return;
    };
    let signals =
        PathBuf::from(std::env::var(ENV_SIGNALS).expect("the parent names the signal directory"));
    let access = match std::env::var(ENV_ACCESS).as_deref() {
        Ok("shared") => Access::Shared,
        _ => Access::Exclusive,
    };
    let probing = std::env::var(ENV_ROLE).as_deref() == Ok("probe");
    let claim = match Lock::acquire(Path::new(&store), access) {
        Ok(claim) => claim,
        Err(error) => {
            // A holder that cannot get in has met the accident these tests are about by accident, so the parent
            // is told which refusal it was. A prober reports the same code it would have reported as accepted.
            let said = signals.join(if probing { "outcome" } else { "failed" });
            fs::write(&said, error.kind.code()).expect("the signal is writable");
            return;
        }
    };
    if probing {
        fs::write(signals.join("outcome"), "accepted").expect("the signal is writable");
        // Leaving the claim is the point of probing: the child must cost the store nothing on its way out.
        drop(claim);
        return;
    }
    fs::write(signals.join("held"), b"here").expect("the signal is writable");
    if std::env::var(ENV_WAY).as_deref() == Ok("abort") {
        // No destructor, no unwind, no cleanup. The kernel is the only thing left holding this process's handles.
        std::process::abort();
    }
    // Bounded, so a parent that panicked instead of releasing leaves this process eventually. The claim goes when
    // the guard does, which is exactly the release a normal shutdown performs.
    let release = signals.join("release");
    let until = Instant::now() + Duration::from_secs(120);
    while !release.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(claim);
}
