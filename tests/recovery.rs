//! Crash recovery through real child-process termination.
//!
//! # What this proves
//!
//! Finding H from the Milestone 4 audit stated that crash recovery was never tested against a process that
//! actually dies mid-operation. The existing tests in [`tests/memory.rs`] simulate damage by rewriting the
//! journal file, which is correct for testing the scan logic but cannot prove that a real OS process
//! termination releases the lock, that the file system reflects what the killed process wrote, and that
//! recovery produces a consistent state without any cooperation from the dead process.
//!
//! These tests start a child process (this same test binary, via a dedicated entry point selected by
//! `--exact`), instruct it to perform a persistence operation, coordinate the crash point through explicit
//! file signals, terminate the child with `Child::kill` (which on Windows calls `TerminateProcess` and
//! runs no user-mode destructor), then reopen the store in the parent and verify the recovery invariants.
//!
//! # What is NOT claimed
//!
//! A process kill does not simulate power loss or guarantee that operating-system or storage-device write
//! caches are lost. The journal's `sync_all` call (which maps to `FlushFileBuffers` on Windows) pushes data
//! to the storage subsystem; a kill after `write_all` but before `sync_all` would still leave the bytes
//! visible because `CloseHandle` during kernel cleanup flushes file buffers. Therefore these tests establish
//! **process-termination crash safety** — the guarantees that hold when a process dies unexpectedly but the
//! OS and hardware continue to function — and not physical durability against sudden power failure.
//!
//! # Crash windows tested
//!
//! | window | how produced | expected behaviour |
//! |---|---|---|
//! | Before any write | Kill after the store is opened | Journal unchanged; earlier state intact |
//! | Partial frame on disk | Child writes incomplete frame bytes directly | Torn tail dropped; earlier frames recover |
//! | After full commit | Kill after `Store::commit` returns | Frame on disk; reopen replays it |
//! | After commit, lock still held briefly | Kill signals committed then waits | Lock released by kernel; parent opens |
//!
//! # Synchronization
//!
//! File signals, not sleeps. The child writes a named file when it reaches the coordinated point; the parent
//! polls for the file's existence with a bounded wait. No timing-based assumption is made beyond the bounded
//! startup allowance, which is generous (20 s) and only fails if the child cannot start at all.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use uar::execution::{Host, Runtime};
use uar::identity::{ObjId, SymbolId};
use uar::memory::{Record, Store, StoreHeader, Writer, crc32, fingerprint};
use uar::value::Value;

// ---------------------------------------------------------------------------
// environment variables and signals
// ---------------------------------------------------------------------------

/// The store directory the child operates on.
const ENV_STORE: &str = "UAR_RECOVERY_STORE";
/// The signal directory for file-based synchronization.
const ENV_SIGNALS: &str = "UAR_RECOVERY_SIGNALS";
/// What the child should do: "before_commit", "partial_frame", "full_commit", "multiple_then_partial".
const ENV_ACTION: &str = "UAR_RECOVERY_ACTION";
/// The shop file, so the child can construct a `StoreHeader`.
const ENV_SHOP: &str = "UAR_RECOVERY_SHOP";

/// How long a child is given to start and report readiness.
const STARTUP: Duration = Duration::from_secs(20);

/// The child's entry point function name.
const CHILD: &str = "the_child_that_crashes_during_persistence";

// ---------------------------------------------------------------------------
// parent-side fixtures
// ---------------------------------------------------------------------------

static SHOP: LazyLock<(PathBuf, StoreHeader, Runtime)> = LazyLock::new(|| {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shop.uar");
    let source = fs::read_to_string(&file).expect("the shop example ships with the crate");
    let (artifact, diagnostics) = uar::build_verbose(&source);
    assert!(
        !diagnostics.has_errors(),
        "shop must build: {:?}",
        diagnostics.items()
    );
    let runtime = Runtime::new(artifact.expect("an accepted definition produces an artifact"))
        .expect("loads");
    let header = StoreHeader::of(runtime.ir.app.id, runtime.ir.app.version);
    (file, header, runtime)
});

fn shop_path() -> String {
    SHOP.0.to_str().expect("unicode path").to_string()
}

fn header() -> &'static StoreHeader {
    &SHOP.1
}

fn runtime() -> &'static Runtime {
    &SHOP.2
}

fn unit(name: &str) -> SymbolId {
    runtime()
        .unit(name)
        .unwrap_or_else(|| panic!("'{name}' is not a unit of shop.uar"))
}

fn field(name: &str) -> SymbolId {
    runtime()
        .field(name)
        .unwrap_or_else(|| panic!("'{name}' is not a field of shop.uar"))
}

// ---------------------------------------------------------------------------
// shelf: isolated temp directory per test
// ---------------------------------------------------------------------------

struct Shelf {
    root: PathBuf,
    dir: PathBuf,
}

impl Shelf {
    fn new(tag: &str) -> Shelf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("uar-recovery-{}-{tag}-{nth}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("state");
        fs::create_dir_all(&dir).expect("the directory is creatable");
        Shelf { root, dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    fn journal(&self) -> PathBuf {
        Store::journal_path(&self.dir)
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(self.journal()).expect("the store wrote its journal")
    }

    fn set_bytes(&self, bytes: &[u8]) {
        fs::write(self.journal(), bytes).expect("the journal is writable");
    }

    fn signals(&self) -> PathBuf {
        static CHILDREN: AtomicUsize = AtomicUsize::new(0);
        let nth = CHILDREN.fetch_add(1, Ordering::Relaxed);
        let dir = self.root.join(format!("child-{nth}"));
        fs::create_dir_all(&dir).expect("the signal directory is this test's");
        dir
    }

    /// Create a store and seed it with one committed transaction.
    fn seeded(&self) -> Store {
        let mut store = Store::create(&self.dir, header()).expect("a fresh store");
        let product = unit("product");
        let sku = field("product.sku");
        let obj = store.create(product);
        store.write(obj, sku, Value::text("SEED"));
        store.commit().expect("the seed is committed");
        store
    }
}

impl Drop for Shelf {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

// ---------------------------------------------------------------------------
// child process management
// ---------------------------------------------------------------------------

struct CrashChild {
    child: Child,
    signals: PathBuf,
}

impl CrashChild {
    /// Start the child with the given action and wait for it to signal readiness.
    fn start(shelf: &Shelf, action: &str) -> CrashChild {
        let signals = shelf.signals();
        let child = Command::new(std::env::current_exe().expect("a test knows its own binary"))
            .arg(CHILD)
            .arg("--exact")
            .arg("--nocapture")
            .env(ENV_STORE, shelf.path())
            .env(ENV_SIGNALS, &signals)
            .env(ENV_ACTION, action)
            .env(ENV_SHOP, shop_path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the test binary runs as a child process");

        let ready = signals.join("ready");
        let failed = signals.join("failed");
        assert!(
            within(STARTUP, || ready.exists() || failed.exists()),
            "the child never reported readiness"
        );
        if failed.exists() {
            let reason = fs::read_to_string(&failed).unwrap_or_default();
            panic!("the child failed to start its action: {reason}");
        }
        CrashChild { child, signals }
    }

    /// Wait for the child to signal a specific milestone, then kill it.
    fn kill_after(mut self, signal: &str) {
        let milestone = self.signals.join(signal);
        assert!(
            within(STARTUP, || milestone.exists()),
            "the child never reached the '{signal}' milestone"
        );
        self.child
            .kill()
            .expect("a child this test started can be killed");
        self.child
            .wait()
            .expect("the child was started by this test");
    }

    /// Kill immediately (used after start when the child is waiting at "ready").
    fn kill_now(mut self) {
        self.child
            .kill()
            .expect("a child this test started can be killed");
        self.child
            .wait()
            .expect("the child was started by this test");
    }
}

impl Drop for CrashChild {
    fn drop(&mut self) {
        // Ensure no zombie process holds the directory if the test panics.
        self.child.kill().ok();
        self.child.wait().ok();
    }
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

// ---------------------------------------------------------------------------
// frame construction helpers
// ---------------------------------------------------------------------------

/// Build a commit frame from records, matching the journal's internal format.
/// Returns the complete frame bytes: `len:u32 | body | crc32(body):u32`.
fn build_frame(version: u64, expects: u64, records: &[Record]) -> Vec<u8> {
    let mut payload = Writer::new();
    for record in records {
        let bytes = record.encoded("recovery").expect("a test record encodes");
        payload.raw(&bytes);
    }
    let mut body = Writer::new();
    body.u8(2); // KIND_COMMIT
    body.u64(version);
    body.u64(expects);
    body.u32(records.len() as u32);
    body.u64(fingerprint(payload.bytes()));
    body.raw(payload.bytes());
    // frame = len:u32 | body | crc32(body):u32
    let mut frame = Writer::new();
    frame.u32(body.len() as u32);
    frame.raw(body.bytes());
    frame.u32(crc32(body.bytes()));
    frame.take()
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[test]
fn a_kill_before_commit_leaves_the_journal_untouched() {
    // Window: before any write. The child opens the store, signals readiness, then gets killed
    // before it stages or commits anything.
    let shelf = Shelf::new("before_commit");
    let store = shelf.seeded();
    drop(store);
    let before = shelf.bytes();
    let expected_version = 1u64;

    let child = CrashChild::start(&shelf, "before_commit");
    child.kill_now();

    // On Windows the kernel releases the lock file handle; on Unix the lock file persists but the
    // parent's Store::open handles it per the platform fallback.
    let recovered = Store::open(shelf.path(), header())
        .expect("the store is openable after the child died without writing");
    assert_eq!(recovered.version(), expected_version);
    assert_eq!(recovered.commits(), 1);
    assert_eq!(shelf.bytes(), before, "no byte moved");
}

#[test]
fn a_partial_frame_produces_a_torn_tail_and_recovers() {
    // Window: partial append. The child writes an incomplete frame (length header claims more bytes
    // than arrive), simulating what a power-loss interruption produces. The process is then killed
    // with no cleanup.
    let shelf = Shelf::new("partial_frame");
    let store = shelf.seeded();
    drop(store);
    let before_len = shelf.bytes().len();

    let child = CrashChild::start(&shelf, "partial_frame");
    child.kill_after("partial_written");

    // The journal now has a torn tail.
    let after_len = shelf.bytes().len();
    assert!(
        after_len > before_len,
        "the child wrote partial bytes: {before_len} -> {after_len}"
    );

    let recovered =
        Store::open(shelf.path(), header()).expect("a torn tail is a crash, not a corrupted store");
    assert_eq!(
        recovered.version(),
        1,
        "the incomplete frame took no version"
    );
    assert_eq!(recovered.commits(), 1);
    let torn = recovered
        .recovery()
        .torn
        .as_deref()
        .expect("the store reports what it dropped");
    assert!(
        torn.contains("remains of a transaction"),
        "the recovery names the damage: {torn}"
    );
    // The repair truncated the tail back to the honest length.
    assert_eq!(
        shelf.bytes().len(),
        before_len,
        "the torn bytes were removed"
    );
}

#[test]
fn a_kill_after_commit_preserves_the_committed_state() {
    // Window: after successful commit. The child stages and commits a transaction, signals success,
    // then is killed before it can exit cleanly. The frame is on disk and the next open must replay it.
    let shelf = Shelf::new("after_commit");
    let store = shelf.seeded();
    let seed_digest = store.digest().expect("seed digests");
    drop(store);
    let before_version = 1u64;

    let child = CrashChild::start(&shelf, "full_commit");
    child.kill_after("committed");

    let recovered = Store::open(shelf.path(), header())
        .expect("the store opens after the child's clean commit and dirty death");
    assert_eq!(recovered.version(), before_version + 1);
    assert_eq!(recovered.commits(), 2);
    assert_ne!(
        recovered.digest().expect("state digests"),
        seed_digest,
        "the child's transaction changed the state"
    );
    // The product the child created is there.
    let products = recovered.members(unit("product"));
    assert_eq!(products.len(), 2, "seed + child's product");
}

#[test]
fn recovery_after_crash_preserves_earlier_transactions() {
    // Combined scenario: two committed transactions, then a torn third. The first two must survive.
    let shelf = Shelf::new("multi_then_torn");
    let mut store = shelf.seeded();
    // Add a second committed transaction in the parent.
    let cup = store.create(unit("product"));
    store.write(cup, field("product.sku"), Value::text("CUP"));
    store.commit().expect("second commit");
    let version_two = store.version();
    let digest_two = store.digest().expect("state digests");
    drop(store);
    let honest_len = shelf.bytes().len();

    // Child writes a partial frame for a would-be third transaction, then is killed.
    let child = CrashChild::start(&shelf, "partial_frame");
    child.kill_after("partial_written");

    let recovered =
        Store::open(shelf.path(), header()).expect("the store recovers the committed transactions");
    assert_eq!(recovered.version(), version_two);
    assert_eq!(recovered.digest().expect("state digests"), digest_two);
    assert_eq!(recovered.commits(), 2);
    assert!(recovered.recovery().torn.is_some());
    assert_eq!(shelf.bytes().len(), honest_len, "the tail was truncated");
}

#[test]
fn a_recovered_store_accepts_new_writes() {
    // After a torn-tail crash, the store must be fully functional — new creates, writes, and commits.
    let shelf = Shelf::new("post_recovery_write");
    let store = shelf.seeded();
    drop(store);

    let child = CrashChild::start(&shelf, "partial_frame");
    child.kill_after("partial_written");

    let mut recovered =
        Store::open(shelf.path(), header()).expect("a store with a repaired torn tail is writable");
    let new_obj = recovered.create(unit("product"));
    recovered.write(new_obj, field("product.sku"), Value::text("POST-RECOVERY"));
    let version = recovered
        .commit()
        .expect("new writes commit after recovery");
    assert_eq!(version, 2, "the recovery's version + 1");

    // And a further open confirms the new state.
    drop(recovered);
    let final_store = Store::open(shelf.path(), header()).expect("reopens");
    assert_eq!(final_store.version(), 2);
    assert_eq!(final_store.members(unit("product")).len(), 2);
}

#[test]
fn lock_is_released_after_kill() {
    // The claim file (state.uaml) must not block the parent after the child is killed.
    let shelf = Shelf::new("lock_release");
    let store = shelf.seeded();
    drop(store);

    let child = CrashChild::start(&shelf, "before_commit");
    // Child is holding the store lock at this point (it signaled "ready" after opening).
    child.kill_now();

    // The parent must be able to open. On Windows the handle-based lock is released by the kernel;
    // on Unix the file-based fallback needs the lock to be cleaned up by the kill.
    let result = within(STARTUP, || Store::open(shelf.path(), header()).is_ok());
    assert!(
        result,
        "the store must become openable after the child dies"
    );
}

#[test]
fn recovery_never_exposes_partially_reconstructed_state() {
    // After a torn tail, the digest of the recovered state must match the digest of the state before
    // the crash — no partial application of the torn frame's records.
    let shelf = Shelf::new("partial_state");
    let store = shelf.seeded();
    let known_digest = store.digest().expect("seed digests");
    let known_members = store.members(unit("product")).len();
    drop(store);

    let child = CrashChild::start(&shelf, "partial_frame");
    child.kill_after("partial_written");

    let recovered = Store::open(shelf.path(), header()).expect("recovery succeeds");
    assert_eq!(
        recovered.digest().expect("recovered state digests"),
        known_digest,
        "no partial state leaked"
    );
    assert_eq!(recovered.members(unit("product")).len(), known_members);
}

#[test]
fn no_duplicate_transaction_after_kill_and_reopen() {
    // After a commit and a kill, reopening must not double-apply the last frame.
    let shelf = Shelf::new("no_duplicate");
    let store = shelf.seeded();
    drop(store);

    let child = CrashChild::start(&shelf, "full_commit");
    child.kill_after("committed");

    let first_open = Store::open(shelf.path(), header()).expect("first reopen");
    let v1 = first_open.version();
    let d1 = first_open.digest().expect("digest");
    drop(first_open);

    // Reopen a second time — the state must be identical.
    let second_open = Store::open(shelf.path(), header()).expect("second reopen");
    assert_eq!(second_open.version(), v1, "version stable across reopens");
    assert_eq!(
        second_open.digest().expect("digest"),
        d1,
        "state stable across reopens"
    );
    assert_eq!(second_open.commits(), 2, "not inflated by duplicate replay");
}

#[test]
fn the_journal_digest_proves_recovery_integrity() {
    // Verify that a journal replayed from a torn tail produces the same fingerprint as the
    // original store before the crash.
    let shelf = Shelf::new("digest_integrity");
    let mut store = shelf.seeded();
    let obj = store.create(unit("customer"));
    store.write(obj, field("customer.display"), Value::text("Alice"));
    store.commit().expect("second commit");
    let final_digest = store.digest().expect("state digests");
    let final_version = store.version();
    drop(store);

    // Inject a torn tail (partial frame for a third transaction).
    let records = vec![Record::create(ObjId::new(unit("product"), 99))];
    let frame = build_frame(final_version + 1, final_version, &records);
    let mut journal_bytes = shelf.bytes();
    journal_bytes.extend_from_slice(&frame[..frame.len() / 3]);
    shelf.set_bytes(&journal_bytes);

    let recovered = Store::open(shelf.path(), header()).expect("torn tail is recoverable");
    assert_eq!(recovered.version(), final_version);
    assert_eq!(recovered.digest().expect("state digests"), final_digest);
    assert!(recovered.recovery().torn.is_some());
}

// ---------------------------------------------------------------------------
// child entry point
// ---------------------------------------------------------------------------

/// This test is the child's entry point. When run without `UAR_RECOVERY_STORE` set, it does nothing
/// (satisfying the test harness's requirement that every `#[test]` function can run standalone).
/// When the parent marks the run through the environment, it performs the requested persistence
/// action and coordinates through signal files.
#[test]
fn the_child_that_crashes_during_persistence() {
    let Ok(store_dir) = std::env::var(ENV_STORE) else {
        return;
    };
    let signals =
        PathBuf::from(std::env::var(ENV_SIGNALS).expect("the parent names the signal directory"));
    let action = std::env::var(ENV_ACTION).expect("the parent names the action");
    let shop = std::env::var(ENV_SHOP).expect("the parent names the shop file");

    let source = fs::read_to_string(&shop).expect("shop is readable");
    let (artifact, diagnostics) = uar::build_verbose(&source);
    assert!(!diagnostics.has_errors());
    let rt = Runtime::new(artifact.expect("artifact")).expect("loads");
    let hdr = StoreHeader::of(rt.ir.app.id, rt.ir.app.version);

    let dir = Path::new(&store_dir);
    let result = match action.as_str() {
        "before_commit" => child_before_commit(dir, &hdr, &signals),
        "partial_frame" => child_partial_frame(dir, &hdr, &signals),
        "full_commit" => child_full_commit(dir, &hdr, &signals),
        other => Err(format!("unknown action: {other}")),
    };
    if let Err(msg) = result {
        fs::write(signals.join("failed"), &msg).expect("signal writable");
    }
}

/// Open the store, signal ready, then wait until killed (before doing any write).
fn child_before_commit(dir: &Path, hdr: &StoreHeader, signals: &Path) -> Result<(), String> {
    let _store = Store::open(dir, hdr).map_err(|e| format!("open failed: {e}"))?;
    fs::write(signals.join("ready"), b"here").map_err(|e| e.to_string())?;
    // Wait until the parent kills us. Bounded so a panic in the parent doesn't leave a zombie.
    wait_for_death();
    Ok(())
}

/// Open the store, write a partial frame directly to the journal, signal, then wait.
fn child_partial_frame(dir: &Path, hdr: &StoreHeader, signals: &Path) -> Result<(), String> {
    let store = Store::open(dir, hdr).map_err(|e| format!("open failed: {e}"))?;
    let current_version = store.version();
    drop(store);

    // Build a frame that would be the next commit, then write only part of it.
    let fake_unit = SymbolId(9999);
    let records = vec![Record::create(ObjId::new(fake_unit, 1))];
    let frame = build_frame(current_version + 1, current_version, &records);
    let journal = Store::journal_path(dir);
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&journal)
        .map_err(|e| format!("journal open failed: {e}"))?;
    // Write only 40% of the frame: the length header plus some body bytes.
    let partial_len = 4 + (frame.len() - 8) * 4 / 10;
    file.write_all(&frame[..partial_len])
        .map_err(|e| format!("partial write failed: {e}"))?;
    file.flush().map_err(|e| e.to_string())?;
    drop(file);

    fs::write(signals.join("ready"), b"here").map_err(|e| e.to_string())?;
    fs::write(signals.join("partial_written"), b"done").map_err(|e| e.to_string())?;
    wait_for_death();
    Ok(())
}

/// Open the store, stage and commit a transaction, signal, then wait to be killed.
fn child_full_commit(dir: &Path, hdr: &StoreHeader, signals: &Path) -> Result<(), String> {
    let source = fs::read_to_string(std::env::var(ENV_SHOP).expect("shop")).expect("readable");
    let (artifact, _) = uar::build_verbose(&source);
    let rt = Runtime::new(artifact.expect("artifact")).expect("loads");
    let product = rt.unit("product").expect("product unit");
    let sku = rt.field("product.sku").expect("product.sku field");

    let mut store = Store::open(dir, hdr).map_err(|e| format!("open failed: {e}"))?;
    fs::write(signals.join("ready"), b"here").map_err(|e| e.to_string())?;

    let obj = store.create(product);
    store.write(obj, sku, Value::text("CHILD-COMMIT"));
    store.commit().map_err(|e| format!("commit failed: {e}"))?;

    fs::write(signals.join("committed"), b"done").map_err(|e| e.to_string())?;
    // Wait until the parent kills us. The commit is already on disk.
    wait_for_death();
    Ok(())
}

/// Bounded wait loop: keep the child alive until the OS terminates it.
fn wait_for_death() {
    let until = Instant::now() + Duration::from_secs(120);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
}
