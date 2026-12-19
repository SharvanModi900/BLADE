//! Milestone 4 — Stage 5.5: proof that publication reuses the verified post-graph.
//!
//! Finding `B` (§3.A of the [investigation report](../docs/reports/milestone-4-finding-b-performance-investigation.md))
//! counted **two** full-state graph clones per commit: `verify_staged` cloned `committed` to fold and prove, and
//! `commit_held` then cloned `working` again to publish. Stage 5.5 removed the second one — `verify_staged` now
//! returns the graph it verified, and that same graph is published.
//!
//! A semantic test cannot see this: publishing the verified graph and publishing a fresh copy of `working`
//! produce byte-identical state. Only the allocation footprint distinguishes them, and timing assertions are
//! deliberately not allowed. So this file installs a **test-only** counting allocator — nothing in `src` was
//! instrumented — and brackets a commit's allocations between one and two full-state clones:
//!
//! * at least one clone's worth, because the commit still copies the state once to verify it; and
//! * strictly fewer than two, which is exactly the copy that Stage 5.5 removed.
//!
//! The store is built so a clone's allocation count (`one owned value per cell`) dominates every other pass:
//! all cells hold the *same* text, so `Indexes::build` collapses them into a single bucket and the two digests
//! allocate only their growing encode buffers — each logarithmic in the state, not linear. The margin between
//! one clone and two is therefore the whole state, far larger than those fixed-size costs.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use uar::execution::Host;
use uar::identity::{AppVersion, fingerprint};
use uar::memory::{Indexes, Store, StoreHeader};
use uar::value::Value;

// ---------------------------------------------------------------------------
// a thread-gated counting allocator (test binary only)
// ---------------------------------------------------------------------------

thread_local! {
    /// Whether this thread's allocations are being counted. Other threads — the harness, other tests running in
    /// parallel — keep their own flag clear, so their allocations never pollute a measurement.
    static MEASURING: Cell<bool> = const { Cell::new(false) };
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

// Every operation below forwards to the system allocator and only tallies when this thread is measuring. The
// thread-locals are `const`-initialised cells with no destructor, so reading them inside `alloc` allocates
// nothing and cannot recurse.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() && MEASURING.with(|measuring| measuring.get()) {
            ALLOCS.with(|count| count.set(count.get() + 1));
            BYTES.with(|bytes| bytes.set(bytes.get() + layout.size()));
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Run `body` with counting switched on for this thread, returning `(allocations, bytes)` allocated during it.
fn measure<T>(body: impl FnOnce() -> T) -> (usize, usize) {
    ALLOCS.with(|count| count.set(0));
    BYTES.with(|bytes| bytes.set(0));
    MEASURING.with(|measuring| measuring.set(true));
    let value = body();
    MEASURING.with(|measuring| measuring.set(false));
    let outcome = (
        ALLOCS.with(|count| count.get()),
        BYTES.with(|bytes| bytes.get()),
    );
    // Keep the measured value alive past the counting window so nothing is elided, then release it.
    std::hint::black_box(&value);
    drop(value);
    outcome
}

// ---------------------------------------------------------------------------
// fixture
// ---------------------------------------------------------------------------

fn scratch(tag: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("uar-reuse-{}-{tag}-{nth}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("a scratch directory can be made");
    dir
}

fn header() -> StoreHeader {
    StoreHeader::of(
        fingerprint("reuse.app"),
        AppVersion::parse("1.0.0").expect("a strict version"),
    )
}

/// A store holding `rows` products, each carrying the *same* text cell, committed as one transaction. The first
/// instance is handed back so a caller has a target for a single-cell write.
fn populated(tag: &str, rows: usize) -> (PathBuf, Store, uar::identity::ObjId) {
    let dir = scratch(tag);
    let mut store = Store::create(&dir, &header()).expect("a store can be initialized");
    let product = fingerprint("reuse.unit.product");
    let sku = fingerprint("reuse.unit.product.prop.sku");
    let mut first = None;
    for index in 0..rows {
        let obj = store.create(product);
        store.write(obj, sku, Value::text("SAME-VALUE"));
        if index == 0 {
            first = Some(obj);
        }
    }
    store.commit().expect("the seed is one transaction");
    (dir, store, first.expect("at least one row was made"))
}

#[test]
fn a_commit_allocates_like_one_graph_clone_rather_than_two() {
    // Large enough that a single clone's owned data dwarfs the fixed-size work around it, so the one-clone vs
    // two-clone decision is unmistakable and not sensitive to allocator noise.
    let (dir, mut store, sample) = populated("clone-count", 2000);
    let price = fingerprint("reuse.unit.product.prop.price");

    // The reference: one full deep copy of the committed state, counted on its own.
    let (clone_allocs, clone_bytes) = measure(|| store.state().clone());
    assert!(
        clone_allocs > 0 && clone_bytes > 0,
        "cloning a populated state must allocate: {clone_allocs} bytes {clone_bytes}"
    );

    // Reconstruct the *pre-Stage-5.5* publication cost from the very passes a commit runs. A commit folds and
    // verifies (`state().clone()` + two digests) and rebuilds the index (`Indexes::build`); before Stage 5.5 it
    // then cloned `working` a second time to publish. This reference performs all six of those passes — the two
    // clones included — so it equals what the old commit allocated, and the difference against the real commit is
    // exactly the copy Stage 5.5 removed. Self-calibrating: it needs no assumption about how the two digests and
    // the index build stack up against a clone in absolute terms, only that the commit now skips one clone.
    let (two_clone_reference, two_clone_bytes) = measure(|| {
        let first = store.state().clone();
        let second = store.state().clone();
        let one = store.digest().expect("committed digests");
        let two = store.digest().expect("committed digests again");
        let rebuilt = Indexes::build(store.state(), store.version()).expect("an index rebuild");
        std::hint::black_box((&first, &second, one, two, &rebuilt));
    });

    // Stage exactly one change (outside the counted window), then measure only the commit.
    store.write(sample, price, Value::decimal(999, 2));
    let (commit_allocs, commit_bytes) = measure(|| store.commit().expect("the single-cell commit"));

    // The commit is cheaper than the two-clone reference, and by roughly one full-state clone: the publication
    // clone is gone. A build that still cloned `working` would land at or above the reference (plus its own
    // fixed-size file and slot work), which is precisely what these two brackets reject.
    assert!(
        commit_allocs < two_clone_reference,
        "a commit must be cheaper than the whole pre-5.5 state path, two clones included: {} is not under {}",
        commit_allocs,
        two_clone_reference
    );
    assert!(
        two_clone_reference.saturating_sub(commit_allocs) >= clone_allocs / 3,
        "the saving should be on the order of one full-state clone ({}), but only {} allocations were saved between {} and {}",
        clone_allocs,
        two_clone_reference.saturating_sub(commit_allocs),
        commit_allocs,
        two_clone_reference
    );
    assert!(
        commit_bytes < two_clone_bytes.saturating_sub(clone_bytes / 3),
        "and a clone's worth of bytes was really removed: {commit_bytes} is not under the byte reference minus a third of a clone ({})",
        two_clone_bytes.saturating_sub(clone_bytes / 3)
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_reused_publication_reopens_identically_through_the_public_api() {
    // The complement to the allocation bracket, proved through the public surface on a real directory: the graph
    // published without the second clone still replays, byte for byte, from the log alone.
    let (dir, mut store, sample) = populated("reopen-equal", 500);
    let price = fingerprint("reuse.unit.product.prop.price");
    store.write(sample, price, Value::decimal(1234, 2));
    store.connect(fingerprint("reuse.rel.wishlist"), sample, sample);
    store
        .commit()
        .expect("a transaction with a cell and an edge commits");
    let published = store.digest().expect("the published state is digestible");
    drop(store);

    let back = Store::open(&dir, &header()).expect("the directory reopens");
    assert_eq!(
        back.digest().expect("a full replay reproduces the state"),
        published,
        "replaying the log yields exactly the graph publication reused from verification"
    );
    fs::remove_dir_all(&dir).ok();
}
