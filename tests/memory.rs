//! Milestone 4 integration: shop's state, made durable and then brought back.
//!
//! # What is being proved
//!
//! [`uar::memory`]'s unit tests are written against hand-built identities and synthetic directories, which
//! is the right way to test a codec. This file tests the claim the milestone actually makes — that *an
//! application's* state survives — so every identity here comes from the compiled `examples/shop.uar`, and
//! every refusal is met through the public [`Store`] surface rather than a helper that reaches inside.
//!
//! Five promises, each with its own test:
//!
//! * **replay** — a directory holds a history, and opening it produces exactly the state that was
//!   committed: the same instances, the same field values, the same edge attributes, and an allocation
//!   counter that has not forgotten what it handed out;
//! * **crash** — an interrupted commit loses that commit and nothing else, an interrupted checkpoint
//!   leaves the previous one alone, and damage inside a frame that was acknowledged *refuses the open*
//!   rather than producing a shorter history;
//! * **authority** — checkpoints bound replay and are disposable, because the newest one that can be
//!   believed is chosen and the refused ones are named, and a checkpoint is never taken from a half-finished
//!   activation. Since 8F the disposal goes through one authority, which will not let the last fallback go and
//!   will not prune a directory it has not just replayed, while the idempotency keys live in the log and so
//!   outlive every frame around them;
//! * **derived data stays derived** — the indexes a restart needs are rebuilt from the state, and the
//!   directory holds a journal plus checkpoints and no cache, no index and no UI tree;
//! * **a migration is a record** — a carried directory differs from the one it started as only by what the log
//!   appended, and a step that cannot be walked appends nothing at all, so the state keeps digesting as it did.
//!
//! §E's integrity checks, §5's steps 5, 8 and 10 and §8E's migration rows are what these map onto. `tests/cli.rs`
//! covers the same ground across two processes; this file covers the byte-level accidents a single process cannot
//! produce.
//!
//! # What this file cannot prove, and says so
//!
//! Shop has bodies and `uar run --state` does commit — `tests/cli.rs` and `tests/lifecycle.rs` prove that path
//! against real directories. What this file deliberately does *not* do is reach the file through a plan: the state
//! here is seeded **through the [`Host`] boundary** — the same methods the engine calls, on the same store the
//! engine will run against. A byte-level accident has to be aimed at a frame whose contents the test knows, and a
//! fixture that could only write what an operation writes could not damage one cell of `product-1` on its own. One
//! test closes the loop the other way: the same plan answers identically on the durable and the transient host,
//! which is what makes `uar run --state` tested code rather than a plausible one.
//!
//! The damage cases are written with the crate's own [`Writer`], [`crc32`] and [`fingerprint`], because a
//! corruption test that used a private helper could corrupt the file in a way no real accident would.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use uar::dependency::{Basis, Entry, Held, Observer, Part};
use uar::diagnostic::code;
use uar::execution::{Caller, Focus, Host, Kind as ExecKind, LiveState, Runtime, Trap};
use uar::identity::{AppVersion, ObjId, SymbolId};
use uar::lifecycle::{Opening, expect, retain, startup};
use uar::memory::codec::MAX_BLOB;
use uar::memory::{
    Audit, Error, Graph, Indexes, Integrity, JOURNAL_FILE, Journal, KEEP_CHECKPOINTS, Kind, Reader,
    Record, Region, STORE_FORMAT, Schema, Scope, Snapshot, Store, StoreHeader, Writer, crc32,
    fingerprint,
};
use uar::value::{Timestamp, Value};

// ---------------------------------------------------------------------------
// fixtures
// ---------------------------------------------------------------------------

/// A scratch directory that removes itself when the test ends.
///
/// These tests write real files — that is the entire subject — so the helper has to clean up or every run
/// leaves a hundred shops behind in the temporary directory.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Scratch {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-memory-{}-{tag}-{nth}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a scratch directory can be made");
        Scratch { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    fn journal(&self) -> PathBuf {
        Store::journal_path(&self.dir)
    }

    /// The log exactly as the file holds it, for a test that is about to damage it.
    fn bytes(&self) -> Vec<u8> {
        fs::read(self.journal()).expect("the store wrote its journal")
    }

    fn set_bytes(&self, bytes: &[u8]) {
        fs::write(self.journal(), bytes).expect("the journal is writable");
    }

    /// Every name the directory holds, sorted — this is how the derived-data claim is checked.
    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.dir)
            .expect("the directory is readable")
            .map(|entry| {
                entry
                    .expect("one readable entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// shop, compiled. The store's identities have to come from a real definition, since [`StoreHeader`] and
/// [`Schema`] exist to be checked against one.
fn shop() -> Runtime {
    let source = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/shop.uar"))
        .expect("the shop example ships with the crate");
    let (artifact, diagnostics) = uar::build_verbose(&source);
    assert!(
        !diagnostics.has_errors(),
        "shop must build: {:?}",
        diagnostics.items()
    );
    let artifact = artifact.expect("an accepted definition produces an artifact");
    Runtime::new(artifact).expect("shop's artifact loads")
}

fn unit(rt: &Runtime, name: &str) -> SymbolId {
    rt.unit(name)
        .unwrap_or_else(|| panic!("'{name}' is not a unit of shop.uar"))
}

fn symbol(rt: &Runtime, path: &str) -> SymbolId {
    rt.symbol(path)
        .unwrap_or_else(|| panic!("'{path}' is not a concept in shop.uar"))
}

fn field(rt: &Runtime, path: &str) -> SymbolId {
    rt.field(path)
        .unwrap_or_else(|| panic!("'{path}' is not a field of shop.uar"))
}

/// The instances the seeded shop holds.
struct Rows {
    mug: ObjId,
    cup: ObjId,
    ann: ObjId,
    bo: ObjId,
    order: ObjId,
    line: ObjId,
}

/// Build the same little shop on any host.
///
/// Generic on purpose. The identical fixture is what lets one test compare the durable store's answer with
/// the transient one's, which is the claim `uar run --state` rests on: if seeding needed two functions, the
/// two hosts would be allowed to differ from the start.
fn seed<H: Host>(rt: &Runtime, host: &mut H) -> Rows {
    let product = unit(rt, "product");
    let customer = unit(rt, "customer");
    let purchase = unit(rt, "purchase");
    let line = unit(rt, "line");
    let bought = symbol(rt, "shop.rel.bought");
    let purchase_line = symbol(rt, "shop.rel.purchase_line");
    let line_product = symbol(rt, "shop.rel.line_product");
    let wishlist = symbol(rt, "shop.rel.wishlist");
    let rank = field(rt, "wishlist.added_rank");

    let mug = host.create(product);
    let cup = host.create(product);
    let ann = host.create(customer);
    let bo = host.create(customer);
    let order = host.create(purchase);
    let mug_line = host.create(line);

    put(rt, host, "product.sku", mug, Value::text("MUG-1"));
    put(rt, host, "product.name", mug, Value::text("Mug"));
    put(rt, host, "product.price", mug, Value::decimal(1250, 2));
    put(rt, host, "product.stock", mug, Value::Int(10));
    put(rt, host, "product.reserved", mug, Value::Int(3));
    put(rt, host, "product.listed", mug, Value::Bool(true));

    put(rt, host, "product.sku", cup, Value::text("CUP-2"));
    put(rt, host, "product.name", cup, Value::text("Cup"));
    put(rt, host, "product.price", cup, Value::decimal(0, 2));
    put(rt, host, "product.stock", cup, Value::Int(0));
    put(rt, host, "product.reserved", cup, Value::Int(0));

    put(rt, host, "customer.display", ann, Value::text("Ann"));
    put(rt, host, "customer.credit", ann, Value::decimal(0, 2));
    put(rt, host, "customer.display", bo, Value::text("Bo"));
    put(rt, host, "customer.credit", bo, Value::decimal(5000, 2));

    put(rt, host, "purchase.reference", order, Value::text("R-1"));
    put(
        rt,
        host,
        "purchase.placed_at",
        order,
        Value::Timestamp(
            Timestamp::parse_iso("2026-12-17T09:30:00Z").expect("a declared timestamp"),
        ),
    );
    put(rt, host, "purchase.paid", order, Value::decimal(1250, 2));

    put(rt, host, "line.position", mug_line, Value::Int(1));
    put(rt, host, "line.quantity", mug_line, Value::Int(1));
    put(
        rt,
        host,
        "line.unit_price",
        mug_line,
        Value::decimal(1250, 2),
    );

    host.connect(bought, ann, order);
    host.connect(purchase_line, order, mug_line);
    host.connect(line_product, mug_line, mug);
    host.connect(wishlist, ann, mug);
    host.write_edge(wishlist, ann, mug, rank, Value::Int(1));

    Rows {
        mug,
        cup,
        ann,
        bo,
        order,
        line: mug_line,
    }
}

fn put<H: Host>(rt: &Runtime, host: &mut H, path: &str, obj: ObjId, value: Value) {
    host.write(obj, field(rt, path), value);
}

/// One shop, one directory, and the verbs every test needs.
struct Shop {
    scratch: Scratch,
    rt: Runtime,
}

impl Shop {
    /// §5 step 5: initialize the memory of an application.
    fn fresh(tag: &str) -> (Shop, Store) {
        let rt = shop();
        let scratch = Scratch::new(tag);
        let store = Store::create(
            scratch.path(),
            &StoreHeader::of(rt.ir.app.id, rt.ir.app.version),
        )
        .expect("a store can be initialized in an empty directory");
        (Shop { scratch, rt }, store)
    }

    /// ...and one committed transaction that built the shop.
    fn seeded(tag: &str) -> (Shop, Store, Rows) {
        let (shop, mut store) = Shop::fresh(tag);
        let rows = seed(&shop.rt, &mut store);
        store.commit().expect("the seed is one transaction");
        (shop, store, rows)
    }

    fn header(&self) -> StoreHeader {
        StoreHeader::of(self.rt.ir.app.id, self.rt.ir.app.version)
    }

    fn schema(&self) -> Schema {
        Schema::of(&self.rt.ir)
    }

    fn try_open(&self) -> Result<Store, Error> {
        Store::open(self.scratch.path(), &self.header())
    }

    fn reopen(&self) -> Store {
        self.try_open()
            .expect("the directory holds a store this build can read")
    }

    fn audit(&self) -> Audit {
        Store::audit(self.scratch.path(), &self.header())
            .expect("a store that opens can be audited")
    }

    fn unit(&self, name: &str) -> SymbolId {
        unit(&self.rt, name)
    }

    fn symbol(&self, path: &str) -> SymbolId {
        symbol(&self.rt, path)
    }

    fn field(&self, path: &str) -> SymbolId {
        field(&self.rt, path)
    }

    /// One field of one instance, asked through the boundary the engine uses.
    fn holds<S: Host>(&self, host: &S, path: &str, obj: ObjId) -> Option<Value> {
        host.field(Focus::Instance(obj), self.field(path))
    }

    /// The rank on Ann's wish for the mug — the one fact in the fixture that lives on an edge.
    fn wished_rank<S: Host>(&self, host: &S, from: ObjId, to: ObjId) -> Option<Value> {
        host.field(
            Focus::Edge {
                relation: self.symbol("shop.rel.wishlist"),
                from,
                to,
            },
            self.field("wishlist.added_rank"),
        )
    }

    fn caller(&self, capability: &str) -> Caller {
        Caller::holding(vec![
            self.rt
                .capability(capability)
                .unwrap_or_else(|| panic!("'{capability}' is not a capability")),
        ])
    }
}

/// A refusal, after proving it reports a code the Memory Engine owns.
///
/// Every failure this file meets goes through here, so a store that started blaming the execution engine
/// for a journal problem fails the test that met it rather than the audit at the end of the file.
fn refuse<T>(outcome: Result<T, Error>, what: &str) -> Error {
    let error = match outcome {
        Err(error) => error,
        Ok(_) => panic!("{what}: expected a refusal and got an answer"),
    };
    assert!(
        code::MEMORY.contains(&error.kind.code()),
        "{what}: reported {}, which is outside the memory band",
        error.kind.code()
    );
    error
}

/// Where the last frame of a log begins, and how long its body is.
///
/// A journal is `magic | (len | body | crc)*`, all little-endian. The length sits at the *front* of its frame,
/// so finding the last transaction means walking them the way the scanner does — and being able to do that is
/// what lets a test reach inside one frame without knowing what a record looks like, which is the difference
/// between damage and a real accident.
fn last_frame(bytes: &[u8]) -> (usize, usize) {
    // The magic is not inside a frame: skipping it is what tells this walk where the first frame starts.
    Reader::new(bytes)
        .u32()
        .expect("a journal opens with its magic");
    let mut at = 4;
    let mut last = None;
    while let Some(len) = Reader::new(&bytes[at..]).u32() {
        let len = usize::try_from(len).expect("a frame length is a file's worth of bytes at most");
        if bytes.len() < at + 4 + len + 4 {
            break;
        }
        last = Some((at, len));
        at += 4 + len + 4;
    }
    last.expect("the log holds at least one frame")
}

// ---------------------------------------------------------------------------
// the store, and who it belongs to
// ---------------------------------------------------------------------------

#[test]
fn a_directory_is_recognized_as_this_application_or_refused() {
    let (shop, store) = Shop::fresh("recognize");
    let header = shop.header();
    assert_eq!(
        header.app, shop.rt.ir.app.id,
        "the store's app is the app's own symbol"
    );
    assert_eq!(header.version, shop.rt.ir.app.version);
    assert_eq!(header.identity_scheme, shop.rt.ir.identity_scheme);
    assert_eq!(store.version(), 0);
    assert!(store.state().is_empty());
    assert!(
        store.is_clean(),
        "an initialized store has no write set to lose"
    );
    assert_eq!(shop.scratch.files(), vec![JOURNAL_FILE.to_string()]);

    // Absence is not a refusal: a directory that contradicts nothing is one to initialize.
    let empty = Scratch::new("recognize-empty");
    Store::matches(empty.path(), &header).expect("an empty directory contradicts nothing");
    let made = Store::open_or_create(empty.path(), &header)
        .expect("and open-or-create makes the store it was asked for");
    assert_eq!(made.version(), 0);
    drop(made);
    // The second call resumes. Creating over a log would destroy a history, which is a decision this
    // function is not allowed to make on the caller's behalf.
    Store::open_or_create(empty.path(), &header)
        .expect("an existing store is opened, not replaced");
    assert_eq!(
        empty.files(),
        vec![JOURNAL_FILE.to_string()],
        "resuming a store writes no new files"
    );
    let error = refuse(
        Store::create(empty.path(), &header),
        "initializing over a log that exists",
    );
    assert_eq!(error.kind, Kind::Unwritable);
    assert_eq!(error.kind.code(), code::MEM_UNWRITABLE);

    // A directory with no journal is not an empty store, and `open` says so rather than initializing one.
    let nothing = Scratch::new("recognize-nothing");
    let error = refuse(
        Store::open(nothing.path(), &header),
        "opening a directory that holds no journal",
    );
    assert_eq!(error.kind, Kind::Unreadable);
    assert_eq!(error.kind.code(), code::MEM_UNREADABLE);

    // And the four ways a directory can be somebody else's, each naming itself.
    for (claim, expect, kind, reported) in [
        (
            "format",
            {
                let mut h = header.clone();
                h.format += 1;
                h
            },
            Kind::FormatUnsupported,
            code::MEM_FORMAT_UNSUPPORTED,
        ),
        (
            "identity scheme",
            {
                let mut h = header.clone();
                h.identity_scheme += 1;
                h
            },
            Kind::SchemeMismatch,
            code::MEM_SCHEME_MISMATCH,
        ),
        (
            "application",
            StoreHeader {
                app: SymbolId(header.app.0 ^ 0x20),
                ..header.clone()
            },
            Kind::AppMismatch,
            code::MEM_APP_MISMATCH,
        ),
        (
            "schema version",
            StoreHeader {
                version: AppVersion::parse("9.9.9").expect("a strict version"),
                ..header.clone()
            },
            Kind::VersionMismatch,
            code::MEM_VERSION_MISMATCH,
        ),
    ] {
        let error = refuse(
            Store::open(store.dir(), &expect),
            &format!("a store whose {claim} is not this one"),
        );
        assert_eq!(error.kind, kind, "{claim} reported {:?}", error.kind);
        assert_eq!(error.kind.code(), reported, "{claim}");
        assert!(error.detail.contains(claim), "{error}");
        assert!(
            error.diagnostic().hint.is_some(),
            "{claim}: a refusal must say what to do about it"
        );
    }
}

#[test]
fn a_foreign_directories_header_is_refused_before_any_record_is_interpreted() {
    // Two applications, one directory each. Pointing shop at the other's store must be a refusal rather
    // than a graph with the wrong meaning — a plausible-looking state that is somebody else's.
    let (shop, store, _) = Shop::seeded("foreign");
    let other = StoreHeader {
        app: SymbolId(shop.header().app.0 ^ 0x01),
        ..shop.header()
    };
    let error = refuse(
        Store::matches(store.dir(), &other),
        "recognizing another application's store",
    );
    assert_eq!(error.kind, Kind::AppMismatch);
    // The refusal is about identity, so it needs no replay: the log is untouched either way.
    let before = shop.scratch.bytes();
    assert!(
        shop.try_open().is_ok(),
        "and this application can still read it"
    );
    assert_eq!(
        shop.scratch.bytes(),
        before,
        "refusing a store writes nothing"
    );
}

// ---------------------------------------------------------------------------
// replay
// ---------------------------------------------------------------------------

#[test]
fn the_committed_state_comes_back_as_the_exact_state_that_was_made() {
    // §5 step 8 and 10 in one claim: the facts, the order, the edge attributes and the allocation counter
    // all survive, because all four are in the log.
    let (shop, store, rows) = Shop::seeded("restart");
    let product = shop.unit("product");
    let bought = shop.symbol("shop.rel.bought");
    let wishlist = shop.symbol("shop.rel.wishlist");
    let made = store.digest().expect("the committed state digests");

    let reopened = shop.reopen();
    assert_eq!(reopened.version(), store.version());
    assert_eq!(reopened.commits(), store.commits());
    assert_eq!(reopened.journal_bytes(), shop.scratch.bytes().len() as u64);
    assert_eq!(
        reopened.digest().expect("and digests again"),
        made,
        "one history, one state: the recovered graph is byte-identical to the committed one"
    );
    assert_eq!(reopened.commits(), 1);
    assert!(
        reopened.recovery().replayed_from_the_beginning(),
        "with no checkpoint, recovery is a replay of the log"
    );

    // Every fact, asked through the same boundary the engine asks through.
    for (obj, path, value) in [
        (rows.mug, "product.sku", Value::text("MUG-1")),
        (rows.mug, "product.name", Value::text("Mug")),
        (rows.mug, "product.price", Value::decimal(1250, 2)),
        (rows.mug, "product.stock", Value::Int(10)),
        (rows.cup, "product.sku", Value::text("CUP-2")),
        (rows.ann, "customer.display", Value::text("Ann")),
        (rows.bo, "customer.credit", Value::decimal(5000, 2)),
        (rows.order, "purchase.reference", Value::text("R-1")),
        (rows.line, "line.unit_price", Value::decimal(1250, 2)),
    ] {
        assert_eq!(shop.holds(&reopened, path, obj), Some(value), "{path}");
    }
    // An optional property nobody wrote is absent rather than empty, and absence survives.
    assert_eq!(
        shop.holds(&reopened, "customer.email", rows.ann),
        Some(Value::Missing),
        "Ann gave no address; the restart does not invent one"
    );
    assert_eq!(
        shop.wished_rank(&reopened, rows.ann, rows.mug),
        Some(Value::Int(1)),
        "an attribute of an edge is as durable as a field of an instance"
    );

    // Membership order and reachability are the state's, not a hash's.
    assert_eq!(reopened.members(product), vec![rows.mug, rows.cup]);
    assert_eq!(reopened.reach(Some(rows.ann), bought), vec![rows.order]);
    assert_eq!(reopened.reach(Some(rows.ann), wishlist), vec![rows.mug]);
    assert_eq!(
        reopened.edges(wishlist),
        vec![(rows.ann, rows.mug)],
        "and an edge comes back with both ends"
    );

    // The allocation mark is authoritative: a sequence already handed out is never handed out again, even
    // though nothing about the surviving instances says it was used.
    let mut durable = reopened;
    assert_eq!(
        durable.create(product),
        ObjId::new(product, 3),
        "a restart that reissued an existing identity would silently merge two rows"
    );
}

#[test]
fn the_log_replays_the_transactions_it_holds_and_no_others() {
    // Replay is a fold in order, not a lookup: cut the file after the second transaction and the state that
    // comes back is the one as of version two.
    let (shop, mut store) = Shop::fresh("replay");
    let product = shop.unit("product");
    let sku = shop.field("product.sku");
    let mut marks: Vec<(u64, u64, usize)> = Vec::new();
    let mut lens: Vec<usize> = Vec::new();
    for nth in 1..=4u64 {
        let made = store.create(product);
        store.write(made, sku, Value::text(format!("S-{nth}")));
        let staged = store.staged().len();
        let version = store.commit().expect("each step is one transaction");
        marks.push((version, store.digest().expect("a state digests"), staged));
        lens.push(shop.scratch.bytes().len());
    }
    let whole = shop.scratch.bytes();
    assert_eq!(marks.len(), 4);
    assert_eq!(store.commits(), 4);

    for (keep, (version, digest, _)) in marks.iter().enumerate() {
        shop.scratch.set_bytes(&whole[..lens[keep]]);
        let partial = shop.reopen();
        assert_eq!(partial.version(), *version, "replaying {keep} transactions");
        assert_eq!(
            partial.digest().expect("a recovered state digests"),
            *digest,
            "replaying {keep} transactions lands on that version's state"
        );
        assert_eq!(partial.members(product).len(), keep + 1);
    }

    shop.scratch.set_bytes(&whole);
    let mut recovered = shop.reopen();
    let recovery = recovered.recovery();
    assert_eq!(recovery.replayed, 4, "every transaction was folded");
    assert_eq!(
        recovery.records,
        marks.iter().map(|(_, _, n)| n).sum::<usize>()
    );
    assert_eq!(recovery.checkpoint, None);
    assert_eq!(recovery.checkpoint_version, 0);
    assert!(recovery.refused.is_empty());
    assert!(recovery.torn.is_none());
    assert!(recovered.verify().is_ok(), "and the store believes itself");
}

#[test]
fn a_refused_call_never_reaches_the_file() {
    // §I's recovery promise, stated for the durable host. The engine restores the store it was handed, so
    // the staged write set dies with the activation and the log is never touched — which is also why
    // `uar run` reports that a trapped call discarded nothing: there was nothing left to discard.
    let (shop, store, rows) = Shop::seeded("refused");
    let digest = store.digest().expect("the seeded shop digests");
    let bytes = shop.scratch.bytes();
    let version = store.version();

    let mut durable = store.clone();
    let trap: Trap = match shop.rt.run(
        "add_stock",
        &[("sku", Value::text("MUG-1")), ("quantity", Value::Int(0))],
        &mut durable,
        &shop.caller("clerk"),
    ) {
        Err(trap) => trap,
        Ok(_) => panic!("quantity 0 is below the declared minimum"),
    };
    assert_eq!(trap.kind, ExecKind::ArgumentType, "{trap}");
    assert_eq!(durable.version(), version, "a refused call took no version");
    assert_eq!(
        durable.digest().expect("and did not change the state"),
        digest
    );
    assert!(
        durable.is_clean(),
        "the activation's write set was undone, not merely uncommitted"
    );
    assert_eq!(
        durable.abort(),
        0,
        "abort is the CLI's second guard, and after a restore it has nothing to discard"
    );
    assert_eq!(
        shop.scratch.bytes(),
        bytes,
        "and the log holds the same bytes"
    );

    // The other half: a write set that was staged and then abandoned. Nothing reaches the file here either,
    // but unlike a trap this one *did* reach the working half, and the read-your-writes behaviour is what
    // makes that correct within the call.
    let mut abandoned = store.clone();
    abandoned.write(rows.mug, shop.field("product.stock"), Value::Int(11));
    assert_eq!(abandoned.staged().len(), 1);
    assert_eq!(
        shop.holds(&abandoned, "product.stock", rows.mug),
        Some(Value::Int(11)),
        "an activation sees its own write"
    );
    assert_eq!(
        shop.holds(&store, "product.stock", rows.mug),
        Some(Value::Int(10)),
        "and another handle on the same directory does not"
    );
    assert_eq!(abandoned.abort(), 1, "the discard reports what it cost");
    assert_eq!(
        shop.holds(&abandoned, "product.stock", rows.mug),
        Some(Value::Int(10)),
        "and after it the state is the committed one"
    );
    assert_eq!(shop.scratch.bytes(), bytes);
    assert_eq!(shop.reopen().digest().expect("recovered"), digest);
}

/// A plan, the arguments typed for it, and how many answers the fixture must return. Named because the
/// assertion list below reads as cases rather than as a tuple a reader has to unpack mentally.
type Case<'a> = (&'a str, Vec<(&'a str, Value)>, usize);

#[test]
fn one_plan_answers_identically_on_the_durable_and_the_transient_host() {
    // The reason `Host` was left alone when the memory engine arrived: the same instruction text, run
    // against a journaled store and against a test's graph, must produce one answer. If this test needed a
    // different plan for each host, `uar run --state` would be running untested code.
    let (shop, store, _) = Shop::seeded("one-meaning");
    let mut live = LiveState::new();
    seed(&shop.rt, &mut live);
    let caller = shop.caller("shopper");
    // The expected figure is the number of answers the plan *returns*, not what it cost to find them:
    // `list_products` lists both products, `product_detail` names one. `Outcome::rows` counts the rows the
    // plan walked, which is a cost, and the equality assertion below is what pins it to the same cost here.
    let cases: Vec<Case<'_>> = vec![
        ("list_products", vec![], 2),
        ("product_detail", vec![("sku", Value::text("MUG-1"))], 1),
    ];
    for (name, args, answers) in cases {
        let mut durable = store.clone();
        let on_store = shop
            .rt
            .run(name, &args, &mut durable, &caller)
            .unwrap_or_else(|trap| panic!("{name} on a journaled store: {trap}"));
        let on_live = shop
            .rt
            .run(name, &args, &mut live, &caller)
            .unwrap_or_else(|trap| panic!("{name} on a transient state: {trap}"));
        assert_eq!(
            on_store, on_live,
            "{name} answered differently on the two hosts"
        );
        assert!(
            !on_store.columns.is_empty(),
            "{name} answered with no output"
        );
        for (field, values) in &on_store.columns {
            assert_eq!(
                values.len(),
                answers,
                "{name} returned {} answers for {} when the fixture holds {answers}",
                values.len(),
                format_args!("{:x}", field.0)
            );
        }
    }
}

#[test]
fn only_a_commit_makes_a_fact_visible_to_the_next_process() {
    // The committed/working split, from outside: a change that was never written down is invisible after a
    // restart, and one that was is certain.
    let (shop, store, rows) = Shop::seeded("visibility");
    let stock = shop.field("product.stock");

    let mut staged = store.clone();
    staged.write(rows.cup, stock, Value::Int(7));
    assert_eq!(
        staged.commits(),
        store.commits(),
        "a write takes no version by itself"
    );
    drop(staged);
    assert_eq!(
        shop.holds(&shop.reopen(), "product.stock", rows.cup),
        Some(Value::Int(0)),
        "an abandoned activation leaves no trace"
    );

    let mut kept = store.clone();
    kept.write(rows.cup, stock, Value::Int(7));
    let version = kept.commit().expect("and a commit returns a version");
    assert_eq!(
        version,
        store.version() + 1,
        "versions are monotonic, never reused"
    );
    assert_eq!(
        shop.holds(&shop.reopen(), "product.stock", rows.cup),
        Some(Value::Int(7)),
        "a committed fact is the next process's present"
    );
    assert_eq!(
        kept.commits(),
        shop.reopen().commits(),
        "and the acknowledged count is the file's, not the handle's"
    );
}

// ---------------------------------------------------------------------------
// crash and damage
// ---------------------------------------------------------------------------

#[test]
fn a_crash_in_the_middle_of_a_commit_loses_that_commit_alone() {
    // The bytes a real commit produced, cut short: exactly what an interrupted write leaves. The frame was
    // never acknowledged, so dropping it is not data loss — keeping it would be the lie.
    let (shop, mut store, _) = Shop::seeded("torn");
    let honest = shop.scratch.bytes();
    let honest_digest = store.digest().expect("the acknowledged state digests");
    let acknowledged = store.version();

    let half = store.create(shop.unit("product"));
    store.write(
        half,
        shop.field("product.name"),
        Value::text("Never finished"),
    );
    store.commit().expect("the transaction completes on disk");
    let frame_start = honest.len();
    let whole = shop.scratch.bytes();
    let frame = &whole[frame_start..];
    let mut cut = honest.clone();
    cut.extend_from_slice(&frame[..frame.len() / 2]);
    assert!(
        cut.len() < whole.len(),
        "the tail is genuinely short of a frame"
    );
    shop.scratch.set_bytes(&cut);

    let recovered = shop.reopen();
    assert_eq!(
        recovered.version(),
        acknowledged,
        "the unfinished commit took no version"
    );
    assert_eq!(
        recovered.digest().expect("and produced no state"),
        honest_digest
    );
    assert_eq!(recovered.commits(), store.commits() - 1);
    let torn = recovered
        .recovery()
        .torn
        .as_deref()
        .expect("the store says what it dropped");
    assert!(torn.contains("remains of a transaction"), "{torn}");
    assert_eq!(
        shop.scratch.bytes().len(),
        honest.len(),
        "the repair is a truncation, done once"
    );
    assert!(
        shop.reopen().recovery().torn.is_none(),
        "and the next start does not report an accident it already fixed"
    );
}

#[test]
fn damage_inside_an_acknowledged_frame_refuses_the_open_rather_than_shortening_history() {
    // A torn tail is a write that never finished. A frame with a length, a body and a checksum that does not
    // match is a committed transaction that has gone bad, and skipping it would silently delete a fact.
    let (shop, store, _) = Shop::seeded("checksum");
    let honest = shop.scratch.bytes();
    let digest = store.digest().expect("the state digests");
    let mut damaged = honest.clone();
    let at = damaged.len() - 6;
    damaged[at] ^= 0xff;
    shop.scratch.set_bytes(&damaged);

    let error = refuse(
        shop.try_open(),
        "a committed frame whose bytes no longer match its checksum",
    );
    assert_eq!(error.kind, Kind::RecordCorrupt);
    assert_eq!(error.kind.code(), code::MEM_RECORD_CORRUPT);
    assert!(error.detail.contains("fails its checksum"), "{error}");
    assert!(error.detail.contains("byte"), "{error}");
    assert_eq!(error.site, "journal");
    // Nothing was repaired on the way out: the same damage refuses again, and the store cannot be
    // initialized over it. A silent skip would be indistinguishable from a caller's rollback.
    let again = refuse(shop.try_open(), "reading the damaged store twice");
    assert_eq!(again.detail, error.detail);
    refuse(
        Store::create(shop.scratch.path(), &shop.header()),
        "initializing over a damaged log",
    );
    assert_eq!(
        shop.scratch.bytes(),
        damaged,
        "and the damaged bytes are still there to diagnose"
    );

    // The honest bytes still recover, which is the point of refusing rather than guessing.
    shop.scratch.set_bytes(&honest);
    assert_eq!(shop.reopen().digest().expect("restored"), digest);
}

#[test]
fn a_frame_that_keeps_its_checksum_and_lies_about_its_records_is_refused_at_the_digest() {
    // Two defences, and the second one exists for the first one's blind spot: a checksum says the bytes
    // arrived, and only a digest says they are the bytes the transaction promised.
    let (shop, _, _) = Shop::seeded("frame-digest");
    let honest = shop.scratch.bytes();
    let (start, len) = last_frame(&honest);
    let mut tampered = honest.clone();
    // Deep inside the payload, clear of the frame's head.
    tampered[start + 4 + len - 3] ^= 0x20;
    let body = start + 4..start + 4 + len;
    let crc = crc32(&tampered[body.clone()]);
    tampered[body.end..].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(
        crc32(&tampered[body]),
        crc,
        "the frame now passes its checksum"
    );
    shop.scratch.set_bytes(&tampered);

    let error = refuse(
        shop.try_open(),
        "a frame whose records contradict the digest they were committed under",
    );
    assert_eq!(error.kind, Kind::DigestMismatch, "the frame said: {error}");
    assert_eq!(error.kind.code(), code::MEM_DIGEST_MISMATCH);
    assert!(
        error.detail.contains("digest its records do not match"),
        "{error}"
    );
}

#[test]
fn two_uncoordinated_writers_are_detected_rather_than_interleaved() {
    // This milestone prevents nothing: a cloned store describes the same file, and if both halves commit,
    // the log ends up claiming one version twice. What the monotonic rule buys is visibility — the next
    // open refuses the splice instead of serving a state that mixes two histories.
    let (shop, mut first, rows) = Shop::seeded("two-writers");
    let mut second = first.clone();
    first.write(rows.mug, shop.field("product.stock"), Value::Int(11));
    first.commit().expect("the first writer commits");
    second.write(rows.cup, shop.field("product.stock"), Value::Int(4));
    second.commit().expect("and so does the second, unaware");
    assert_eq!(
        first.version(),
        second.version(),
        "both believe they are current"
    );

    let error = refuse(
        shop.try_open(),
        "a log with two transactions claiming one version",
    );
    assert_eq!(error.kind, Kind::RecordCorrupt);
    assert!(
        error.detail.contains("follows committed version"),
        "{error}"
    );
}

// ---------------------------------------------------------------------------
// checkpoints
// ---------------------------------------------------------------------------

#[test]
fn a_checkpoint_bounds_replay_without_changing_the_answer() {
    let (shop, mut store, rows) = Shop::seeded("checkpoint");
    let stock = shop.field("product.stock");

    store.write(rows.mug, stock, Value::Int(12));
    store.commit().expect("one transaction");
    let at = store.version();
    let path = store
        .checkpoint()
        .expect("a checkpoint of the committed state");
    assert_eq!(path, Snapshot::path(shop.scratch.path(), at));
    let checkpointed = store.digest().expect("the checkpointed state digests");

    store.write(rows.mug, stock, Value::Int(13));
    store.commit().expect("and one more after it");
    let final_digest = store.digest().expect("the last state digests");
    assert_ne!(final_digest, checkpointed, "so the two are distinguishable");

    let recovered = shop.reopen();
    assert_eq!(recovered.digest().expect("recovered"), final_digest);
    let recovery = recovered.recovery();
    assert_eq!(recovery.checkpoint.as_deref(), Some(path.as_path()));
    assert_eq!(recovery.checkpoint_version, at);
    assert_eq!(
        recovery.replayed, 1,
        "the checkpoint bought one transaction of replay"
    );
    assert!(!recovery.replayed_from_the_beginning());
    assert!(recovery.refused.is_empty());
    assert_eq!(recovery.torn, None);
    assert_eq!(
        shop.holds(&recovered, "product.stock", rows.mug),
        Some(Value::Int(13)),
        "the replay after a checkpoint lands on the same fact"
    );
}

#[test]
fn a_checkpoint_never_carries_a_half_finished_activation() {
    // A checkpoint is the state as of a version, and half an activation is not a version.
    let (shop, mut store, rows) = Shop::seeded("checkpoint-half");
    store.write(rows.mug, shop.field("product.stock"), Value::Int(99));
    assert_eq!(store.staged().len(), 1);
    let path = store
        .checkpoint()
        .expect("the committed half is still worth a checkpoint");

    let checkpoint = Snapshot::read(&path, &shop.header()).expect("and it is readable as itself");
    assert_eq!(
        checkpoint.version,
        store.version(),
        "the checkpoint is of the last version the log proved, not of a later staged one"
    );
    assert_eq!(
        checkpoint
            .graph
            .digest()
            .expect("a checkpoint graph digests"),
        store.state().digest().expect("the committed half digests"),
        "the file holds the committed state and not the working one"
    );
    assert_eq!(
        shop.holds(&checkpoint.graph, "product.stock", rows.mug),
        Some(Value::Int(10)),
        "the staged figure never reached it"
    );
}

#[test]
fn a_lie_in_the_newest_checkpoint_falls_back_to_the_older_one_and_names_itself() {
    // Choosing a stale checkpoint costs a little replay. Choosing a damaged one costs the state, so the
    // newest *valid* file wins and the refusal is reported rather than swallowed.
    let (shop, mut store, rows) = Shop::seeded("checkpoint-lie");
    let stock = shop.field("product.stock");
    let older = store.checkpoint().expect("a first checkpoint");

    store.write(rows.mug, stock, Value::Int(12));
    store
        .commit()
        .expect("one transaction, already covered by no checkpoint");
    let newest = store.checkpoint().expect("a second, newer one");
    let digest = store.digest().expect("the state digests");
    assert_ne!(older, newest);

    // The newest file is what a real accident leaves behind: present, named correctly, and not a checkpoint.
    fs::write(&newest, b"these are not a checkpoint's bytes").expect("the file is writable");
    let recovered = shop.reopen();
    assert_eq!(
        recovered.digest().expect("the state comes back anyway"),
        digest,
        "the older checkpoint plus the log is the whole history"
    );
    let refused = &recovered.recovery().refused;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(
        refused[0].0, newest,
        "and the report names the file it would not believe"
    );
    assert!(
        refused[0].1.contains("not a checkpoint"),
        "{}",
        refused[0].1
    );
    assert_eq!(
        recovered.recovery().checkpoint.as_deref(),
        Some(older.as_path())
    );
    assert_eq!(recovered.recovery().replayed, 1);
}

#[test]
fn a_checkpoint_made_consistent_with_a_lie_is_caught_only_by_replaying_the_whole_log() {
    // The case the offline audit exists for: if the bytes after a checkpoint's own digest are rewritten and
    // the digest restated, the file proves itself and open believes it. Folding every frame is the only way
    // to notice one directory holding two histories — which is exactly what `uar memory` reports.
    let (shop, mut store, rows) = Shop::seeded("checkpoint-forgery");
    let path = store
        .checkpoint()
        .expect("a checkpoint of the whole history so far");
    let honest = store.digest().expect("the honest state digests");

    // Rebuild the file with one field changed and a digest that matches the lie.
    let bytes = fs::read(&path).expect("the checkpoint is on disk");
    let mut src = Reader::new(&bytes);
    let magic = src.u32().expect("a checkpoint begins with its magic");
    let header = src.blob().expect("a checkpoint carries its store header");
    let version = src.u64().expect("and a version");
    let image = src.blob().expect("and a state image");
    let mut graph = Graph::decode(&image).expect("which is a graph");
    Host::write(
        &mut graph,
        rows.mug,
        shop.field("product.sku"),
        Value::text("SOMEONE-ELSE"),
    );
    let forged = graph.encode().expect("the tampered graph encodes");
    let mut span = Writer::new();
    span.raw(&header);
    span.u64(version);
    span.raw(&forged);
    let mut out = Writer::new();
    out.u32(magic);
    out.blob(&header, "test").expect("a header fits a blob");
    out.u64(version);
    out.blob(&forged, "test").expect("a graph fits a blob");
    out.u64(fingerprint(span.bytes()));
    fs::write(&path, out.bytes()).expect("the forged checkpoint is written");

    let opened = shop.reopen();
    assert_eq!(
        opened.digest().expect("the forged state digests"),
        graph.digest().expect("and matches the forgery"),
        "open believes a checkpoint that has proved its own bytes"
    );
    assert_ne!(opened.digest().expect("still"), honest);

    let (_, replay) = Journal::attach(&shop.scratch.journal(), &shop.header())
        .expect("the log itself is untouched by a forged checkpoint");
    let mut whole = Graph::new();
    for frame in &replay.frames {
        whole
            .fold_all(&frame.records)
            .expect("every transaction in the log replays");
    }
    assert_eq!(whole.digest().expect("the folded history digests"), honest);
    assert_ne!(
        whole.digest().expect("again"),
        opened.digest().expect("and disagrees with the checkpoint"),
        "one directory but not one history — the disagreement the audit exists to report"
    );
}

#[test]
fn pruning_keeps_a_fallback_and_leaves_a_store_that_recovers() {
    let (shop, mut store, rows) = Shop::seeded("prune");
    let stock = shop.field("product.stock");
    let mut made = vec![store.checkpoint().expect("a checkpoint at the seed")];
    for nth in 11..13i64 {
        store.write(rows.mug, stock, Value::Int(nth));
        store.commit().expect("a transaction to checkpoint over");
        made.push(store.checkpoint().expect("and a checkpoint of it"));
    }
    let digest = store.digest().expect("the state digests");
    assert_eq!(made.len(), 3);

    // `KEEP_CHECKPOINTS` is a floor rather than a refusal: with one checkpoint there is nothing to fall back
    // to, and a caller who asks for one still gets the recovery point they asked for.
    let removed = store
        .prune(1)
        .expect("asking for fewer than the floor is allowed");
    assert_eq!(removed, 1, "{made:?}");
    assert!(!made[0].exists(), "the oldest went");
    assert!(made[1].exists() && made[2].exists());
    let found = Snapshot::find(shop.scratch.path()).expect("the directory can be listed");
    assert_eq!(found.len(), 2);
    assert_eq!(
        found.first(),
        Some(&made[2]),
        "checkpoints are found newest first, so selection stops at the first one it believes"
    );
    assert_eq!(
        shop.reopen()
            .digest()
            .expect("pruning cannot break recovery"),
        digest
    );
}

#[test]
fn retention_holds_its_floor_and_a_key_outlives_every_frame_around_it() {
    // 8F's row, and a different claim from the test above: `Store::prune` is allowed to prune fewer files than it
    // was asked to, but only the Lifecycle Engine's [`retain`] is allowed to prune *at all* — it audits first, so
    // a directory that would not replay is never a directory that gets smaller. The two numbers a caller needs
    // are both here: the floor it was stopped at, and the key that survived.
    let (shop, mut store, rows) = Shop::seeded("retain");
    let stock = shop.field("product.stock");
    store.write(rows.mug, stock, Value::Int(12));
    store.commit().expect("a transaction to checkpoint over");
    store.checkpoint().expect("a first recovery point");
    store.write(rows.mug, stock, Value::Int(11));
    store.commit().expect("a second transaction");
    store.checkpoint().expect("a second recovery point");
    store.note_executed(Record::executed(
        b"R-7",
        shop.symbol("shop.op.record_purchase"),
        vec![(shop.field("product.sku"), Value::text("MUG-1"))],
        vec![(shop.field("product.price"), Value::decimal(2_500, 2))],
    ));
    store
        .commit()
        .expect("and a request the log met, which is the third transaction");
    store.checkpoint().expect("a third recovery point");
    let digest = store.digest().expect("the state digests");
    let version = store.version();
    let bytes = store.journal_bytes();
    assert_eq!(
        Snapshot::find(shop.scratch.path())
            .expect("the directory lists")
            .len(),
        3,
        "the fixture is worth nothing if it did not build the shape retention exists for"
    );

    // An ask below the floor. The floor is not a refusal but a raising, so the surplus frame does go — and the
    // two newest stay, which is the promise: no ask in this build can leave a store with nothing to fall back to.
    let clamped =
        retain(&mut store, 0).expect("an impossible ask is a clamp rather than a failure");
    assert_eq!((clamped.asked, clamped.floor), (0, KEEP_CHECKPOINTS));
    assert!(
        clamped.clamped(),
        "and the report says which ask was raised"
    );
    assert_eq!(
        (clamped.kept, clamped.removed),
        (KEEP_CHECKPOINTS, 1),
        "the ask became the floor, so one went and the fallback stayed"
    );
    assert_eq!(
        clamped.believed,
        Some(version),
        "recovery still starts at the newest frame, which is the one a floor cannot reach"
    );

    // And at the floor the wall shows: the same ask, or the floor stated plainly, removes nothing.
    let kept = retain(&mut store, 2).expect("a store that replays may be pruned");
    assert!(!kept.clamped(), "this ask was honoured as stated");
    assert_eq!(
        (kept.kept, kept.removed),
        (2, 0),
        "and there was nothing left to take"
    );
    assert_eq!(
        kept.journal_bytes, bytes,
        "retention removed a short cut and not one byte of history"
    );
    drop(store);

    // The proof, from a process that was never there: the same state, reached by replaying more of the log.
    let mut back = shop.reopen();
    assert_eq!(
        back.digest().expect("a pruned store is still a store"),
        digest,
        "the state retention certified is the state the cold open produces"
    );
    assert_eq!(back.digest().expect("as above"), kept.digest);
    assert_eq!(back.journal_bytes(), bytes);
    // And the key: it was never *in* a checkpoint, only in the log, which is why no amount of pruning can make
    // the same request look new. `proven` rebuilds the ledger from the replayed frames, not from a file.
    let proven = back
        .proven(b"R-7")
        .expect("the log is readable")
        .expect("a pruned checkpoint cannot unanswer a request the journal holds");
    assert_eq!(proven.operation, shop.symbol("shop.op.record_purchase"));
    assert_eq!(back.keys().len(), 1, "one request, answered once");
    assert_eq!(
        back.journal_bytes(),
        bytes,
        "and asking it cost the file nothing, before or after the pruning"
    );
}

// ---------------------------------------------------------------------------
// derived data
// ---------------------------------------------------------------------------

#[test]
fn the_derived_answers_are_rebuilt_on_open_and_are_never_written_down() {
    // The distinction the milestone is built on. A restart rebuilds the indexes from the state; it does not
    // restore them from a file, because an opinion about state that comes back as an input to it is how a
    // stale figure outlives the change that should have invalidated it.
    let (shop, mut store, rows) = Shop::seeded("index");
    let bought = shop.symbol("shop.rel.bought");
    store
        .checkpoint()
        .expect("so the directory holds both kinds of file");
    let files = shop.scratch.files();
    assert_eq!(files.len(), 2, "{files:?}");
    assert!(
        files
            .iter()
            .all(|name| name == JOURNAL_FILE || name.starts_with("snapshot-")),
        "a store directory holds its journal and its checkpoints: {files:?}"
    );
    assert!(
        !files
            .iter()
            .any(|name| name.contains("index") || name.contains("cache")),
        "no derived structure is on disk: {files:?}"
    );

    let mut reopened = shop.reopen();
    let indexes = reopened.indexes();
    assert!(indexes.is_current(reopened.version()));
    indexes
        .verify(reopened.state())
        .expect("the rebuilt index describes the recovered state");
    assert_eq!(
        indexes
            .holders(shop.field("product.sku"), &Value::text("MUG-1"))
            .expect("a sku is a legal key"),
        [rows.mug],
        "and a unique lookup works without the definition being involved"
    );
    assert_eq!(indexes.targets(bought, rows.ann), [rows.order]);
    assert_eq!(indexes.sources(bought, rows.order), [rows.ann]);
    assert_eq!(
        indexes.reached_from(rows.ann, bought),
        vec![rows.order],
        "a multi-hop answer is derived from the same edges the state holds"
    );
    assert!(indexes.entries() > 0);
    let (forward, reverse, holders) = indexes.sections();
    assert_eq!(forward + reverse + holders, indexes.entries());
    assert!(
        !Region::journaled().contains(&Indexes::region()),
        "the index's own region says it is not written down"
    );

    // Rebuilding is idempotent, which is what makes "throw it away and compute it again" a repair.
    let again = Indexes::build(reopened.state(), reopened.version()).expect("a rebuild");
    assert_eq!(
        again.digest().expect("which digests"),
        indexes.digest().expect("and matches what the store built")
    );
    assert!(again.verify(reopened.state()).is_ok());

    // The second occupant of the same region, which milestone 6 added. Memory cannot evaluate a derivation — it
    // holds records rather than plans — so an answer arrives from a caller that could, and the store owns it from
    // then on. `verify` is deliberately the one call that proves both halves: a check a caller has to remember
    // to make a second time is a check that gets skipped, and half a region proved is a region reported as sound.
    let stock = shop.field("product.stock");
    assert!(
        reopened.answers().is_empty(),
        "an open rebuilds the indexes and forgets the answers: neither is read back from a file"
    );
    let available = Observer::Derived(shop.field("product.available"));
    let held = Held::instance(rows.mug);
    let mut basis = Basis::new();
    basis.push(Part::cell(stock, rows.mug, Some(Value::Int(10))));
    let log = shop.scratch.bytes();
    reopened
        .note_answer(
            available,
            held,
            Entry::new(Value::Int(7), basis, reopened.version()),
        )
        .expect("an answer at the acknowledged version is welcome");
    assert_eq!(reopened.answers().len(), 1, "and it is held");
    assert_eq!(
        shop.scratch.bytes(),
        log,
        "holding it wrote no byte, which is the same guarantee the index above rests on"
    );
    reopened
        .verify()
        .expect("one call proves both derived structures and the state as well");

    // What the answer was read from moves, and the same call finds it — under the dependency band's code rather
    // than a memory one, because an answer going stale says nothing about the file.
    reopened.write(rows.mug, stock, Value::Int(4));
    reopened
        .commit()
        .expect("a change the answer on file knows nothing about");
    let failure = reopened
        .verify()
        .expect_err("the index was rebuilt at the commit and the answer was not");
    assert!(
        matches!(failure, Integrity::Reactive(_)),
        "a stale answer is the reactive half of the check: {failure:?}"
    );
    assert_eq!(failure.code(), code::DEP_ANSWER_STALE);
    assert!(
        !code::MEMORY.contains(&failure.code()),
        "{} is not a memory code, so a caller cannot mistake it for damage to the file",
        failure.code()
    );
    assert!(
        reopened.answers().is_empty(),
        "the pass drops what it reports, so a second verify has the same answer to make"
    );
    reopened.verify().expect(
        "and once the answer is gone the store is sound again, without anything being healed",
    );
}

#[test]
fn a_stale_index_is_refused_before_it_can_be_believed() {
    // The check runs on every commit and on every open, so an index that has stopped describing the state
    // cannot answer a query.
    let (shop, mut store, rows) = Shop::seeded("stale-index");
    let stale = Indexes::build(store.state(), store.version()).expect("an index of the seed");
    stale
        .verify(store.state())
        .expect("and it agrees while nothing has changed");

    store.connect(shop.symbol("shop.rel.wishlist"), rows.bo, rows.cup);
    store.connect(shop.symbol("shop.rel.wishlist"), rows.bo, rows.mug);
    store
        .commit()
        .expect("a transaction the old index knows nothing about");

    let error = refuse(
        stale.verify(store.state()),
        "an index that has not been rebuilt",
    );
    assert_eq!(error.kind, Kind::IndexDiverged);
    assert_eq!(error.kind.code(), code::MEM_INDEX_DIVERGED);
    assert!(error.detail.contains("links"), "{error}");
    assert_eq!(error.site, "index");
    store
        .indexes()
        .verify(store.state())
        .expect("while the store's own index was rebuilt at the commit");
    assert!(
        shop.reopen().verify().is_ok(),
        "and a fresh open believes itself"
    );
}

// ---------------------------------------------------------------------------
// what the definition authorises
// ---------------------------------------------------------------------------

#[test]
fn the_state_the_application_made_is_the_state_its_definition_authorises() {
    // Recovery is deliberately definition-blind — an audit has to be able to read a store whose schema
    // moved in order to say so — so the pairing happens one level up. This is the check `uar run --state`
    // runs before it executes a single instruction.
    let (shop, store, _) = Shop::seeded("schema");
    let schema = shop.schema();
    store
        .check_against(&schema)
        .expect("shop's own state satisfies shop's own declaration");
    shop.audit()
        .check_against(&schema)
        .expect("and so does the state recovered from the directory alone");
    assert!(schema.declares_unit(shop.unit("product")));
    assert!(schema.declares_relation(shop.symbol("shop.rel.wishlist")));
    assert!(
        !schema
            .field(shop.field("product.sku"))
            .expect("sku is declared")
            .derived,
        "an author-supplied identity is not computed"
    );
    let available = schema
        .field(shop.field("product.available"))
        .expect("available is declared");
    assert!(available.derived, "shop says it is computed");
    let rank = schema
        .field(shop.field("wishlist.added_rank"))
        .expect("an edge attribute is declared too");
    assert_eq!(&*rank.owner_path, "shop.rel.wishlist");
    assert_eq!(rank.owner, shop.symbol("shop.rel.wishlist"));
}

#[test]
fn a_stored_derived_property_refuses_the_store_the_next_time_it_is_open() {
    // The accident this whole subsystem exists to prevent: a cached answer written down as a fact, then
    // restored after a restart as though it were the state that produced it.
    let (shop, mut store, rows) = Shop::seeded("schema-derived");
    store.write(rows.mug, shop.field("product.available"), Value::Int(7));
    store
        .commit()
        .expect("the store will hold what it was told to hold; it has no definition to consult");

    let error = refuse(
        shop.reopen().check_against(&shop.schema()),
        "a state that stores a derived property",
    );
    assert_eq!(error.kind, Kind::DerivedStored);
    assert_eq!(error.kind.code(), code::MEM_DERIVED_STORED);
    assert!(error.detail.contains("no storage"), "{error}");
    assert!(error.detail.contains("available"), "{error}");
    assert!(
        Kind::DerivedStored.is_caller_fault(),
        "the remedy is a definition change or a discard, not a repair tool"
    );
}

#[test]
fn a_value_that_no_longer_fits_its_declaration_is_refused_by_the_declaration() {
    // A schema tightening that shipped with data already written: the store reads it happily, because the
    // value's own shape is self-describing, and the definition is what says it is no longer legal.
    let (shop, mut store, rows) = Shop::seeded("schema-type");
    store.write(rows.mug, shop.field("product.stock"), Value::text("ten"));
    store
        .commit()
        .expect("the log carries text without complaint");

    let error = refuse(
        shop.reopen().check_against(&shop.schema()),
        "a stored value the declaration refuses",
    );
    assert_eq!(error.kind, Kind::TypeRefused);
    assert_eq!(error.kind.code(), code::MEM_TYPE_REFUSED);
    assert!(error.detail.contains("text"), "{error}");
    assert!(
        error.detail.contains("an int") || error.detail.contains("int"),
        "{error}"
    );
}

#[test]
fn a_concept_the_definition_does_not_have_refuses_the_whole_store() {
    // The state carries a unit nobody declared: a renamed concept, a rolled-back migration, or a log
    // copied in from elsewhere. Reading it would mean serving rows no operation can name.
    let (shop, mut store, _) = Shop::seeded("schema-unit");
    let stranger = SymbolId(0xdead_beef_0000_0001);
    store.create(stranger);
    store
        .commit()
        .expect("and the store records the allocation it was asked to make");

    let error = refuse(
        shop.reopen().check_against(&shop.schema()),
        "a state holding a concept the definition dropped",
    );
    assert_eq!(error.kind, Kind::FieldUndeclared);
    assert_eq!(error.kind.code(), code::MEM_FIELD_UNDECLARED);
    assert!(error.detail.contains("does not declare"), "{error}");
    assert!(error.detail.contains(&format!("{stranger:x}")), "{error}");
    // The refusal is about the pair — this directory, this definition — not about the bytes.
    shop.reopen();
}

// ---------------------------------------------------------------------------
// what a store says about itself
// ---------------------------------------------------------------------------

#[test]
fn a_store_reports_the_transactions_that_made_it() {
    // `uar memory` runs this path: read a directory without opening it, and be able to say which commits
    // produced the state, not merely how many there were.
    let (shop, mut store, rows) = Shop::seeded("audit");
    let stock = shop.field("product.stock");
    store.write(rows.mug, stock, Value::Int(12));
    store.commit().expect("a second transaction");
    // An erase that takes edges down with it: the cascade is a fact in the log, not a rule to re-apply.
    store.erase(rows.line);
    let cascaded = store.staged().len();
    store.commit().expect("and a third");

    let audit = shop.audit();
    assert_eq!(audit.header, shop.header());
    assert_eq!(audit.version, store.version());
    assert_eq!(audit.commits, store.commits());
    assert_eq!(audit.commits, 3);
    assert_eq!(audit.records, audit.log.all().count());
    assert_eq!(audit.journal_bytes, shop.scratch.bytes().len() as u64);
    assert_eq!(
        audit.digest().expect("the audited state digests"),
        store.state().digest().expect("so does the open one")
    );
    assert_eq!(
        audit.counts(),
        (
            store.state().objects(),
            store.state().links(),
            store.state().cells(),
            store.state().edge_cells()
        )
    );
    assert_eq!(
        shop.holds(&audit.state, "product.stock", rows.mug),
        Some(Value::Int(12)),
        "the audit reads the state the log produced"
    );
    assert!(
        !audit.state.exists(rows.line),
        "and the erase is in it, with the {} records the cascade made",
        cascaded
    );

    // The window a report prints: the most recent transactions, oldest first, without a caller having to
    // know how long the log is.
    assert_eq!(audit.recent(2).len(), 2);
    assert_eq!(
        audit.recent(2)[1].version,
        audit.version,
        "the newest commit is last"
    );
    assert_eq!(
        audit.recent(99).len(),
        audit.commits,
        "a window wider than the log is the log"
    );
    assert_eq!(audit.recent(0).len(), 0);
    let described: Vec<String> = audit
        .log
        .all()
        .map(|record| record.describe(&shop.rt.ir))
        .collect();
    assert!(
        described.iter().all(|line| !line.is_empty()),
        "{described:?}"
    );
    assert!(
        described.iter().any(|line| line == "create product-1"),
        "{described:?}"
    );
    assert!(
        described
            .iter()
            .any(|line| line.contains("product-1.sku") && line.contains("MUG-1")),
        "{described:?}"
    );
    assert!(
        described.iter().any(|line| line.starts_with("unlink ")),
        "a cascade is visible in the history: {described:?}"
    );
    audit
        .check_against(&shop.schema())
        .expect("and the history the report shows is one the definition authorises");
}

#[test]
fn an_empty_store_and_a_store_with_a_lie_are_both_reported_honestly() {
    // A report is only useful if it distinguishes "nothing happened yet" from "something happened and I do
    // not believe it". Both answers come from the same call.
    let (shop, _) = Shop::fresh("audit-empty");
    let quiet =
        Store::audit(shop.scratch.path(), &shop.header()).expect("an empty store is auditable");
    assert_eq!(quiet.version, 0);
    assert_eq!(quiet.commits, 0);
    assert_eq!(quiet.records, 0);
    assert_eq!(quiet.counts(), (0, 0, 0, 0));
    assert!(quiet.recent(5).is_empty());
    assert!(quiet.recovery.replayed_from_the_beginning());
    assert!(
        quiet.check_against(&shop.schema()).is_ok(),
        "a state with nothing in it contradicts nothing"
    );

    // A directory whose journal is not a journal is damage, and says which promise it broke.
    let wrong = Scratch::new("audit-not-a-journal");
    fs::write(
        Store::journal_path(wrong.path()),
        b"an image file, not a log",
    )
    .expect("the file is writable");
    let error = refuse(
        Store::audit(wrong.path(), &shop.header()),
        "a file that is not a journal",
    );
    assert_eq!(error.kind, Kind::Unreadable);
    assert!(error.detail.contains("not a journal"), "{error}");
}

#[test]
fn the_log_carries_facts_and_nothing_else() {
    // §E's one durability rule, checked against the bytes rather than against the type: whatever a real
    // workflow wrote down, every record in the file belongs to a region the journal is allowed to hold, and
    // nothing derived — an index, a UI tree, a cached figure — ever appears in it.
    let (shop, mut store, rows) = Shop::seeded("regions");
    let wishlist = shop.symbol("shop.rel.wishlist");
    store.write(
        rows.ann,
        shop.field("customer.email"),
        Value::text("ann@example.com"),
    );
    store.commit().expect("an instance fact");
    store.disconnect(wishlist, rows.ann, rows.mug);
    store.commit().expect("a relationship fact");
    store.erase(rows.cup);
    store
        .commit()
        .expect("an erase, with whatever links it took down");
    // Milestone 8 gives the transaction region its occupant. A key is a fact about a *call* rather than about a
    // cell, so it belongs in the log on the same terms as the six above — and the row of the region table that
    // used to say "declared, unoccupied" now has a record a file can be checked against.
    store.note_executed(Record::executed(
        b"R-7",
        shop.symbol("shop.op.record_purchase"),
        vec![(shop.field("product.sku"), Value::text("MUG-1"))],
        vec![(shop.field("product.price"), Value::decimal(2_500, 2))],
    ));
    store
        .commit()
        .expect("a request the log met is durable like any other fact");

    let audit = shop.audit();
    let regions: Vec<Region> = audit.log.all().map(Record::region).collect();
    assert!(regions.len() > 10, "{regions:?}");
    for region in &regions {
        assert!(
            Region::journaled().contains(region),
            "the log carries a {region} record, which is not a fact"
        );
        assert!(
            region.is_authoritative(),
            "the log carries {region}, which is authoritative about nothing"
        );
    }
    assert!(regions.contains(&Region::Object), "{regions:?}");
    assert!(regions.contains(&Region::Relationship), "{regions:?}");
    assert!(
        regions.contains(&Region::Transaction),
        "the transaction region is still a row with nothing in it: {regions:?}"
    );
    let keys: Vec<&Record> = audit
        .log
        .all()
        .filter(|record| matches!(record, Record::Executed { .. }))
        .collect();
    assert_eq!(keys.len(), 1, "one call, written down once");
    for record in keys {
        assert_eq!(record.region(), Region::Transaction, "{record}");
    }
    for region in Region::ALL {
        if !Region::journaled().contains(&region) {
            assert!(
                !regions.contains(&region),
                "{region} is not journaled, and yet a record claims it"
            );
        }
    }
    // Every record also names what it presupposes, which is what makes replay a blind fold: an erase that
    // cascaded is written as the links that went down, so a changed `on_delete` rule cannot rewrite history.
    assert!(
        audit
            .log
            .all()
            .filter(|record| matches!(record, Record::Unlink { .. }))
            .count()
            > 0
    );
    assert_eq!(
        shop.holds(&shop.reopen(), "customer.email", rows.ann),
        Some(Value::text("ann@example.com")),
        "and the state that comes back is the one those records describe"
    );
}

// ---------------------------------------------------------------------------
// a declared migration, at the byte level
// ---------------------------------------------------------------------------
//
// `tests/lifecycle.rs` proves the command line carries a store and says so. This section proves the claim
// §4.5's design rests on, one level down: a migration is a *record*, so the only thing a carried directory
// changes is what the log appends — and a step that cannot be walked appends nothing at all. A state digest is
// the right instrument for that promise, because it covers which field each value sits under (a rename moves
// it) and covers no byte above the records that a header rewrite would have had to touch.

fn at(text: &str) -> AppVersion {
    AppVersion::parse(text).expect("a version these examples state")
}

/// shop at 0.2.0, with its `migrations` block rewritten by `edit` before it compiles.
///
/// Edited as JSON rather than as text, so a row states the declaration it is testing rather than a span of
/// characters that breaks whenever the example is reformatted.
fn shop_v2(edit: impl FnOnce(&mut serde_json::Value)) -> Runtime {
    let mut document: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/shop_v2.uar"))
            .expect("the v2 example ships with the crate"),
    )
    .expect("the v2 example is one JSON document");
    edit(&mut document);
    let (artifact, diagnostics) = uar::build_verbose(&document.to_string());
    assert!(
        !diagnostics.has_errors(),
        "a migration row has to compile to reach the engine that judges it: {:?}",
        diagnostics.items()
    );
    Runtime::new(artifact.expect("an accepted definition produces an artifact"))
        .expect("and the artifact loads")
}

#[test]
fn a_declared_step_appends_the_move_and_changes_nothing_else() {
    // The rename `product.stock` → `product.stock_on_hand` over the fullest state this file keeps: two
    // products, customers, a purchase with its lines, and an edge attribute. A property rename touches cells,
    // so everything else here is a control — and `ObjId` embeds the unit symbol, which is why the instances
    // come through as the same numbers rather than as copies.
    let (shop, store, rows) = Shop::seeded("step");
    let digest = store.digest().expect("the seeded shop digests");
    let (objects, links, edge_cells) = (
        store.state().objects(),
        store.state().links(),
        store.state().edge_cells(),
    );
    drop(store);

    let v2 = shop_v2(|_| {});
    let opened = startup(&v2.ir, shop.scratch.path(), Opening::ACT)
        .expect("the step is declared, walkable and offered by a command that acts");
    assert_eq!(opened.word(), "migrated");

    let after = opened.store().state();
    assert_eq!(after.objects(), objects, "a rename moves cells, not rows");
    assert_eq!(after.links(), links, "…and touches no edge");
    assert_eq!(after.edge_cells(), edge_cells, "…or any edge's attributes");
    assert!(
        after.exists(rows.mug) && after.exists(rows.ann) && after.exists(rows.line),
        "the instances are the ones the old definition minted, identities included"
    );
    let held = Focus::Instance(rows.mug);
    assert_eq!(
        opened
            .store()
            .field(held, field(&v2, "product.stock_on_hand")),
        Some(Value::Int(10)),
        "the value is the one that was stored, arriving under the new name"
    );
    assert_eq!(
        opened.store().field(held, shop.field("product.stock")),
        Some(Value::Missing),
        "and the old name holds nothing at all now"
    );
    assert_eq!(
        opened.store().field(held, field(&v2, "product.reserved")),
        Some(Value::Int(3)),
        "a field the step says nothing about is its own answer"
    );

    // Two answers about one version, because they are two questions: where the store was created, which the
    // header still states, and where its records reached, which is what a caller opens it at.
    let audit = Store::audit(shop.scratch.path(), &expect(&v2.ir))
        .expect("the carried store audits under the definition that carried it");
    assert_eq!(audit.migrations, vec![(at("0.1.0"), at("0.2.0"))]);
    assert_eq!(audit.carried_by(), 1, "one transaction moved it");
    assert_eq!(audit.reached, at("0.2.0"));
    assert_eq!(
        audit.header.version,
        at("0.1.0"),
        "the header still says where the store was created, because nothing rewrote it"
    );
    assert_eq!(
        Journal::read_header(&shop.scratch.journal())
            .expect("the header frame parses")
            .version,
        at("0.1.0"),
        "…which the file itself confirms"
    );
    assert_ne!(
        audit.digest().expect("the migrated state digests"),
        digest,
        "a digest covers which field a value sits under, so an honest rename moves it"
    );

    // The older build is now the one that cannot claim the directory, and the state it is refused over is
    // exactly the state it wrote.
    let stale = startup(&shop.rt.ir, shop.scratch.path(), Opening::ACT)
        .expect_err("a carried store is at a version the definition that made it does not reach");
    assert_eq!(stale.code(), code::MEM_VERSION_MISMATCH);

    // `migrated` is a verdict about one step and not a permanent condition of the file: the next opening folds
    // the record, needs nothing, and writes nothing.
    let again =
        startup(&v2.ir, shop.scratch.path(), Opening::ACT).expect("the step already happened");
    assert_eq!(again.word(), "current");
    let settled = shop.scratch.bytes();
    drop(again);
    assert_eq!(
        shop.scratch.bytes(),
        settled,
        "an opening that needed no migration appended a frame"
    );
}

#[test]
fn a_step_that_cannot_be_walked_costs_the_state_nothing_at_all() {
    // §8E's failed-migration row, measured the way only this file can measure it. The refusal happens *after*
    // the walk: the step is legal to declare, the alias table accepts it, the store is opened and every
    // instance is visited — and only the end-of-transaction authorisation check notices that a cell the step
    // never named is left holding a field this version does not declare. A partial migration would be visible
    // here as a changed digest, an extra frame, or a store that no longer replays.
    let (shop, store, rows) = Shop::seeded("step-refused");
    let digest = store.digest().expect("the seeded shop digests");
    let bytes = shop.scratch.bytes();
    drop(store);

    let silent = shop_v2(|document| {
        document["migrations"] =
            serde_json::json!([{ "from": "0.1.0", "to": "0.2.0", "renames": [] }]);
    });
    let refused = startup(&silent.ir, shop.scratch.path(), Opening::ACT)
        .expect_err("a step that names no rename cannot authorise the cell the state still holds");
    assert_eq!(refused.code(), code::LIF_MIGRATION_INCOMPLETE);

    assert_eq!(
        shop.scratch.bytes(),
        bytes,
        "a refused migration left no byte of the log different"
    );
    let reopened = shop.reopen();
    assert_eq!(
        reopened.digest().expect("the old store still digests"),
        digest,
        "…and the state is the one the old definition wrote"
    );
    let audit = shop.audit();
    assert!(audit.migrations.is_empty(), "no upgrade reached the file");
    assert_eq!(audit.carried_by(), 0);
    assert_eq!(
        audit.reached, audit.header.version,
        "so the effective version is still the created one"
    );
    assert_eq!(
        shop.holds(&reopened, "product.stock", rows.mug),
        Some(Value::Int(10)),
        "and the value the step wanted to move is still under the name the state was written with"
    );
}

// ---------------------------------------------------------------------------
// the band
// ---------------------------------------------------------------------------

#[test]
fn every_reserved_memory_code_fires_from_a_store_operation() {
    // `code.rs` reserves `UAR030`–`UAR045` and promises this file triggers each one. The band is also
    // audited from the other end: no scenario may report a code that belongs to another subsystem, and the
    // list must be one contiguous run of runtime codes — a store that blamed the execution engine for a
    // journal problem would send a person to the wrong directory.
    let mut fired: Vec<(&'static str, Error)> = Vec::new();

    // UAR030: there is nothing at the path to read.
    let quiet = Scratch::new("band-unreadable");
    fired.push((
        code::MEM_UNREADABLE,
        Store::open(
            quiet.path(),
            &StoreHeader::of(SymbolId(1), AppVersion::parse("1.0.0").unwrap()),
        )
        .expect_err("a directory with no journal is not a store"),
    ));

    // UAR031: the log could not be created, because a log is already there.
    let (shop, store) = Shop::fresh("band-unwritable");
    fired.push((
        code::MEM_UNWRITABLE,
        Store::create(store.dir(), &shop.header())
            .expect_err("initializing over an existing history is refused, not done"),
    ));

    // UAR032 to UAR035: the four ways a directory is not this application's state.
    let header = shop.header();
    for (reserved, fielded) in [
        (
            code::MEM_FORMAT_UNSUPPORTED,
            StoreHeader {
                format: STORE_FORMAT + 1,
                ..header.clone()
            },
        ),
        (
            code::MEM_SCHEME_MISMATCH,
            StoreHeader {
                identity_scheme: header.identity_scheme + 1,
                ..header.clone()
            },
        ),
        (
            code::MEM_APP_MISMATCH,
            StoreHeader {
                app: SymbolId(header.app.0 ^ 0x02),
                ..header.clone()
            },
        ),
        (
            code::MEM_VERSION_MISMATCH,
            StoreHeader {
                version: AppVersion::parse("0.2.0").expect("a strict version"),
                ..header.clone()
            },
        ),
    ] {
        fired.push((
            reserved,
            Store::open(store.dir(), &fielded).expect_err("a store that is not this one"),
        ));
    }

    // UAR036: a committed frame that no longer matches its own checksum.
    let (shop, _, _) = Shop::seeded("band-corrupt");
    let honest = shop.scratch.bytes();
    let (start, len) = last_frame(&honest);
    let mut damaged = honest.clone();
    damaged[start + 4 + len / 2] ^= 0x01;
    shop.scratch.set_bytes(&damaged);
    fired.push((
        code::MEM_RECORD_CORRUPT,
        shop.try_open()
            .expect_err("damage inside an acknowledged frame"),
    ));

    // UAR037: absence is the removal of a cell, never a stored value. A damaged log cannot be attached to,
    // so this one goes to a directory the previous scenario did not touch.
    let (shop, _, _) = Shop::seeded("band-unencodable");
    let (mut journal, _) = Journal::attach(&shop.scratch.journal(), &shop.header())
        .expect("the log is readable as a log");
    fired.push((
        code::MEM_VALUE_UNENCODABLE,
        journal
            .commit(&[Record::set(
                Scope::Instance {
                    obj: ObjId::new(SymbolId(1), 1),
                    field: SymbolId(2),
                },
                Value::Missing,
            )])
            .expect_err("a frame cannot carry nothing as a value"),
    ));

    // UAR038: a field the definition being recovered against never declared.
    let (shop, mut store, _) = Shop::seeded("band-undeclared");
    store.create(SymbolId(0x0000_1337_0000_0001));
    store.commit().expect("the store journals what it is told");
    fired.push((
        code::MEM_FIELD_UNDECLARED,
        store
            .check_against(&shop.schema())
            .expect_err("the definition refuses a concept it does not have"),
    ));

    // UAR039: a derived property, stored.
    let (shop, mut store, rows) = Shop::seeded("band-derived");
    store.write(rows.mug, shop.field("product.available"), Value::Int(7));
    store
        .commit()
        .expect("the store has no definition to consult");
    fired.push((
        code::MEM_DERIVED_STORED,
        store
            .check_against(&shop.schema())
            .expect_err("a cached answer is not a fact"),
    ));

    // UAR040: two records minting one identity, which is a spliced log or a lost commit boundary. The log
    // accepts them happily — only replay can tell that the second one is not a new fact.
    let (shop, _, _) = Shop::seeded("band-identity");
    let (mut journal, _) =
        Journal::attach(&shop.scratch.journal(), &shop.header()).expect("the log is a log");
    let made = ObjId::new(shop.unit("product"), 9);
    journal
        .commit(&[Record::create(made), Record::create(made)])
        .expect("a frame is written whatever it says");
    fired.push((
        code::MEM_IDENTITY_REUSED,
        shop.try_open()
            .expect_err("and replay refuses the second create"),
    ));

    // UAR041: a fact about an instance this state never held.
    let (shop, _, _) = Shop::seeded("band-dangling");
    let (mut journal, _) = Journal::attach(&shop.scratch.journal(), &shop.header())
        .expect("and the log accepts the frame");
    journal
        .commit(&[Record::erase(ObjId::new(shop.unit("product"), 77))])
        .expect("recovery is the thing that will refuse it, not the writer");
    fired.push((
        code::MEM_EDGE_DANGLING,
        shop.try_open()
            .expect_err("replay refuses a fact about nothing"),
    ));

    // UAR042: a frame that proves its bytes and not their meaning.
    let (shop, _, _) = Shop::seeded("band-digest");
    let honest = shop.scratch.bytes();
    let (start, len) = last_frame(&honest);
    let mut tampered = honest.clone();
    tampered[start + 4 + len - 2] ^= 0x40;
    let body = start + 4..start + 4 + len;
    let crc = crc32(&tampered[body.clone()]);
    tampered[body.end..].copy_from_slice(&crc.to_le_bytes());
    shop.scratch.set_bytes(&tampered);
    fired.push((
        code::MEM_DIGEST_MISMATCH,
        shop.try_open()
            .expect_err("a frame whose records do not match its digest"),
    ));

    // UAR043: a stored value that no longer satisfies its declaration.
    let (shop, mut store, rows) = Shop::seeded("band-type");
    store.write(rows.mug, shop.field("product.stock"), Value::text("ten"));
    store.commit().expect("the log carries it");
    fired.push((
        code::MEM_TYPE_REFUSED,
        store
            .check_against(&shop.schema())
            .expect_err("the definition does not"),
    ));

    // UAR044: a derived answer that has stopped describing the state.
    let (shop, mut store, rows) = Shop::seeded("band-index");
    let stale = Indexes::build(store.state(), store.version()).expect("an index of the seed");
    store.connect(shop.symbol("shop.rel.wishlist"), rows.bo, rows.cup);
    store
        .commit()
        .expect("a transaction it knows nothing about");
    fired.push((
        code::MEM_INDEX_DIVERGED,
        stale
            .verify(store.state())
            .expect_err("and the stale index is caught before it answers"),
    ));

    // UAR045: one value past what the format carries.
    let (shop, _, _) = Shop::seeded("band-large");
    let (mut journal, _) = Journal::attach(&shop.scratch.journal(), &shop.header())
        .expect("the log is open for writing");
    let before = shop.scratch.bytes().len();
    fired.push((
        code::MEM_RECORD_TOO_LARGE,
        journal
            .commit(&[Record::set(
                Scope::Instance {
                    obj: ObjId::new(shop.unit("product"), 1),
                    field: shop.field("product.name"),
                },
                Value::text("x".repeat(MAX_BLOB + 1)),
            )])
            .expect_err("a field the size of a log cannot be written"),
    ));
    assert_eq!(
        shop.scratch.bytes().len(),
        before,
        "a transaction refused for its size never reaches the file"
    );

    // ---- the audit, from both ends ----
    for (reserved, error) in &fired {
        assert_eq!(
            error.kind.code(),
            *reserved,
            "the scenario written for {reserved} reported {}",
            error.kind.code()
        );
        assert!(
            code::MEMORY.contains(&error.kind.code()),
            "{reserved} is not a memory code"
        );
        assert!(
            !code::EXECUTION.contains(&error.kind.code()),
            "{reserved} belongs to the execution engine"
        );
        assert!(code::is_runtime(error.kind.code()), "{reserved}");
        assert!(
            code::ALL.contains(&error.kind.code()),
            "{reserved} is reported but not listed in `ALL`"
        );
        assert!(
            !error.diagnostic().hint.unwrap_or_default().is_empty(),
            "{reserved}: a refusal must say what to do about it"
        );
    }
    let warnings = [code::MEM_LOGIC_CHANGED];
    for warning in warnings {
        assert!(
            code::MEMORY.contains(&warning),
            "{warning} is not a memory code"
        );
    }
    let untriggered: Vec<&'static str> = code::MEMORY
        .iter()
        .copied()
        .filter(|code| !fired.iter().any(|(fired, _)| fired == code))
        .filter(|code| !warnings.contains(code))
        .collect();
    assert!(
        untriggered.is_empty(),
        "reserved memory codes no store operation ever reports: {untriggered:?}"
    );
    // The one exemption, stated rather than assumed. `UAR046` is a warning about a definition fingerprint, which
    // the memory engine has nothing to compute it from — it holds records and no IR — so it is fired by whoever
    // holds both, and `tests/cli.rs` is where that scenario lives. Listing it as a code this suite cannot fire
    // keeps the audit at 100% of the codes that *are* the store's.
    let foreign: Vec<&'static str> = fired
        .iter()
        .map(|(_, error)| error.kind.code())
        .filter(|code| !code::MEMORY.contains(code))
        .collect();
    assert!(
        foreign.is_empty(),
        "a store reported a code from outside the memory band: {foreign:?}"
    );
    assert_eq!(
        fired.len() + warnings.len(),
        code::MEMORY.len(),
        "one scenario per reserved code, the warnings counted apart, and a scenario that fires two codes is \
         two scenarios"
    );
    // The band is contiguous and in order, so a new failure mode cannot be parked in somebody else's range. The
    // one warning belongs to the end of it rather than to the middle: `UAR030`–`UAR045` are refusals the store
    // itself reaches, and `UAR046` is the one code in the band a caller may proceed past.
    let mut numbers: Vec<u32> = fired
        .iter()
        .map(|(code, _)| code)
        .chain(warnings.iter())
        .map(|code| {
            code.trim_start_matches("UAR")
                .parse()
                .expect("digits after UAR")
        })
        .collect();
    numbers.sort_unstable();
    assert_eq!(
        numbers,
        (30..=46).collect::<Vec<u32>>(),
        "the memory band is UAR030 to UAR046 with no gaps"
    );
    assert!(
        code::MEMORY.windows(2).all(|pair| pair[0] < pair[1]),
        "the band is listed in code order"
    );
    // And the two halves of the actor split, which is what a report routes on.
    for kind in [
        Kind::AppMismatch,
        Kind::VersionMismatch,
        Kind::FieldUndeclared,
        Kind::DerivedStored,
        Kind::TypeRefused,
        Kind::ValueUnencodable,
        Kind::RecordTooLarge,
    ] {
        assert!(
            kind.is_caller_fault(),
            "{kind:?} can be fixed by asking again"
        );
    }
    for kind in [
        Kind::Unreadable,
        Kind::Unwritable,
        Kind::FormatUnsupported,
        Kind::SchemeMismatch,
        Kind::RecordCorrupt,
        Kind::IdentityReused,
        Kind::Dangling,
        Kind::DigestMismatch,
        Kind::IndexDiverged,
    ] {
        assert!(
            !kind.is_caller_fault(),
            "{kind:?} means the bytes or the build, not the caller"
        );
    }
}
