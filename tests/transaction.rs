//! Milestone 5, from outside the crate: a write set becomes the state only when the log agrees with it.
//!
//! # What is being proved
//!
//! `src/transaction/`'s unit tests are written against synthetic stores and hand-built transcripts, which is the
//! right way to test a state machine. This file tests the claim the milestone makes about *an application*: that
//! a call runs against a real store, what it was answered is remembered, and a commit the log cannot vouch for
//! is refused before a byte is appended. Every identity here comes from the compiled `examples/shop.uar`, every
//! write set is staged through the [`Host`] boundary the engine uses, and every refusal is met through the
//! public [`Transaction`] surface rather than a helper that reaches inside.
//!
//! Five promises, each with its own test:
//!
//! * **the bracket is the plan's** — `TX.BEGIN`/`TX.COMMIT` reach the read set from a compiled command's plan,
//!   a query's plan emits neither, and a write set with no bracket is refused before the log is consulted;
//! * **the transcript is the read set** — what an activation was answered becomes facts without a second pass
//!   over the state, sets are kept as one digest each, and conclusions are counted apart from answers;
//! * **the chain is durable** — transactions committed through a window are replayed by a cold process as the
//!   same chain of beliefs, so `isolation::history` accepts the log a commit produced;
//! * **the version decides and the read set explains** — a loser is refused with the facts that moved named
//!   from the definition's own paths, and a loser that read nothing is refused just as correctly;
//! * **nothing is written on the refusing path** — a torn tail, a restored backup, a spliced frame, a frame
//!   that lies about its own records and a missing file each leave the log byte-identical, and each reports
//!   under the band that owns it: the transaction's for a decision, the memory engine's for a file;
//! * **one request happens once** — a key claimed against `record_purchase` is answered from the log on a retry,
//!   after a restart and across two handles, and a key handed a second meaning is refused under `UAR055`.
//!
//! # What this file cannot prove, and says so
//!
//! Most write sets below are staged **through the [`Host`] boundary** — the same methods the engine calls — because
//! a race scenario needs the exact cells to move, and a body moves whatever its author wrote. Where the subject is
//! a *call* rather than a cell — the bracket, the transcript, the key — the write set comes from running
//! `examples/shop.uar`'s own body, so the records are the compiler's and not the test's. What is *not* claimed is
//! that `uar run --state` loses a race today; `tests/cli.rs` covers what the coordinator can reach across
//! processes, and this file covers the races and byte-level accidents a single process cannot produce.
//!
//! The damaged-log cases are written with the crate's own [`Writer`], [`crc32`] and [`Record`], because a test
//! that fabricated a frame with a private helper could invent a file no real accident produces.
//!
//! One limit is asserted rather than quietly omitted. The commit's gate compares the file's *length*, so damage
//! that does not grow the log — a frame edited in place, its checksum repaired — passes the gate and is caught
//! by the next open, which reads every byte. `a_log_the_memory_engine_cannot_read...` proves both halves, since
//! a file that claimed the probe saw everything would be describing a design this is not.
//!
//! [`Host`]: uar::execution::Host
//! [`Transaction`]: uar::transaction::Transaction
//! [`isolation::history`]: uar::transaction::isolation::history

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use uar::definition::ir::OperationIr;
use uar::dependency::{Basis, Change, Delta, Entry, Held, Kind as DependencyKind, Observer, Part};
use uar::diagnostic::{Loc, code};
use uar::execution::{Caller, Focus, Host, Runtime, Trace};
use uar::identity::{ObjId, SymbolId};
use uar::memory::{
    Error as StoreError, JOURNAL_FILE, Record, Schema, Scope, Store, StoreHeader, Writer, crc32,
    fingerprint,
};
use uar::transaction::isolation;
use uar::transaction::observed::Source;
use uar::transaction::{
    Claim, Error, Failure, Head, Kind, Movement, Observation, Phase, Promise, Receipt, Standing,
    Transaction, Verdict,
};
use uar::value::{Timestamp, Value};

// ---------------------------------------------------------------------------
// fixtures
// ---------------------------------------------------------------------------

/// A scratch directory that removes itself when the test ends.
///
/// Every test here writes a real journal, because the subject is a file two writers share.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Scratch {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-txint-{}-{tag}-{nth}", std::process::id()));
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

    /// The log exactly as the file holds it — the thing every refusal here is about.
    fn bytes(&self) -> Vec<u8> {
        fs::read(self.journal()).expect("the store wrote its journal")
    }

    fn set_bytes(&self, bytes: &[u8]) {
        fs::write(self.journal(), bytes).expect("the journal is writable");
    }

    /// What the directory holds. A refusal that leaves a store alone must not have added a file to it.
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

/// shop, compiled. The identities a transaction reasons about have to come from a real definition, since the
/// read set names the facts it recorded out of the same schema the store was authorised against.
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

/// The instances the seeded shop holds.
struct Rows {
    mug: ObjId,
    cup: ObjId,
    ann: ObjId,
}

/// The little shop every scenario starts from, built through the boundary the engine uses.
fn seed(rt: &Runtime, host: &mut impl Host) -> Rows {
    let product = rt.unit("product").expect("shop declares a product");
    let customer = rt.unit("customer").expect("shop declares a customer");
    let wishlist = rt
        .symbol("shop.rel.wishlist")
        .expect("shop declares a wishlist");
    let sku = rt.field("product.sku").expect("stock is declared");
    let name = rt.field("product.name").expect("name is declared");
    let price = rt.field("product.price").expect("price is declared");
    let stock = rt.field("product.stock").expect("stock is declared");
    let reserved = rt.field("product.reserved").expect("reserved is declared");
    let display = rt.field("customer.display").expect("display is declared");

    let mug = host.create(product);
    let cup = host.create(product);
    let ann = host.create(customer);
    host.write(mug, sku, Value::text("MUG-1"));
    host.write(mug, name, Value::text("Mug"));
    host.write(mug, price, Value::decimal(1250, 2));
    host.write(mug, stock, Value::Int(10));
    host.write(mug, reserved, Value::Int(3));
    host.write(cup, sku, Value::text("CUP-2"));
    host.write(cup, name, Value::text("Cup"));
    host.write(cup, price, Value::decimal(750, 2));
    host.write(cup, reserved, Value::Int(1));
    host.write(cup, stock, Value::Int(4));
    host.write(ann, display, Value::text("Ann"));
    host.connect(wishlist, ann, mug);

    Rows { mug, cup, ann }
}

/// One shop, one directory, and the verbs every scenario needs.
struct Fixture {
    scratch: Scratch,
    rt: Runtime,
    rows: Rows,
}

impl Fixture {
    /// An initialized store with one committed transaction that built the shop — the state a first reader
    /// believes, and the one a second writer will collide with.
    fn seeded(tag: &str) -> (Fixture, Store) {
        let rt = shop();
        let scratch = Scratch::new(tag);
        let mut store = Store::create(
            scratch.path(),
            &StoreHeader::of(rt.ir.app.id, rt.ir.app.version),
        )
        .expect("a store can be initialized in an empty directory");
        let rows = seed(&rt, &mut store);
        store.commit().expect("the seed is one transaction");
        (Fixture { scratch, rt, rows }, store)
    }

    fn header(&self) -> StoreHeader {
        StoreHeader::of(self.rt.ir.app.id, self.rt.ir.app.version)
    }

    fn schema(&self) -> Schema {
        Schema::of(&self.rt.ir)
    }

    fn reopen(&self) -> Store {
        Store::open(self.scratch.path(), &self.header())
            .expect("the directory holds a store this build can read")
    }

    fn unit(&self, name: &str) -> SymbolId {
        self.rt
            .unit(name)
            .unwrap_or_else(|| panic!("'{name}' is not a unit of shop.uar"))
    }

    fn symbol(&self, path: &str) -> SymbolId {
        self.rt
            .symbol(path)
            .unwrap_or_else(|| panic!("'{path}' is not a concept in shop.uar"))
    }

    fn field(&self, path: &str) -> SymbolId {
        self.rt
            .field(path)
            .unwrap_or_else(|| panic!("'{path}' is not a field of shop.uar"))
    }

    fn caller(&self, capability: &str) -> Caller {
        Caller::holding(vec![
            self.rt
                .capability(capability)
                .unwrap_or_else(|| panic!("'{capability}' is not a capability")),
        ])
    }

    /// A declared operation, so that the identities a scenario reasons about are the definition's rather than a
    /// path this file guessed.
    fn operation(&self, name: &str) -> &OperationIr {
        self.rt
            .ir
            .operation_by_name(name)
            .unwrap_or_else(|| panic!("'{name}' is not an operation of shop.uar"))
    }

    /// The path behind an identity, for a refusal that has to be readable.
    ///
    /// [`Transaction::claim`] is handed this instead of the definition, because the transaction engine holds
    /// symbols and no meanings: a caller told that `0x3b1f…` already had the key cannot act on it, and a lower
    /// engine may be asked, never told.
    fn naming(&self) -> impl Fn(SymbolId) -> String + '_ {
        move |id| self.rt.ir.symbol_path(id).to_string()
    }

    /// What the store answers for one cell, as the engine would record it. Read sets are built from answers,
    /// never from a value the test hoped for, or a conflict could be reported against a fact nobody was told.
    fn saw(&self, store: &Store, path: &str, obj: ObjId) -> Trace {
        let field = self.field(path);
        Trace::field(
            Focus::Instance(obj),
            field,
            store.field(Focus::Instance(obj), field),
        )
    }

    /// The bracket a command's own plan retires. Used only where the test is about the *write set* rather than
    /// about where the bracket came from — which `a_compiled_command_brackets_its_write_set` settles separately.
    fn bracket(&self) -> Vec<Trace> {
        vec![Trace::Began, Trace::Decided]
    }

    /// Stage one product's new stock as this window's transaction.
    fn restock(&self, store: &mut Store, tx: &mut Transaction, obj: ObjId, count: i64) {
        store.write(obj, self.field("product.stock"), Value::Int(count));
        tx.absorb(&self.bracket());
    }
}

/// A refusal, after proving it reports a code the Transaction Engine owns.
///
/// Every failed decision in this file goes through here, so a window that started blaming the memory engine for
/// a conflict fails the test that met it rather than the audit at the end of the file.
fn refuse<T>(outcome: Result<T, Error>, what: &str) -> Error {
    let error = match outcome {
        Err(error) => error,
        Ok(_) => panic!("{what}: expected a refusal and got an answer"),
    };
    assert!(
        code::TRANSACTION.contains(&error.kind.code()),
        "{what}: reported {}, which is outside the transaction band",
        error.kind.code()
    );
    error
}

/// The same claim for a commit, whose failure has three possible authors.
///
/// A transaction that was *decided* about is what these scenarios are about, so a store failure arriving here
/// means the test asked the wrong question of the file rather than that the log disagreed with the window. A
/// dependency failure would be the same accident one engine further along: no commit here has a cached answer to
/// lose, and none of them may claim one.
fn refused(failure: Failure, what: &str) -> Error {
    match failure {
        Failure::Refused(error) => {
            assert!(
                code::TRANSACTION.contains(&error.kind.code()),
                "{what}: reported {}, which is outside the transaction band",
                error.kind.code()
            );
            error
        }
        Failure::Store(error) => panic!(
            "{what}: the memory engine answered ({}, {}), but a decision was asked for",
            error.kind.code(),
            error.detail
        ),
        Failure::Reactive(error) => panic!(
            "{what}: the dependency engine answered ({}, {}), but a decision was asked for",
            error.kind.code(),
            error.detail
        ),
    }
}

/// The failure of a call the memory engine, not the transaction engine, owns: a file it cannot believe, rather
/// than a decision it refused to make.
fn store_refuse<T>(outcome: Result<T, StoreError>, what: &str) -> StoreError {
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

/// The failure of a commit that could not be decided, because the log could not be read.
fn store_refused(failure: Failure, what: &str) -> StoreError {
    match failure {
        Failure::Store(error) => {
            assert!(
                code::MEMORY.contains(&error.kind.code()),
                "{what}: reported {}, which is outside the memory band",
                error.kind.code()
            );
            error
        }
        Failure::Refused(error) => panic!(
            "{what}: the transaction engine decided ({}) about a file it cannot read",
            error.kind.code()
        ),
        Failure::Reactive(error) => panic!(
            "{what}: the dependency engine refused ({}) a question about a file, which it does not own",
            error.kind.code()
        ),
    }
}

/// Receipts carry the pair that defines every later conflict, so a test can say what it believes was written
/// without unpacking the struct at every call site.
fn pair(receipt: &Receipt) -> (u64, u64) {
    (receipt.believed, receipt.version)
}

/// One `record_purchase`, spelled the way each of the two boundaries wants it.
///
/// [`Runtime::run`](uar::execution::Runtime::run) binds arguments by the names the author wrote, while a key
/// record stores them as the identities the definition declared. Carrying both is the point: a scenario that
/// translated first and asserted afterwards would be proving its own translation rather than the log's agreement
/// with the request, and "the same call" is exactly where the two spellings can quietly part.
struct Sale {
    operation: SymbolId,
    total: SymbolId,
    quantity: i64,
    named: Vec<(String, Value)>,
    identified: Vec<(SymbolId, Value)>,
}

/// The value one declared argument of `record_purchase` is handed in every scenario here.
fn argument(name: &str, reference: &str, quantity: i64) -> Value {
    match name {
        "reference" => Value::text(reference),
        "sku" => Value::text("MUG-1"),
        "quantity" => Value::Int(quantity),
        // The same instant every time, so that a scenario about two requests under one key can only be about the
        // pair the author meant to change.
        _ => Value::Timestamp(Timestamp::from_micros(1_700_000_000_000_000)),
    }
}

impl Sale {
    /// Selling `quantity` mugs under reference — and key — `R-7`.
    fn new(shop: &Fixture, quantity: i64) -> Sale {
        Sale::under(shop, "R-7", quantity)
    }

    /// The same sale under another reference, for a scenario that needs a second request the unique index on
    /// `purchase.reference` will not mistake for the first.
    fn under(shop: &Fixture, reference: &str, quantity: i64) -> Sale {
        let declared = shop.operation("record_purchase");
        // Both spellings are read out of the declaration's own order. An operation field's identity carries its
        // position, which is precisely the sort of detail a fixture must not have to know: guessing a path here
        // would test the test.
        let pairs: Vec<(&str, SymbolId, Value)> = declared
            .inputs
            .iter()
            .map(|input| {
                (
                    &*input.name,
                    input.id,
                    argument(&input.name, reference, quantity),
                )
            })
            .collect();
        Sale {
            operation: declared.id,
            total: declared
                .outputs
                .first()
                .expect("record_purchase answers with a total")
                .id,
            quantity,
            named: pairs
                .iter()
                .map(|(name, _, value)| ((*name).to_string(), value.clone()))
                .collect(),
            identified: pairs
                .into_iter()
                .map(|(_, id, value)| (id, value))
                .collect(),
        }
    }

    /// The arguments as the engine takes them: a change of spelling, not of request.
    fn borrowed(&self) -> Vec<(&str, Value)> {
        self.named
            .iter()
            .map(|(name, value)| (&**name, value.clone()))
            .collect()
    }

    /// The receipt this sale answers with, at the price the seed gave the mug.
    fn receipt(&self) -> (SymbolId, Value) {
        (
            self.total,
            Value::decimal(1_250 * i128::from(self.quantity), 2),
        )
    }
}

/// Run a sale inside a window that has claimed a key: the activation stages on the store the window will commit,
/// its transcript becomes the read set, and what it answered becomes the key record's outputs.
///
/// This is the coordinator's order — claim, run, hand back, commit — and the order is the design. A claim after
/// the run would let a replayed call execute before anyone knew it was a replay; handing the outputs back after
/// the commit would journal a key with nothing beneath it.
fn sell(
    shop: &Fixture,
    store: &mut Store,
    window: &mut Transaction,
    sale: &Sale,
) -> Vec<(SymbolId, Value)> {
    let outcome = shop
        .rt
        .run(
            "record_purchase",
            &sale.borrowed(),
            &mut *store,
            &shop.caller("clerk"),
        )
        .expect("the mug has seven available, and a sale asks for fewer");
    window.absorb(&outcome.trace);
    // One entry per declared output. A command that returned several rows under one name returns them as a list,
    // because a list is what a `(symbol, value)` pair can hold: a replayed receipt owes the caller the figure it
    // originally gave, not a count of the rows that produced it.
    let outputs: Vec<(SymbolId, Value)> = outcome
        .columns
        .iter()
        .map(|(field, values)| {
            (
                *field,
                if values.len() == 1 {
                    values[0].clone()
                } else {
                    Value::List(values.iter().cloned().collect())
                },
            )
        })
        .collect();
    window
        .executed(outputs.clone())
        .expect("this window claimed the key the call ran under");
    outputs
}

// ---------------------------------------------------------------------------
// the bracket, and the transcript
// ---------------------------------------------------------------------------

#[test]
fn a_compiled_command_brackets_its_write_set_and_a_query_does_not() {
    // §5's whole gate rests on this: a write set is attributable to an activation because the plan said
    // TX.BEGIN and TX.COMMIT. Both halves come out of `examples/shop.uar` compiled and run, so the bracket is
    // the definition's claim and not one the test handed over.
    let (shop, store) = Fixture::seeded("bracket");
    let schema = shop.schema();
    let stock = shop.field("product.stock");

    // A query: it reads, it answers, and it retires neither marker.
    let mut query = Transaction::open(&store);
    let outcome = shop
        .rt
        .run(
            "list_products",
            &[],
            &mut shop.reopen(),
            &shop.caller("shopper"),
        )
        .expect("list_products runs for a shopper");
    assert!(
        !outcome.trace.is_empty(),
        "the plan reads the shelf, so it has a transcript"
    );
    assert!(
        !outcome.trace.iter().any(Trace::is_mark),
        "a query's plan carries no transaction frame: {:?}",
        outcome.trace
    );
    query.absorb(&outcome.trace);
    assert!(!query.reads().is_empty(), "and its reads are still facts");

    // Give that query a write set and the gate refuses it before the log is asked anything.
    let mut store = shop.reopen();
    store.write(shop.rows.mug, stock, Value::Int(11));
    let failure = query
        .commit(&mut store, Some(&schema))
        .expect_err("nothing opened this write set as a transaction");
    let error = refused(failure, "a command's records with a query's transcript");
    assert_eq!(error.kind, Kind::NotOpen);
    assert_eq!(error.kind.code(), code::TX_NOT_OPEN);
    assert!(error.detail.contains("TX.BEGIN"), "{error}");
    assert_eq!(error.site, "transaction");
    assert_eq!(
        store.version(),
        1,
        "the log was never consulted, so it was never written"
    );

    // A command's plan, same call shape, unlocks the identical write set.
    let mut store = shop.reopen();
    let mut command = Transaction::open(&store);
    let outcome = shop
        .rt
        .run(
            "add_stock",
            &[("sku", Value::text("MUG-1")), ("quantity", Value::Int(5))],
            &mut store,
            &shop.caller("clerk"),
        )
        .expect("add_stock runs for a clerk");
    let marks: Vec<&str> = outcome
        .trace
        .iter()
        .filter(|event| event.is_mark())
        .map(|event| match event {
            Trace::Began => "begin",
            Trace::Decided => "commit",
            _ => "other",
        })
        .collect();
    assert_eq!(
        marks,
        vec!["begin", "commit"],
        "the plan brackets its own decision point"
    );
    command.absorb(&outcome.trace);
    store.write(shop.rows.mug, stock, Value::Int(11));
    let receipt = command
        .commit(&mut store, Some(&schema))
        .expect("the write set belongs to a transaction the definition declared");
    assert_eq!(pair(&receipt), (1, 2));
    assert!(receipt.wrote());
    // Two records, one cell: `add_stock` states a body as of milestone 8A, so the activation itself staged a
    // write for the mug's stock, and the line above stages a second one for the same cell. The store maps the
    // records it wrote, which is why the delta holds one change where the window holds two records.
    assert_eq!(receipt.records, 2);
    assert_eq!(
        receipt.changes.len(),
        1,
        "both records moved the one cell this command writes: {:?}",
        receipt.changes
    );
    assert!(
        receipt.reads > 0,
        "the command read the shelf before deciding: {receipt:?}"
    );
    assert_eq!(
        shop.reopen().field(Focus::Instance(shop.rows.mug), stock),
        Some(Value::Int(11)),
        "and the next process sees it"
    );
}

#[test]
fn an_activations_transcript_becomes_a_read_set_without_a_second_pass() {
    // The two subsystems meet in exactly one function, and this is the claim it exists for: everything the
    // store answered is in the read set, once each, and nothing the engine computed for itself is mistaken
    // for an answer.
    let (shop, store) = Fixture::seeded("transcript");
    let mut window = Transaction::open(&store);
    let outcome = shop
        .rt
        .run(
            "list_products",
            &[],
            &mut shop.reopen(),
            &shop.caller("shopper"),
        )
        .expect("the query runs");
    window.absorb(&outcome.trace);

    let events = outcome
        .trace
        .iter()
        .filter(|event| !event.is_mark())
        .count();
    assert!(events > 0, "the plan answered something");
    assert!(
        window.reads().len() <= events,
        "the read set deduplicates, so it cannot outgrow the transcript"
    );
    assert_eq!(
        window.reads().len(),
        window.reads().authoritative_reads() + window.reads().derived_reads(),
        "every fact is attributed to one region"
    );
    // A real scan of a real unit is one fact, however many rows it covered.
    let scans: Vec<&Observation> = window
        .reads()
        .facts()
        .filter(|fact| matches!(fact, Observation::Members { .. }))
        .collect();
    assert!(
        !scans.is_empty(),
        "list_products reads unit:product, which the plan scans"
    );
    for fact in scans {
        let Observation::Members { saw, digest, .. } = fact else {
            unreachable!()
        };
        assert_eq!(
            *saw, 2,
            "the seed put two products on the shelf, un-narrowed"
        );
        assert_ne!(*digest, 0, "and the set is carried as a digest");
    }
    // Absorbing the same transcript again changes nothing, which is what lets a coordinator hand over both a
    // plan's markers and a derivation's reads without double-counting the state.
    let before = window.reads().len();
    window.absorb(&outcome.trace);
    assert_eq!(window.reads().len(), before);
}

#[test]
fn a_conclusion_is_recorded_as_a_conclusion_because_the_log_cannot_be_compared_to_it() {
    // `available` is derived. A read set that recorded it as an answer would have the commit re-read a cell the
    // state never stored, so the distinction has to survive the transcript, the digest and the comparison.
    let (shop, store) = Fixture::seeded("derived");
    let available = shop.field("product.available");
    let mut window = Transaction::open(&store);
    window.absorb(&[
        shop.saw(&store, "product.stock", shop.rows.mug),
        Trace::computed(Focus::Instance(shop.rows.mug), available, Value::Int(7)),
    ]);
    assert_eq!(window.reads().len(), 2);
    assert_eq!(window.reads().derived_reads(), 1);
    assert_eq!(window.reads().authoritative_reads(), 1);
    let sources: Vec<Source> = window
        .reads()
        .cells()
        .map(|(_, _, _, source)| source)
        .collect();
    assert!(sources.contains(&Source::Derived), "{sources:?}");
    assert!(sources.contains(&Source::Authoritative), "{sources:?}");

    // And the refusal path leaves the conclusion alone: the mug's stock moved, so the cell is named, while
    // `available` — which no stored fact answers — is not. A report that named it would claim a race on a
    // value the state never held.
    let mut winner = shop.reopen();
    let mut rival = Transaction::open(&winner);
    shop.restock(&mut winner, &mut rival, shop.rows.mug, 20);
    rival
        .commit(&mut winner, Some(&shop.schema()))
        .expect("the other writer commits first");

    let verdict = window
        .judge(&store, Some(&shop.schema()))
        .expect("the log is readable, so the question is answered as a verdict");
    let Verdict::Superseded { head, moved } = verdict else {
        panic!("the log outgrew this window's belief")
    };
    assert_eq!(head.version, 2);
    assert_eq!(head.expects, Some(1));
    assert_eq!(moved.len(), 1, "{moved:?}");
    let Movement::Cell {
        field, was, now, ..
    } = &moved[0]
    else {
        panic!("a cell was read, so a cell moved: {:?}", moved[0])
    };
    assert!(field.contains("stock"), "{field}");
    assert_eq!(was.as_ref(), Some(&Value::Int(10)));
    assert_eq!(now.as_ref(), Some(&Value::Int(20)));
    assert_eq!(window.conflicts(), 1, "the derived answer is not counted");
}

#[test]
fn a_query_through_a_window_takes_no_version_and_leaves_the_log_byte_identical() {
    // A read-only call runs through the same window as a command, so it must not claim a place in the sequence:
    // an empty write set appends no frame, and the file the next process opens is the one this one read.
    let (shop, mut store) = Fixture::seeded("idle");
    let honest = shop.scratch.bytes();
    let mut window = Transaction::open(&store);
    let outcome = shop
        .rt
        .run(
            "product_detail",
            &[("sku", Value::text("MUG-1"))],
            &mut store,
            &shop.caller("shopper"),
        )
        .expect("the detail query runs");
    window.absorb(&outcome.trace);
    let receipt = window
        .commit(&mut store, Some(&shop.schema()))
        .expect("a call that wrote nothing is a legal, empty transaction");
    assert!(!receipt.wrote());
    assert_eq!(receipt.records, 0);
    assert_eq!(receipt.frame_bytes, 0);
    assert_eq!(receipt.version, receipt.believed, "no version was taken");
    assert!(receipt.reads > 0, "the call read, and the report says so");
    assert_eq!(shop.scratch.bytes(), honest, "and nothing reached the file");
    assert_eq!(store.commits(), 1);
}

// ---------------------------------------------------------------------------
// the chain, and who may extend it
// ---------------------------------------------------------------------------

#[test]
fn a_chain_of_transactions_survives_as_a_chain_the_next_process_can_audit() {
    // §5's promise about durability is not "the records are there" — milestone 4 proved that — but "the log can
    // still say which transaction read which state". A cold process re-derives the sequence from the frames
    // alone, which is what makes a later conflict decidable by anybody who was not present.
    let (shop, mut store) = Fixture::seeded("chain");
    let product = shop.unit("product");
    let sku = shop.field("product.sku");
    let stock = shop.field("product.stock");
    let schema = shop.schema();
    let mut bytes = store.journal_bytes();
    let mut believed = Vec::new();

    for nth in 0..3u64 {
        let mut window = Transaction::open(&store);
        // A fact the decision is reasoned from, taken from the store's own answer.
        window.absorb(&[shop.saw(&store, "product.stock", shop.rows.mug)]);
        let made = store.create(product);
        store.write(made, sku, Value::text(format!("NEW-{}", nth + 1)));
        store.write(made, stock, Value::Int(nth as i64 + 1));
        window.absorb(&shop.bracket());
        let receipt = window
            .commit(&mut store, Some(&schema))
            .expect("one writer, in order, on a log nobody else has touched");
        assert_eq!(receipt.believed + 1, receipt.version);
        assert_eq!(receipt.records, 3, "a create and two cells");
        // The read set belongs to one transaction, not to the process: this window was told about the mug's
        // stock and nothing else. The products its predecessors created are in the state without being in the
        // window, which is exactly why the *version* is what a commit is defended by.
        assert_eq!(receipt.reads, 1, "{receipt:?}");
        assert_eq!(
            receipt.derived, 0,
            "a stored cell was read, not a computed one"
        );
        bytes += receipt.frame_bytes as u64;
        assert_eq!(
            store.journal_bytes(),
            bytes,
            "a receipt's byte count is the frame the log gained, not an estimate"
        );
        assert_eq!(
            shop.scratch.bytes().len() as u64,
            bytes,
            "and the file agrees"
        );
        believed.push(pair(&receipt));
    }

    assert_eq!(
        believed,
        vec![(1, 2), (2, 3), (3, 4)],
        "each transaction names the version it read from and the one it produced"
    );

    let reopened = shop.reopen();
    assert_eq!(reopened.version(), 4);
    assert_eq!(reopened.commits(), 4);
    assert_eq!(
        reopened.digest().expect("the recovered state digests"),
        store.digest().expect("and so does the one that wrote it")
    );
    assert_eq!(reopened.members(product).len(), 5, "the seed plus three");

    // The audit is a second process with no memory of the commits, reading only what the frames say.
    let audit = Store::audit(shop.scratch.path(), &shop.header())
        .expect("the directory is readable without being opened for writing");
    let promises = isolation::history(&audit.log.frames)
        .expect("a log one writer produced believes the version before it, every time");
    assert_eq!(
        promises,
        (1..=4u64)
            .map(|version| Promise {
                version,
                expects: version - 1,
            })
            .collect::<Vec<Promise>>()
    );
}

#[test]
fn two_writers_on_one_directory_and_only_the_first_of_them_moves_the_log() {
    // Nothing here takes a lock, so the accident is ordinary rather than exotic: two handles, one version, two
    // intentions. The design's answer is that the loser is told *before* a byte is appended, and is told which
    // of its facts the log no longer agrees with.
    let (shop, _) = Fixture::seeded("race");
    let schema = shop.schema();
    let mug = shop.rows.mug;
    let mut mine = shop.reopen();
    let mut theirs = shop.reopen();
    assert_eq!(mine.version(), theirs.version());

    // Both read the mug's stock at version 1, and both bracket their own write set.
    let mut window = Transaction::open(&mine);
    window.absorb(&[shop.saw(&mine, "product.stock", mug)]);
    let mut rival = Transaction::open(&theirs);
    shop.restock(&mut theirs, &mut rival, mug, 30);
    rival
        .commit(&mut theirs, Some(&schema))
        .expect("the first to append wins by being first");
    let after_winner = shop.scratch.bytes();

    shop.restock(&mut mine, &mut window, mug, 11);
    let failure = window
        .commit(&mut mine, Some(&schema))
        .expect_err("and this one would overwrite a change it never saw");
    let error = refused(failure, "a write reasoned from a superseded version");
    assert_eq!(error.kind, Kind::VersionConflict);
    assert_eq!(error.kind.code(), code::TX_VERSION_CONFLICT);
    assert!(error.kind.is_caller_fault(), "asking again can work");
    assert!(error.detail.contains("read version 1"), "{error}");
    assert!(error.detail.contains("holds 2"), "{error}");
    assert!(error.detail.contains("1 record(s)"), "{error}");
    assert_eq!(window.phase(), Phase::Refused);

    // The refusal wrote nothing, anywhere: not to the file, not to the loser's own half.
    assert_eq!(shop.scratch.bytes(), after_winner);
    assert_eq!(
        mine.version(),
        1,
        "the loser's handle never learned about the win"
    );
    assert_eq!(
        mine.staged().len(),
        1,
        "its record is still staged, awaiting a discard"
    );
    assert_eq!(theirs.version(), 2);

    // What the read set was for: the sentence a person can act on, named out of the definition.
    assert_eq!(window.conflicts(), 1);
    let movements: Vec<String> = window.movements().iter().map(Movement::to_string).collect();
    assert_eq!(movements.len(), 1, "{movements:?}");
    let moved = &movements[0];
    assert!(moved.contains("stock"), "{moved}");
    assert!(moved.contains("10"), "{moved}");
    assert!(moved.contains("30"), "{moved}");

    // A refused belief is not handed back: committing twice would append a frame the log already denied.
    let again = refused(
        window
            .commit(&mut mine, Some(&schema))
            .expect_err("a refused transaction gets no second frame"),
        "committing a transaction that was already refused",
    );
    assert_eq!(again.kind, Kind::NotOpen);
    assert_eq!(again.kind.code(), code::TX_NOT_OPEN);
    assert_eq!(
        window.phase(),
        Phase::Refused,
        "and asking did not undo the refusal"
    );
    assert_eq!(shop.scratch.bytes(), after_winner);
}

#[test]
fn a_transaction_that_read_nothing_is_refused_on_the_version_alone() {
    // Instance identities come from the store's history rather than from any read, so a write set can be
    // correctly refused with an empty explanation. This is the case a report must not present as "nothing was
    // stale", and the reason the version decides while the read set only explains.
    let (shop, _) = Fixture::seeded("blind");
    let schema = shop.schema();
    let product = shop.unit("product");
    let sku = shop.field("product.sku");
    let mut mine = shop.reopen();
    let mut theirs = shop.reopen();

    let mut rival = Transaction::open(&theirs);
    shop.restock(&mut theirs, &mut rival, shop.rows.mug, 30);
    rival
        .commit(&mut theirs, Some(&schema))
        .expect("the other writer takes version 2");

    let mut window = Transaction::open(&mine);
    let made = mine.create(product);
    mine.write(made, sku, Value::text("NEW-1"));
    window.absorb(&shop.bracket());
    let error = refused(
        window
            .commit(&mut mine, Some(&schema))
            .expect_err("a create collides just as hard as a write"),
        "a transaction that claimed no facts",
    );
    assert_eq!(error.kind, Kind::VersionConflict);
    assert!(window.reads().is_empty());
    assert!(
        window.movements().is_empty(),
        "nothing was claimed, so nothing can be shown stale"
    );
    assert_eq!(
        window.conflicts(),
        0,
        "and a conflict count of zero is not evidence that committing is safe"
    );
    assert!(
        error.detail.contains("2 record(s)"),
        "the create and the cell are the transaction, and the refusal counts them: {error}"
    );
}

#[test]
fn a_uniqueness_promise_is_defended_against_the_transaction_that_broke_it() {
    // A unique value is the hardest lost update: two callers each check "nobody holds this", each see nobody,
    // and both write. `promise_unique` records the check as a fact about the *committed* state, so the second
    // one's commit is refused on the predicate rather than on a hope.
    let (shop, first) = Fixture::seeded("unique");
    let schema = shop.schema();
    let sku = shop.field("product.sku");
    let product = shop.unit("product");
    let claimed = Value::text("ONE-OF-A-KIND");

    let mut mine = Transaction::open(&first);
    let mut theirs = Transaction::open(&shop.reopen());
    mine.promise_unique(&first, sku, &claimed)
        .expect("the index answers for a field the definition makes unique");
    theirs
        .promise_unique(&first, sku, &claimed)
        .expect("and answers the same way for the other handle");
    for window in [&mine, &theirs] {
        let Observation::Holders { saw, value, .. } = window
            .reads()
            .facts()
            .next()
            .expect("one promise was recorded")
        else {
            panic!("a predicate read was recorded as something else");
        };
        assert_eq!(*value, claimed);
        assert_eq!(*saw, 0, "neither of them has written it yet");
    }

    // The first claims it.
    let mut mine_store = first;
    let made = mine_store.create(product);
    mine_store.write(made, sku, claimed.clone());
    mine_store.write(made, shop.field("product.stock"), Value::Int(1));
    mine.absorb(&shop.bracket());
    mine.commit(&mut mine_store, Some(&schema))
        .expect("nothing held the value, and nothing else has written since");

    // The second is refused, and the refusal names the promise rather than a cell.
    let mut theirs_store = shop.reopen();
    let other = theirs_store.create(product);
    theirs_store.write(other, sku, claimed.clone());
    theirs_store.write(other, shop.field("product.stock"), Value::Int(2));
    theirs.absorb(&shop.bracket());
    let error = refused(
        theirs
            .commit(&mut theirs_store, Some(&schema))
            .expect_err("the value is taken by a transaction this one never read"),
        "a second claim on one unique value",
    );
    assert_eq!(error.kind, Kind::VersionConflict);
    assert_eq!(theirs.conflicts(), 1);
    let Movement::Holders {
        field,
        value,
        was,
        now,
        ..
    } = &theirs.movements()[0]
    else {
        panic!(
            "a predicate was claimed and a predicate moved: {:?}",
            theirs.movements()
        )
    };
    assert!(field.contains("sku"), "{field}");
    assert_eq!(*value, claimed);
    assert_eq!(*was, 0);
    assert_eq!(*now, 1);
    let rendered = theirs.movements()[0].to_string();
    assert!(
        rendered.contains("held by 0 instance") && rendered.contains("held by 1"),
        "{rendered}"
    );
    assert!(rendered.contains("ONE-OF-A-KIND"), "{rendered}");
}

#[test]
fn losing_costs_a_discard_and_the_retry_is_built_on_what_the_log_now_holds() {
    // The hint on a conflict says to re-read and run again. This test walks that remedy end to end, and checks
    // the thing the whole milestone is for: the winner's change is still there afterwards.
    let (shop, _) = Fixture::seeded("retry");
    let schema = shop.schema();
    let mug = shop.rows.mug;
    let cup = shop.rows.cup;
    let mut winner = shop.reopen();
    let mut loser = shop.reopen();

    let mut first = Transaction::open(&winner);
    shop.restock(&mut winner, &mut first, cup, 8);
    first
        .commit(&mut winner, Some(&schema))
        .expect("one product's stock moves");

    let mut second = Transaction::open(&loser);
    second.absorb(&[shop.saw(&loser, "product.stock", mug)]);
    shop.restock(&mut loser, &mut second, mug, 11);
    refused(
        second
            .commit(&mut loser, Some(&schema))
            .expect_err("the other product's stock was reasoned from an old version"),
        "a lost race",
    );

    // The remedy, proved rather than asserted: the discard returns the handle to the version it read.
    assert_eq!(
        second
            .rollback(&mut loser)
            .expect("nothing of this reached the log"),
        1,
        "one record was thrown away"
    );
    assert_eq!(second.phase(), Phase::RolledBack);
    assert!(loser.is_clean());
    assert_eq!(loser.version(), 1);
    assert_eq!(shop.scratch.files(), vec![JOURNAL_FILE.to_string()]);

    let mut again = shop.reopen();
    assert_eq!(
        again.version(),
        2,
        "a fresh handle is what a fresh process is"
    );
    let mut third = Transaction::open(&again);
    third.absorb(&[
        shop.saw(&again, "product.stock", mug),
        shop.saw(&again, "product.stock", cup),
    ]);
    shop.restock(&mut again, &mut third, mug, 11);
    let receipt = third
        .commit(&mut again, Some(&schema))
        .expect("this one believes the version the log holds");
    assert_eq!(pair(&receipt), (2, 3));

    let state = shop.reopen();
    assert_eq!(
        state.field(Focus::Instance(mug), shop.field("product.stock")),
        Some(Value::Int(11)),
        "the loser's intention, applied"
    );
    assert_eq!(
        state.field(Focus::Instance(cup), shop.field("product.stock")),
        Some(Value::Int(8)),
        "and the winner's work is still there, which is the whole point"
    );
    assert_eq!(
        third.conflicts(),
        0,
        "nothing the retry read had moved against it"
    );
}

#[test]
fn a_set_read_as_a_count_is_refused_when_the_set_moves() {
    // Three of the read set's shapes are not cells: a unit's members, a relation's reach and a relation's edges
    // are each kept as one (count, digest) pair, because a transaction standing on *these are the products* is
    // refused by a new product whether or not it ever saw the identities. The rival below moves all three and
    // touches no cell this window read, so a comparison that only knew cells would have called this commit safe.
    let (shop, mut store) = Fixture::seeded("sets");
    let schema = shop.schema();
    let product = shop.unit("product");
    let wishlist = shop.symbol("shop.rel.wishlist");
    let ann = shop.rows.ann;

    let mut window = Transaction::open(&store);
    window.absorb(&[
        Trace::members(product, store.members(product)),
        Trace::reach(Some(ann), wishlist, store.reach(Some(ann), wishlist)),
        Trace::Edges {
            relation: wishlist,
            ends: store.edges(wishlist),
        },
    ]);
    assert_eq!(window.reads().len(), 3, "three facts, none of them a cell");
    shop.restock(&mut store, &mut window, shop.rows.mug, 11);

    let mut rival = shop.reopen();
    let mut theirs = Transaction::open(&rival);
    let jar = rival.create(product);
    for (path, value) in [
        ("product.sku", Value::text("JAR-3")),
        ("product.name", Value::text("Jar")),
        ("product.price", Value::decimal(900, 2)),
        ("product.stock", Value::Int(6)),
        ("product.reserved", Value::Int(0)),
    ] {
        rival.write(jar, shop.field(path), value);
    }
    rival.connect(wishlist, ann, shop.rows.cup);
    theirs.absorb(&shop.bracket());
    theirs
        .commit(&mut rival, Some(&schema))
        .expect("a product and a wish, as one transaction");
    let after_rival = shop.scratch.bytes();

    let failure = window
        .commit(&mut store, Some(&schema))
        .expect_err("the shelf it read is not the shelf the log describes");
    let error = refused(failure, "a commit standing on sets that moved");
    assert_eq!(error.kind, Kind::VersionConflict);
    assert_eq!(window.conflicts(), 3, "{:?}", window.movements());
    for movement in window.movements() {
        match movement {
            Movement::Membership { unit, was, now } => {
                assert_eq!(
                    (&**unit, *was, *now),
                    ("product", 2, 3),
                    "named out of the definition, not by identity"
                );
            }
            Movement::Reach {
                relation,
                from,
                was,
                now,
            } => {
                assert_eq!(
                    (&**relation, *from, *was, *now),
                    ("wishlist", Some(ann), 1, 2)
                );
            }
            Movement::Edges {
                relation, was, now, ..
            } => {
                assert_eq!((&**relation, *was, *now), ("wishlist", 1, 2));
            }
            other => panic!("no cell and no predicate was read: {other:?}"),
        }
    }
    assert_eq!(
        shop.scratch.bytes(),
        after_rival,
        "the refusal appended nothing of its own"
    );
    assert_eq!(
        window
            .rollback(&mut store)
            .expect("the write set is discardable"),
        1
    );
    assert_eq!(store.version(), 1, "and took no version doing it");
}

// ---------------------------------------------------------------------------
// the log that disagrees
// ---------------------------------------------------------------------------

/// Bytes of a commit body ahead of its records: kind, version, expectation, count, digest.
const COMMIT_HEAD: usize = 1 + 8 + 8 + 4 + 8;
/// A commit frame's kind byte, as the journal writes it.
const KIND_COMMIT: u8 = 2;

/// Where the last frame of a log begins, and how long its body is.
///
/// A journal is `magic | (len | body | crc)*`, all little-endian, and the length sits at the *front* of its
/// frame — so reaching one frame means walking them the way the scanner does. That is what lets a scenario
/// rewrite a frame's meaning instead of scribbling over bytes at random.
fn last_frame(bytes: &[u8]) -> (usize, usize) {
    let mut at = 4;
    let mut last = None;
    while let Some(len) = u32_at(bytes, at) {
        let len = usize::try_from(len).expect("a frame length is a file's worth of bytes at most");
        if bytes.len() < at + 4 + len + 4 {
            break;
        }
        last = Some((at, len));
        at += 4 + len + 4;
    }
    last.expect("the log holds at least one frame")
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let four = <&[u8; 4]>::try_from(bytes.get(at..at + 4)?).expect("four bytes");
    Some(u32::from_le_bytes(*four))
}

/// The tail a real transaction appended, cut short — a writer that died halfway through its own frame.
fn half_of_the_last_frame(bytes: &[u8]) -> Vec<u8> {
    let (start, len) = last_frame(bytes);
    let frame = &bytes[start..start + 4 + len];
    frame[..frame.len() / 2].to_vec()
}

/// Rebuild the log's last transaction as one that believed a different version and carries one more record.
///
/// The checksum is repaired on the way out, because the accident being tested is a *meaning* the file cannot
/// support — frames from two histories in one log — rather than a file that fails to read. A checksum failure
/// is the memory engine's, and this scenario is about the transaction engine's turn.
fn splice_last_frame(bytes: &[u8], expects: u64, extra: &Record) -> Vec<u8> {
    let (start, len) = last_frame(bytes);
    let body = &bytes[start + 4..start + 4 + len];
    assert_eq!(body[0], KIND_COMMIT, "the last frame is a transaction");
    let version = u64::from_le_bytes(body[1..9].try_into().expect("a u64"));
    let count = u32::from_le_bytes(body[17..21].try_into().expect("a u32"));
    let mut payload: Vec<u8> = body[COMMIT_HEAD..].to_vec();
    payload.extend(
        extra
            .encoded("test")
            .expect("a record this build wrote encodes"),
    );

    let mut rebuilt = Writer::new();
    rebuilt.u8(KIND_COMMIT);
    rebuilt.u64(version);
    rebuilt.u64(expects);
    rebuilt.u32(count + 1);
    rebuilt.u64(fingerprint(&payload));
    rebuilt.raw(&payload);
    let crc = crc32(rebuilt.bytes());

    let mut out = bytes[..start].to_vec();
    let width = u32::try_from(rebuilt.len()).expect("a small frame");
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(rebuilt.bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

/// Append a transaction that reads cleanly and disagrees with itself: its head promises one digest, its
/// records carry another, and the frame checksum is repaired so the file does not fail for the wrong reason.
///
/// Appended rather than edited in place, because a probe is a length check: damage a file cannot have grown by
/// is invisible to it, and that gap is claimed out loud in `a_log_the_memory_engine_cannot_read...` rather than
/// left unsaid.
fn append_lying_frame(bytes: &[u8], record: &Record) -> Vec<u8> {
    let (start, len) = last_frame(bytes);
    let body = &bytes[start + 4..start + 4 + len];
    let version = u64::from_le_bytes(body[1..9].try_into().expect("a u64")) + 1;
    let payload = record
        .encoded("test")
        .expect("a record this build wrote encodes");

    let mut frame = Writer::new();
    frame.u8(KIND_COMMIT);
    frame.u64(version);
    frame.u64(version - 1);
    frame.u32(1);
    frame.u64(fingerprint(&payload) ^ 1);
    frame.raw(&payload);
    let crc = crc32(frame.bytes());

    let mut out = bytes.to_vec();
    let width = u32::try_from(frame.len()).expect("a small frame");
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(frame.bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

#[test]
fn a_second_writers_unfinished_tail_refuses_the_commit_that_would_be_written_past_it() {
    // The version those bytes follow still stands, so a version comparison would pass this commit — and the
    // frame it appended would be dropped, together with the transaction, the next time the log was opened. The
    // probe reports the tail rather than repairing it: a caller that was only asking has no business destroying
    // bytes it was not given permission to touch.
    let (shop, mut store) = Fixture::seeded("torn");
    let schema = shop.schema();
    let honest = shop.scratch.bytes();
    let mut window = Transaction::open(&store);
    window.absorb(&[shop.saw(&store, "product.stock", shop.rows.mug)]);
    shop.restock(&mut store, &mut window, shop.rows.mug, 11);

    // A whole transaction from another handle, then the same file with only half of it.
    let mut writer = shop.reopen();
    let mut their_turn = Transaction::open(&writer);
    shop.restock(&mut writer, &mut their_turn, shop.rows.mug, 30);
    their_turn
        .commit(&mut writer, Some(&schema))
        .expect("the frame is whole while it is being written");
    let full = shop.scratch.bytes();
    let frame = &full[honest.len()..];
    assert!(frame.len() > 8, "a frame has a head to cut inside");
    shop.scratch
        .set_bytes(&[honest.clone(), frame[..frame.len() / 2].to_vec()].concat());
    let damaged = shop.scratch.bytes();

    let error = refused(
        window
            .commit(&mut store, Some(&schema))
            .expect_err("appending after bytes the next recovery truncates would lose this commit"),
        "a commit that would follow a torn tail",
    );
    assert_eq!(error.kind, Kind::LogSpliced);
    assert_eq!(error.kind.code(), code::TX_LOG_SPLICED);
    assert_eq!(error.site, "journal");
    assert_eq!(
        error.at,
        Loc::field(["journal", "tail"]),
        "the report points at the tail, which is what `uar memory` prints an offset for"
    );
    assert!(
        !error.kind.is_caller_fault(),
        "asking again produces the same answer"
    );
    assert!(error.detail.contains("ends inside a frame"), "{error}");
    assert!(
        error.detail.contains("cannot be appended"),
        "and it says why: {error}"
    );
    assert_eq!(
        window.phase(),
        Phase::Refused,
        "the window is refused, which is why its records can still be discarded"
    );
    assert_eq!(
        shop.scratch.bytes(),
        damaged,
        "and the probe left the remains exactly where it found them"
    );

    // The repair belongs to the open, and after it a new transaction stands on the version the log can prove.
    let recovered = shop.reopen();
    assert_eq!(recovered.version(), 1, "an unfinished frame is not history");
    assert!(
        recovered
            .recovery()
            .torn
            .as_deref()
            .unwrap_or_default()
            .contains("remains of a transaction"),
        "{:?}",
        recovered.recovery()
    );
    let mut after = shop.reopen();
    let mut retry = Transaction::open(&after);
    shop.restock(&mut after, &mut retry, shop.rows.mug, 11);
    let receipt = retry
        .commit(&mut after, Some(&schema))
        .expect("the repaired log believes version 1, and so does this window");
    assert_eq!(pair(&receipt), (1, 2));
    // The dead writer's value is gone with its frame, which is the whole point of an append-only log.
    assert_eq!(
        after.field(Focus::Instance(shop.rows.mug), shop.field("product.stock")),
        Some(Value::Int(11))
    );
}

#[test]
fn probing_the_log_reports_what_it_found_and_never_repairs_it() {
    // The cheap half of the design, checked against the file itself: an untouched log is answered by its length,
    // a grown one is read far enough to state its head, and neither answer writes anything back.
    let (shop, store) = Fixture::seeded("probe");
    let header = shop.header();
    assert_eq!(
        isolation::probe(shop.scratch.path(), &header, store.journal_bytes())
            .expect("a log this handle wrote is readable"),
        Standing::Unmoved,
        "nobody appended, so no frame had to be decoded"
    );

    let mut writer = shop.reopen();
    let mut their_turn = Transaction::open(&writer);
    shop.restock(&mut writer, &mut their_turn, shop.rows.cup, 6);
    their_turn
        .commit(&mut writer, Some(&shop.schema()))
        .expect("a real second transaction");
    let before = shop.scratch.bytes();
    let Standing::Moved(head) =
        isolation::probe(shop.scratch.path(), &header, store.journal_bytes())
            .expect("the log outgrew what this handle left there, so a head had to be read")
    else {
        unreachable!()
    };
    assert_eq!(
        head,
        Head {
            version: 2,
            expects: Some(1),
            commits: 2,
            torn: false,
        },
        "the winner stated what it read from, and the sequence holds"
    );
    assert_eq!(head.classify(1), Some(Kind::VersionConflict));
    assert_eq!(
        head.classify(2),
        None,
        "and a transaction that read 2 may build on it"
    );
    assert_eq!(
        head.classify(4),
        Some(Kind::LogShort),
        "the same head refuses a belief the log cannot support"
    );
    assert_eq!(shop.scratch.bytes(), before, "asking the log wrote nothing");

    // A tail that stops mid-frame is reported, not truncated.
    let bytes = shop.scratch.bytes();
    let partial = half_of_the_last_frame(&bytes);
    shop.scratch.set_bytes(&[bytes.clone(), partial].concat());
    let damaged = shop.scratch.bytes();
    let Standing::Moved(head) = isolation::probe(shop.scratch.path(), &header, 999_999)
        .expect("an unfinished tail is still a log that can be asked")
    else {
        unreachable!()
    };
    assert!(head.torn);
    assert_eq!(
        head.version, 2,
        "the frames ahead of the tail are still acknowledged"
    );
    assert_eq!(
        head.classify(2),
        Some(Kind::LogSpliced),
        "and the version alone would have passed it"
    );
    assert_eq!(
        shop.scratch.bytes(),
        damaged,
        "the remains are still there for `uar memory` to name"
    );
}

#[test]
fn a_log_restored_from_an_older_backup_is_refused_as_a_short_log() {
    // Somebody put different bytes in this directory. Every fact this window read still holds in its own memory
    // and nowhere else, so the answer is a refusal that retrying cannot clear: the state it reasoned from is no
    // longer the state this directory describes.
    let (shop, mut store) = Fixture::seeded("backup");
    let schema = shop.schema();
    let mut first = Transaction::open(&store);
    shop.restock(&mut store, &mut first, shop.rows.mug, 12);
    first.commit(&mut store, Some(&schema)).expect("v2");
    let backup = shop.scratch.bytes();
    let mut second = Transaction::open(&store);
    shop.restock(&mut store, &mut second, shop.rows.mug, 13);
    second.commit(&mut store, Some(&schema)).expect("v3");

    let mut window = Transaction::open(&store);
    window.absorb(&[shop.saw(&store, "product.stock", shop.rows.mug)]);
    shop.restock(&mut store, &mut window, shop.rows.mug, 14);
    shop.scratch.set_bytes(&backup);

    let error = refused(
        window
            .commit(&mut store, Some(&schema))
            .expect_err("the log is one transaction shorter than this window's belief"),
        "a commit against a restored log",
    );
    assert_eq!(error.kind, Kind::LogShort);
    assert_eq!(error.kind.code(), code::TX_LOG_SHORT);
    assert_eq!(error.site, "journal");
    assert_eq!(error.at, Loc::field(["transaction", "expected"]));
    assert!(
        !error.kind.is_caller_fault(),
        "the remedy is a new handle, not another try"
    );
    assert!(error.detail.contains("read version 3"), "{error}");
    assert!(error.detail.contains("ends at 2"), "{error}");
    assert_eq!(
        shop.scratch.bytes(),
        backup,
        "the refusal left the restore alone to be understood"
    );
    assert_eq!(
        store.version(),
        3,
        "and the handle still believes the version it was built from, which is the danger"
    );

    // A *new* window over the restored directory has nothing to complain about: the refusal was about belief.
    let mut restored = shop.reopen();
    assert_eq!(restored.version(), 2);
    let mut fresh = Transaction::open(&restored);
    shop.restock(&mut restored, &mut fresh, shop.rows.mug, 14);
    assert_eq!(
        pair(
            &fresh
                .commit(&mut restored, Some(&schema))
                .expect("this window read the state the file holds")
        ),
        (2, 3)
    );
}

#[test]
fn frames_from_two_histories_in_one_file_are_refused_before_the_next_commit() {
    // The version number is right and the newest frame still denies the sequence: it says it read from 0, which
    // a log holding 2 cannot have had happen twice. Only the expectation a coordinated commit writes can see
    // that, which is the reason the frame carries it.
    let (shop, _) = Fixture::seeded("spliced");
    let schema = shop.schema();
    let mut writer = shop.reopen();
    let mut their_turn = Transaction::open(&writer);
    shop.restock(&mut writer, &mut their_turn, shop.rows.cup, 6);
    their_turn
        .commit(&mut writer, Some(&schema))
        .expect("version 2, believing 1");

    let mut mine = shop.reopen();
    let mut window = Transaction::open(&mine);
    let believed_bytes = window.believed_bytes();
    assert_eq!(window.believed(), 2);
    shop.restock(&mut mine, &mut window, shop.rows.mug, 11);
    assert_eq!(
        window.believed_bytes(),
        believed_bytes,
        "the window holds the length the log had when it read it"
    );

    // The accident: version 2's frame is replaced by another log's version 2 — one that read from 0, and that
    // carried a record this shop never staged.
    let extra = Record::set(
        Scope::Instance {
            obj: shop.rows.mug,
            field: shop.field("product.stock"),
        },
        Value::Int(99),
    );
    let tampered = splice_last_frame(&shop.scratch.bytes(), 0, &extra);
    assert_ne!(
        tampered.len(),
        shop.scratch.bytes().len(),
        "a different transaction, so a different number of bytes"
    );
    shop.scratch.set_bytes(&tampered);
    assert_eq!(
        Store::open(shop.scratch.path(), &shop.header())
            .expect("the memory engine can read every byte of it")
            .version(),
        2,
        "this is not a corrupt file; it is a file with two histories in it"
    );

    let Verdict::Unsound { head, kind } = window
        .judge(&mine, Some(&schema))
        .expect("the log is readable, so the question is answered as a verdict")
    else {
        panic!("the frames deny the sequence, so no commit is permitted")
    };
    assert_eq!(kind, Kind::LogSpliced);
    assert_eq!(head.version, 2);
    assert_eq!(head.expects, Some(0), "the lie the newest frame tells");
    assert_eq!(
        head.commits, 2,
        "and the arithmetic is what makes it visible"
    );
    assert!(!head.torn);

    let error = refused(
        window
            .commit(&mut mine, Some(&schema))
            .expect_err("the log's newest frame denies this window's place in it"),
        "a commit onto a spliced log",
    );
    assert_eq!(error.kind, Kind::LogSpliced);
    assert_eq!(error.kind.code(), code::TX_LOG_SPLICED);
    assert_eq!(error.site, "transaction");
    assert!(!error.kind.is_caller_fault());
    assert!(error.detail.contains("holds version 2"), "{error}");
    assert!(error.detail.contains("says it built on 0"), "{error}");
    assert!(
        error.detail.contains("believed 2"),
        "it names the collision: {error}"
    );
    assert_eq!(shop.scratch.bytes(), tampered, "and it wrote nothing");

    // The audit sees the same accident from the other end, which is what `uar memory` prints.
    let audit = Store::audit(shop.scratch.path(), &shop.header())
        .expect("the directory still describes a state");
    let error = isolation::history(&audit.log.frames)
        .expect_err("but it does not describe a sequence of transactions");
    assert_eq!(error.kind, Kind::LogSpliced);
    assert_eq!(error.site, "journal");
    assert!(
        matches!(error.at, Loc::Field(_)),
        "the frame is named by its version: {:?}",
        error.at
    );
    assert!(error.detail.contains("version 2"), "{error}");
}

#[test]
fn a_log_the_memory_engine_cannot_read_is_its_refusal_and_keeps_its_own_band() {
    // Three accidents that are not decisions: a frame whose bytes arrived and are not the bytes that were
    // promised, a file that is not there, and — the honest gap — damage the length probe cannot see at all. The
    // window's belief survives the first two, its records stay staged, and the code that comes back belongs to
    // the engine that reads the file rather than to the one that decided.
    let (shop, mut store) = Fixture::seeded("unreadable");
    let schema = shop.schema();
    let honest = shop.scratch.bytes();
    let mut window = Transaction::open(&store);
    shop.restock(&mut store, &mut window, shop.rows.mug, 11);

    // (a) a frame that grew the log and cannot stand behind its own records: checksum repaired, digest a lie.
    let lying = append_lying_frame(
        &honest,
        &Record::set(
            Scope::Instance {
                obj: shop.rows.mug,
                field: shop.field("product.stock"),
            },
            Value::Int(99),
        ),
    );
    assert!(lying.len() > honest.len(), "the log gained a transaction");
    shop.scratch.set_bytes(&lying);
    let error = store_refused(
        window
            .commit(&mut store, Some(&schema))
            .expect_err("a file of a new length has to be read, and this one cannot be believed"),
        "a commit over a frame that fails its own digest",
    );
    assert_eq!(error.kind.code(), code::MEM_DIGEST_MISMATCH);
    assert_eq!(error.site, "journal");
    assert!(
        !code::TRANSACTION.contains(&error.kind.code()),
        "a file this build cannot believe is not a lost race"
    );
    assert_eq!(
        window.phase(),
        Phase::Concluded,
        "no decision was made either way, so the window still holds its belief"
    );
    assert_eq!(store.staged().len(), 1, "and its record is still here");
    assert_eq!(
        shop.scratch.bytes(),
        lying,
        "asking wrote nothing to the file"
    );

    // (b) a journal that has gone missing entirely.
    fs::remove_file(shop.scratch.journal()).expect("the log is this test's to remove");
    let error = store_refused(
        window
            .commit(&mut store, Some(&schema))
            .expect_err("there is nothing to probe"),
        "a commit against a directory that holds no log",
    );
    assert_eq!(error.kind.code(), code::MEM_UNREADABLE);
    assert_eq!(error.site, "journal");

    // Both refusals were about the file: put the bytes back and the same window's belief is still good.
    shop.scratch.set_bytes(&honest);
    let receipt = window
        .commit(&mut store, Some(&schema))
        .expect("the log the window opened against is back");
    assert_eq!(pair(&receipt), (1, 2));
    assert!(receipt.records > 0);
    // And the receipt says *what* it made durable, in the vocabulary the dependency graph answers in. A caller
    // holding a definition should not have to re-derive a change set from the log to know which derived answers
    // the commit reached — which is the whole reason invalidation is allowed to stay lazy.
    let stock = shop.field("product.stock");
    assert_eq!(
        receipt.changes.changes().to_vec(),
        vec![Change::Cell {
            field: stock,
            obj: shop.rows.mug
        }],
        "one restock, one cell, and nothing about the rows the write merely read"
    );
    assert!(
        !receipt.changes.is_empty(),
        "a commit that wrote records reports a change set"
    );
    assert_eq!(
        window.changes().map(|changes| changes.changes().to_vec()),
        Some(receipt.changes.changes().to_vec()),
        "the window and its receipt name the same change, so a coordinator can ask either"
    );

    // (c) the gap, said out loud rather than left out of the file. The probe costs one metadata call because it
    // compares *lengths*, so damage that leaves the length alone is not something a commit can see: this frame
    // is edited in place with its checksum repaired, and the transaction goes through. What refuses the accident
    // is the next open, which reads every byte — the O(1) gate is the commit path's first defence and not the
    // store's only one. A test that claimed otherwise would be claiming more than the design offers.
    let mut edited = shop.scratch.bytes();
    let (start, len) = last_frame(&edited);
    let body = start + 4..start + 4 + len;
    edited[body.start + COMMIT_HEAD + 1] ^= 0x20;
    let crc = crc32(&edited[body.clone()]);
    edited[body.end..].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(
        edited.len(),
        shop.scratch.bytes().len(),
        "an edit, which is what the probe cannot see"
    );
    shop.scratch.set_bytes(&edited);
    let mut fourth = Transaction::open(&store);
    shop.restock(&mut store, &mut fourth, shop.rows.cup, 5);
    let receipt = fourth
        .commit(&mut store, Some(&schema))
        .expect("the length still says nobody appended");
    assert_eq!(
        pair(&receipt),
        (2, 3),
        "the commit was made on bytes the next recovery will disbelieve"
    );
    // The file as the accident left it: the edited frame, then the commit that followed it.
    let damaged = shop.scratch.bytes();
    let error = store_refuse(
        Store::open(shop.scratch.path(), &shop.header()),
        "the open, which reads every frame rather than measuring the file",
    );
    assert_eq!(error.kind.code(), code::MEM_DIGEST_MISMATCH);
    assert_eq!(
        shop.scratch.bytes(),
        damaged,
        "a refused open repairs nothing: the damaged frame is still there to be diagnosed"
    );
    assert!(
        damaged.len() > edited.len(),
        "and the commit the probe let through is durable in it: {} bytes over {}",
        damaged.len(),
        edited.len()
    );
}

#[test]
fn a_window_that_has_ended_answers_nothing_else() {
    // The phase machine rather than a boolean, because both mistakes damage the file: rolling back a committed
    // transaction would discard durable evidence as though it had never been, and committing a refused one twice
    // would append a frame whose belief the log has already denied.
    let (shop, mut store) = Fixture::seeded("ended");
    let schema = shop.schema();
    let mut window = Transaction::open(&store);
    shop.restock(&mut store, &mut window, shop.rows.mug, 11);
    window
        .commit(&mut store, Some(&schema))
        .expect("a bracketed write set commits");
    assert!(window.conclude().is_err(), "the activation is long over");

    let error = refused(
        window
            .commit(&mut store, Some(&schema))
            .expect_err("the records are durable already"),
        "committing twice",
    );
    assert_eq!(error.kind, Kind::NotOpen);
    assert!(error.detail.contains("already ended"), "{error}");
    assert_eq!(error.site, "transaction");
    assert_eq!(error.kind.code(), code::TX_NOT_OPEN);

    let error = refuse(
        window.rollback(&mut store),
        "rolling back a committed transaction",
    );
    assert_eq!(error.site, "rollback");
    assert_eq!(error.kind, Kind::NotOpen);

    let error = refused(
        window
            .judge(&store, Some(&schema))
            .expect_err("a verdict about an ended transaction"),
        "judging a transaction that committed",
    );
    assert_eq!(error.kind, Kind::NotOpen);

    // The store is untouched by the asking, and the next window opens over what this one committed.
    let mut next = Transaction::open(&store);
    assert_eq!(next.believed(), 2);
    assert_eq!(
        next.rollback(&mut store)
            .expect("an empty window discards nothing"),
        0
    );
    assert_eq!(
        store.version(),
        2,
        "and a rollback of nothing took no version"
    );
}

// ---------------------------------------------------------------------------
// the key: one request, journalled and answered
// ---------------------------------------------------------------------------

#[test]
fn an_identical_repeat_is_answered_and_costs_no_version_and_no_byte() {
    // §8C's first case, and the reason the milestone exists: a retried command must not become a second effect.
    // The effect here is a real one — the definition's own body mints a purchase, a line and a stock change — so
    // the duplication being prevented is the one a customer would notice.
    let (shop, mut store) = Fixture::seeded("repeat");
    let schema = shop.schema();
    let sale = Sale::new(&shop, 2);
    let named = shop.naming();

    let mut first = Transaction::open(&store);
    assert_eq!(
        first
            .claim(&mut store, b"R-7", sale.operation, &sale.identified, &named)
            .expect("the log has never heard of R-7"),
        Claim::Fresh,
        "a first request is a request"
    );
    let sold = sell(&shop, &mut store, &mut first, &sale);
    assert_eq!(
        sold,
        vec![sale.receipt()],
        "the body's one output, by its declared identity"
    );
    let receipt = first
        .commit(&mut store, Some(&schema))
        .expect("a bracketed sale commits");
    assert_eq!(
        pair(&receipt),
        (1, 2),
        "the sale is the store's second transaction"
    );
    assert!(
        receipt.records >= 4,
        "the key travels with the sale's own records, not instead of them: {:?}",
        receipt.records
    );

    // The retry, asked of the handle that made the sale. Nothing runs: no activation, no plan, no write set.
    let bytes = shop.scratch.bytes();
    let mut again = Transaction::open(&store);
    let Claim::Replayed(answer) = again
        .claim(&mut store, b"R-7", sale.operation, &sale.identified, &named)
        .expect("a repeat of an answered request is answered, not refused")
    else {
        panic!("R-7 is on the log, so a fresh claim here is the duplicate this milestone removes");
    };
    assert_eq!(answer.operation, sale.operation);
    assert_eq!(
        answer.arguments, sale.identified,
        "the log remembers what was asked"
    );
    assert_eq!(
        answer.outputs, sold,
        "and what it answered: the receipt is replayed, not recomputed"
    );
    assert!(again.is_replayed());
    assert_eq!(
        again.key(),
        Some(&b"R-7"[..]),
        "a report can still name the request"
    );
    assert_eq!(store.version(), 2, "a replay takes no version");
    assert!(store.staged().is_empty(), "a replay stages no records");
    assert_eq!(shop.scratch.bytes(), bytes, "a replay writes no byte");

    // And an answered window may not commit: appending a second frame for a request the log already proved would
    // take a version to repeat a fact, which is why the report of a replay says `replayed` and no cost.
    let error = refused(
        again
            .commit(&mut store, Some(&schema))
            .expect_err("there is no write set left to commit"),
        "committing a window the log answered",
    );
    assert_eq!(error.kind, Kind::NotOpen);
    assert_eq!(error.kind.code(), code::TX_NOT_OPEN);
    assert!(error.detail.contains("R-7"), "{error}");

    // One sale, and the mug's stock moved once — the state's half of the promise, which no receipt proves alone.
    let reopened = shop.reopen();
    assert_eq!(
        reopened.members(shop.unit("purchase")).len(),
        1,
        "the retry made no second purchase"
    );
    assert_eq!(
        reopened.field(Focus::Instance(shop.rows.mug), shop.field("product.stock")),
        Some(Value::Int(8)),
        "and no second deduction"
    );
}

#[test]
fn a_duplicate_after_a_restart_is_answered_because_the_log_is_the_source() {
    // §8C's second case. The process that made the sale is gone, took its memory with it and left a file: the
    // verdict has to come out the same, or a key is a cache wearing a journal's clothes. `Keys` is rebuilt from
    // the whole log at open rather than from the last snapshot, because a snapshot captures state and a key is not
    // state — it is the fact that a request was met.
    let (shop, mut store) = Fixture::seeded("restart");
    let schema = shop.schema();
    let sale = Sale::new(&shop, 2);
    let named = shop.naming();
    let mut first = Transaction::open(&store);
    assert_eq!(
        first
            .claim(&mut store, b"R-7", sale.operation, &sale.identified, &named)
            .expect("fresh"),
        Claim::Fresh,
        "the seeded shop holds no key"
    );
    let sold = sell(&shop, &mut store, &mut first, &sale);
    first
        .commit(&mut store, Some(&schema))
        .expect("the sale is durable");
    drop(store);

    let bytes = shop.scratch.bytes();
    let mut reopened = shop.reopen();
    assert_eq!(
        reopened.keys().len(),
        1,
        "the open read the key out of the file"
    );
    let mut again = Transaction::open(&reopened);
    let Claim::Replayed(answer) = again
        .claim(
            &mut reopened,
            b"R-7",
            sale.operation,
            &sale.identified,
            &named,
        )
        .expect("the restart changes the answerer and not the answer")
    else {
        panic!("a key that died with the process that wrote it is the bug §4.3 names");
    };
    assert_eq!(answer.outputs, sold, "the same outputs, from the file");
    assert_eq!(reopened.version(), 2, "and it still cost nothing");
    assert_eq!(
        shop.scratch.bytes(),
        bytes,
        "a cold process can be answered from a log without repairing anything in it"
    );
}

#[test]
fn two_handles_for_one_request_leave_one_writer_and_one_answer() {
    // §8C's third case, in the shape a retry really has: the second caller is a different process whose handle
    // opened before the first committed. Its own ledger cannot know the key, so the question goes to the file —
    // and the work it had already staged on the mistaken belief is discarded rather than written.
    let (shop, mut winner_store) = Fixture::seeded("duplicates");
    let schema = shop.schema();
    let sale = Sale::new(&shop, 2);
    let named = shop.naming();
    let mut rival_store = shop.reopen();

    // Both ask while the log holds neither: a key cannot be settled by two processes that have not written yet,
    // which is why the guarantee ends at the commit and not at the claim.
    let mut winner = Transaction::open(&winner_store);
    let mut rival = Transaction::open(&rival_store);
    assert_eq!(
        rival
            .claim(
                &mut rival_store,
                b"R-7",
                sale.operation,
                &sale.identified,
                &named
            )
            .expect("nothing has been committed yet"),
        Claim::Fresh
    );
    sell(&shop, &mut rival_store, &mut rival, &sale);
    winner
        .claim(
            &mut winner_store,
            b"R-7",
            sale.operation,
            &sale.identified,
            &named,
        )
        .expect("nothing has been committed yet");
    let sold = sell(&shop, &mut winner_store, &mut winner, &sale);
    winner
        .commit(&mut winner_store, Some(&schema))
        .expect("one of them is the transaction");

    // The rival asks again. Its ledger is stale, the file is not, and the difference is settled by reading.
    let Claim::Replayed(answer) = rival
        .claim(
            &mut rival_store,
            b"R-7",
            sale.operation,
            &sale.identified,
            &named,
        )
        .expect("the rival is answered from the winner's frame")
    else {
        panic!("two sales for one key is the failure this case is written against");
    };
    assert_eq!(
        answer.outputs, sold,
        "answered with the receipt the winner made durable"
    );
    assert_eq!(
        rival_store.version(),
        1,
        "and it still believes the version it opened on: proving a key never adopts a newer file"
    );
    assert!(
        !rival_store.staged().is_empty(),
        "the sale it ran under the mistaken claim is still only staged — refusing a commit writes nothing"
    );
    let error = refused(
        rival
            .commit(&mut rival_store, Some(&schema))
            .expect_err("a replayed request has no write set of its own"),
        "the rival's commit",
    );
    assert_eq!(error.kind.code(), code::TX_NOT_OPEN);
    assert!(
        error.detail.contains("answered already"),
        "refused for the replay and not for the version it no longer believes: {error}"
    );
    let discarded = rival
        .rollback(&mut rival_store)
        .expect("and the window discards it");
    assert!(
        discarded > 0,
        "the rival had run the sale, so it had records to throw away"
    );
    assert_eq!(shop.reopen().members(shop.unit("purchase")).len(), 1);
    assert_eq!(shop.reopen().keys().len(), 1, "the winner's key, once");
}

#[test]
fn a_call_that_never_happened_records_no_key_and_may_be_made_again() {
    // §8C's fourth case, and the reason the key is staged inside the commit rather than handed over at the claim:
    // the retry of a call the definition refused is a first attempt. Answering it from a key the trapped call had
    // written down would tell the caller their sale is already on the books — the worst answer runtime can give.
    let (shop, mut store) = Fixture::seeded("trapped");
    let schema = shop.schema();
    let named = shop.naming();
    let overdrawn = Sale::new(&shop, 20);
    let bytes = shop.scratch.bytes();

    let mut window = Transaction::open(&store);
    assert_eq!(
        window
            .claim(
                &mut store,
                b"R-7",
                overdrawn.operation,
                &overdrawn.identified,
                &named
            )
            .expect("fresh"),
        Claim::Fresh
    );
    let trap = shop
        .rt
        .run(
            "record_purchase",
            &overdrawn.borrowed(),
            &mut store,
            &shop.caller("clerk"),
        )
        .expect_err("the mug has seven available and the call asked for twenty");
    assert_eq!(
        trap.op, "LOG.REFUSE",
        "the body's own refusal, not a budget or an engine fault"
    );
    assert!(
        store.staged().is_empty(),
        "the abort path restored the state: a trapped call wrote nothing"
    );

    // A coordinator that commits anyway — the mistake this case is really about — still journals no key. With no
    // records to travel with, the claim is dropped at the only point where a key could be added, so the rule holds
    // by construction rather than because every caller remembers to roll a trapped call back.
    let receipt = window
        .commit(&mut store, Some(&schema))
        .expect("an activation that wrote nothing has no transaction to make");
    assert_eq!(receipt.records, 0);
    assert_eq!(receipt.version, 1, "and it took no version");
    assert_eq!(shop.scratch.bytes(), bytes, "or a byte");
    assert_eq!(store.keys().len(), 0, "the trapped call left no key behind");

    // So the same key, asked for a sale the shop can fill — with different arguments, which is the second way the
    // log would have had to be wrong, by reporting a conflict about a call that never happened — runs for real.
    let sale = Sale::new(&shop, 2);
    let mut retry = Transaction::open(&store);
    assert_eq!(
        retry
            .claim(&mut store, b"R-7", sale.operation, &sale.identified, &named)
            .expect("the log never learned of an attempt that did not happen"),
        Claim::Fresh,
        "a key is only worth having if it names a call that took effect"
    );
    sell(&shop, &mut store, &mut retry, &sale);
    retry
        .commit(&mut store, Some(&schema))
        .expect("the retry is the sale");
    assert_eq!(store.keys().len(), 1);
    assert_eq!(
        shop.reopen().members(shop.unit("purchase")).len(),
        1,
        "one purchase, and it came from the retry"
    );
}

#[test]
fn a_crash_around_the_commit_drops_its_frame_and_keeps_the_answer_before_it() {
    // §8C's fifth case: the writer died halfway through appending. The log has to end up saying exactly what it
    // can prove, which cuts both ways at once — the completed call is still answered from the file afterwards, and
    // the call that never finished is re-askable, because a key may not outlive the frame that carried it.
    let (shop, mut store) = Fixture::seeded("crash");
    let schema = shop.schema();
    let named = shop.naming();
    let first = Sale::new(&shop, 2);
    let mut window = Transaction::open(&store);
    window
        .claim(
            &mut store,
            b"R-7",
            first.operation,
            &first.identified,
            &named,
        )
        .expect("fresh");
    let sold = sell(&shop, &mut store, &mut window, &first);
    window
        .commit(&mut store, Some(&schema))
        .expect("the first sale is durable");
    let completed = shop.scratch.bytes();

    let second = Sale::under(&shop, "R-8", 2);
    let mut doomed = Transaction::open(&store);
    doomed
        .claim(
            &mut store,
            b"R-8",
            second.operation,
            &second.identified,
            &named,
        )
        .expect("fresh");
    sell(&shop, &mut store, &mut doomed, &second);
    doomed
        .commit(&mut store, Some(&schema))
        .expect("the second sale commits too, until the writer dies on its way out");
    let written = shop.scratch.bytes();

    // The file as the accident leaves it: everything up to the second sale, then half of its frame.
    let torn = [completed, half_of_the_last_frame(&written)].concat();
    shop.scratch.set_bytes(&torn);
    let mut recovered = Store::open(shop.scratch.path(), &shop.header())
        .expect("a torn tail is a crash, not a corrupted store");
    assert_eq!(recovered.version(), 2, "an unfinished frame is not history");
    assert_eq!(recovered.keys().len(), 1, "and its key went with it");
    assert_eq!(recovered.members(shop.unit("purchase")).len(), 1);

    let mut again = Transaction::open(&recovered);
    let Claim::Replayed(answer) = again
        .claim(
            &mut recovered,
            b"R-7",
            first.operation,
            &first.identified,
            &named,
        )
        .expect("the completed call is still answered")
    else {
        panic!("the recovery dropped the answer along with the frame it was not part of");
    };
    assert_eq!(
        answer.outputs, sold,
        "the receipt survives the crash it was made durable against"
    );

    let mut remake = Transaction::open(&recovered);
    assert_eq!(
        remake
            .claim(
                &mut recovered,
                b"R-8",
                second.operation,
                &second.identified,
                &named
            )
            .expect("the crashed call is asked again, not refused"),
        Claim::Fresh,
        "R-8 did not happen, and the log knows that rather than pretending otherwise"
    );
}

#[test]
fn one_key_handed_a_second_meaning_is_refused_and_the_first_answer_stands() {
    // §4.3's other half. A key is the caller's promise that two requests are the same request, and both ways of
    // breaking that are met here from a cold handle: the comparison that decides them is a reading of the file, so
    // a cache held by the process that made the first call would have let the second one through.
    let (shop, mut store) = Fixture::seeded("conflict");
    let schema = shop.schema();
    let named = shop.naming();
    let sale = Sale::new(&shop, 2);
    let mut first = Transaction::open(&store);
    first
        .claim(&mut store, b"R-7", sale.operation, &sale.identified, &named)
        .expect("fresh");
    let sold = sell(&shop, &mut store, &mut first, &sale);
    first
        .commit(&mut store, Some(&schema))
        .expect("the sale the key belongs to");
    let bytes = shop.scratch.bytes();
    drop(store);
    let mut store = shop.reopen();

    // The same operation asked differently: two mugs is not the sale the log answered.
    let deeper = Sale::new(&shop, 3);
    let mut more = Transaction::open(&store);
    let error = refused(
        more.claim(
            &mut store,
            b"R-7",
            deeper.operation,
            &deeper.identified,
            &named,
        )
        .expect_err("one key cannot name the same operation asked with different arguments"),
        "UAR055 across a restart",
    );
    assert_eq!(error.kind, Kind::IdempotencyConflict);
    assert_eq!(error.kind.code(), code::TX_IDEMPOTENCY_CONFLICT);
    assert!(
        error.kind.is_caller_fault(),
        "the caller can fix this by asking under a new key"
    );
    assert_eq!(error.site, "transaction");
    assert_eq!(error.at, Loc::field(["transaction", "key"]));
    let text = error.to_string();
    assert!(text.contains("R-7"), "{text}");
    assert!(text.contains("record_purchase"), "{text}");
    assert!(text.contains("arguments"), "{text}");

    // One key, two operations — a different command wearing a sold order's name.
    let priced = shop.operation("price_product");
    let price_arguments: Vec<(SymbolId, Value)> = priced
        .inputs
        .iter()
        .map(|input| {
            (
                input.id,
                if &*input.name == "sku" {
                    Value::text("MUG-1")
                } else {
                    Value::decimal(1_199, 2)
                },
            )
        })
        .collect();
    let mut mislaid = Transaction::open(&store);
    let error = refused(
        mislaid
            .claim(&mut store, b"R-7", priced.id, &price_arguments, &named)
            .expect_err("one key cannot name two operations"),
        "UAR055 for a second operation",
    );
    assert_eq!(error.kind.code(), code::TX_IDEMPOTENCY_CONFLICT);
    assert!(error.detail.contains("price_product"), "{error}");
    assert!(error.detail.contains("two operations"), "{error}");

    // A refusal about a request is not an edit of the state: nothing moved, and the answer that was there still is.
    assert_eq!(store.version(), 2, "a refused key took no version");
    assert!(store.staged().is_empty(), "and staged no records");
    assert_eq!(shop.scratch.bytes(), bytes, "and wrote no byte");
    let mut again = Transaction::open(&store);
    let Claim::Replayed(answer) = again
        .claim(&mut store, b"R-7", sale.operation, &sale.identified, &named)
        .expect("the original request is still the one the log answers")
    else {
        panic!("neither mistake dislodged the answer they were refused for contradicting");
    };
    assert_eq!(answer.outputs, sold);
    assert_eq!(
        store.keys().len(),
        1,
        "the key was not overwritten by either"
    );
}

// ---------------------------------------------------------------------------
// the band
// ---------------------------------------------------------------------------

#[test]
fn every_reserved_transaction_code_fires_from_a_decision_and_no_other_engine_reports_it() {
    // §E's audit for this subsystem: one scenario per reserved code, each met through the public surface, and
    // no code in the band that a real accident cannot produce.
    let mut fired: Vec<(&'static str, Error)> = Vec::new();

    // UAR050: two handles, one version, one winner.
    let (shop, _) = Fixture::seeded("band-conflict");
    let schema = shop.schema();
    let mut winner = shop.reopen();
    let mut loser_store = shop.reopen();
    let mut first = Transaction::open(&winner);
    shop.restock(&mut winner, &mut first, shop.rows.mug, 30);
    first.commit(&mut winner, Some(&schema)).expect("v2");
    let mut second = Transaction::open(&loser_store);
    shop.restock(&mut loser_store, &mut second, shop.rows.cup, 9);
    fired.push((
        code::TX_VERSION_CONFLICT,
        refused(
            second
                .commit(&mut loser_store, Some(&schema))
                .expect_err("the loser of a race"),
            "UAR050",
        ),
    ));

    // UAR051: a tail the next recovery will drop.
    let (shop, mut store) = Fixture::seeded("band-spliced");
    let whole = shop.scratch.bytes();
    let torn = [whole.clone(), half_of_the_last_frame(&whole)].concat();
    let mut window = Transaction::open(&store);
    shop.restock(&mut store, &mut window, shop.rows.mug, 11);
    shop.scratch.set_bytes(&torn);
    fired.push((
        code::TX_LOG_SPLICED,
        refused(
            window
                .commit(&mut store, Some(&shop.schema()))
                .expect_err("a commit the next open would lose"),
            "UAR051",
        ),
    ));

    // UAR052: records with no window around them.
    let (shop, mut store) = Fixture::seeded("band-unbracketed");
    let mut window = Transaction::open(&store);
    store.write(shop.rows.mug, shop.field("product.stock"), Value::Int(6));
    fired.push((
        code::TX_NOT_OPEN,
        refused(
            window
                .commit(&mut store, Some(&shop.schema()))
                .expect_err("nothing opened that write set as a transaction"),
            "UAR052",
        ),
    ));

    // UAR053: a log shorter than the version a window read.
    let (shop, mut store) = Fixture::seeded("band-short");
    let schema = shop.schema();
    let mut first = Transaction::open(&store);
    shop.restock(&mut store, &mut first, shop.rows.mug, 12);
    first.commit(&mut store, Some(&schema)).expect("v2");
    let backup = shop.scratch.bytes();
    let mut second = Transaction::open(&store);
    shop.restock(&mut store, &mut second, shop.rows.mug, 13);
    second.commit(&mut store, Some(&schema)).expect("v3");
    let mut believer = Transaction::open(&store);
    shop.restock(&mut store, &mut believer, shop.rows.mug, 14);
    shop.scratch.set_bytes(&backup);
    fired.push((
        code::TX_LOG_SHORT,
        refused(
            believer
                .commit(&mut store, Some(&schema))
                .expect_err("the restore took version 3 away"),
            "UAR053",
        ),
    ));

    // UAR054: a coordinator that committed through the handle while its own window was open.
    let (shop, mut store) = Fixture::seeded("band-undo");
    let mut window = Transaction::open(&store);
    store.write(shop.rows.mug, shop.field("product.stock"), Value::Int(7));
    window.absorb(&shop.bracket());
    store
        .commit_as(window.believed())
        .expect("the uncoordinated form still writes");
    let error = refuse(window.rollback(&mut store), "UAR054");
    assert_eq!(
        window.phase(),
        Phase::RolledBack,
        "the records were discarded even though the proof failed"
    );
    fired.push((code::TX_UNDO_INCOMPLETE, error));

    // UAR055: one key handed a second meaning. The decision is made against the log, which is why the scenario
    // commits the sale, drops the handle and asks again — a refusal that only worked inside the process that made
    // the call would be a cache, and a cache is what §4.3 refuses to build.
    let (shop, mut store) = Fixture::seeded("band-idempotency");
    let schema = shop.schema();
    let named = shop.naming();
    let sold = Sale::new(&shop, 2);
    let mut first = Transaction::open(&store);
    first
        .claim(&mut store, b"R-7", sold.operation, &sold.identified, &named)
        .expect("fresh");
    sell(&shop, &mut store, &mut first, &sold);
    first.commit(&mut store, Some(&schema)).expect("v2");
    drop(store);
    let mut store = shop.reopen();
    let deeper = Sale::new(&shop, 3);
    let mut clashing = Transaction::open(&store);
    fired.push((
        code::TX_IDEMPOTENCY_CONFLICT,
        refused(
            clashing
                .claim(
                    &mut store,
                    b"R-7",
                    deeper.operation,
                    &deeper.identified,
                    &named,
                )
                .expect_err("the same key, asked for three mugs"),
            "UAR055",
        ),
    ));

    // ---- the audit, from both ends ----
    for (reserved, error) in &fired {
        assert_eq!(
            error.kind.code(),
            *reserved,
            "the scenario written for {reserved} reported {}",
            error.kind.code()
        );
        assert!(
            code::TRANSACTION.contains(&error.kind.code()),
            "{reserved} is not a transaction code"
        );
        assert!(
            !code::MEMORY.contains(&error.kind.code()),
            "{reserved} belongs to the memory engine"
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
        let diagnostic = error.diagnostic();
        assert!(
            !diagnostic.hint.unwrap_or_default().is_empty(),
            "{reserved}: a refusal must say what to do about it"
        );
        assert!(!error.site.is_empty(), "{reserved}: say which side refused");
        assert!(!error.detail.is_empty(), "{reserved}: say what happened");
    }
    let untriggered: Vec<&'static str> = code::TRANSACTION
        .iter()
        .copied()
        .filter(|code| !fired.iter().any(|(fired, _)| fired == code))
        .collect();
    assert!(
        untriggered.is_empty(),
        "reserved transaction codes no decision ever reports: {untriggered:?}"
    );
    assert_eq!(
        fired.len(),
        code::TRANSACTION.len(),
        "one scenario per reserved code, and a scenario that fires two codes is two scenarios"
    );

    // The band is contiguous and in order, so a new failure mode cannot be parked in another engine's range.
    let mut numbers: Vec<u32> = fired
        .iter()
        .map(|(code, _)| {
            code.trim_start_matches("UAR")
                .parse()
                .expect("digits after UAR")
        })
        .collect();
    numbers.sort_unstable();
    assert_eq!(
        numbers,
        (50..=55).collect::<Vec<u32>>(),
        "the transaction band is UAR050 to UAR055 with no gaps"
    );
    assert!(
        code::TRANSACTION.windows(2).all(|pair| pair[0] < pair[1]),
        "the band is listed in code order"
    );

    // Which side refused is part of the report, so a person reading one line knows which file to look at.
    let sites: Vec<&str> = fired.iter().map(|(_, error)| error.site).collect();
    assert_eq!(
        sites,
        vec![
            "transaction",
            "journal",
            "transaction",
            "journal",
            "rollback",
            "transaction"
        ],
        "{sites:?}"
    );

    // And the split a caller routes on: which refusals asking again can clear.
    for kind in [
        Kind::VersionConflict,
        Kind::NotOpen,
        Kind::IdempotencyConflict,
    ] {
        assert!(
            kind.is_caller_fault(),
            "{kind:?} is an ordering mistake, and the bytes are what they should be"
        );
    }
    for kind in [Kind::LogSpliced, Kind::LogShort, Kind::UndoIncomplete] {
        assert!(
            !kind.is_caller_fault(),
            "{kind:?} means the log and this process disagree about what happened"
        );
    }

    // ---- and the other direction: a dependency refusal never enters this band ----
    // The audit so far proves no foreign code is reported as a transaction one. `Failure` has a third arm for the
    // engine that owns the derived answers a window is holding, so the claim has to hold in both directions, and it
    // has to hold for the *routing* rather than only the constant: a caller matching on the arm and a caller
    // asking `band()` must be sent to the same engine. UAR060–UAR063 are proven in `tests/dependency.rs`; this one
    // is the code that only a coordinator holding a transaction can produce.
    let (shop, mut store) = Fixture::seeded("band-reactive");
    let schema = shop.schema();
    let mug = shop.rows.mug;
    let stock = shop.field("product.stock");
    let reserved = shop.field("product.reserved");
    let available = Observer::Derived(shop.symbol("shop.prop.product.available"));
    let held = Held::instance(mug);
    let mut basis = Basis::new();
    basis.push(Part::cell(stock, mug, Some(Value::Int(10))));
    basis.push(Part::cell(reserved, mug, Some(Value::Int(3))));
    let mut window = Transaction::open(&store);
    window.absorb(&shop.bracket());
    let hoped = store.version() + 1;
    let early = window
        .note_answer(
            &mut store,
            available,
            held,
            Entry::new(Value::Int(7), basis.clone(), hoped),
        )
        .expect_err("version 2 is a hope here, not a state");
    let rejected = match &early {
        Failure::Reactive(error) => error,
        other => panic!("a cache refusal is neither a decision nor a file: {other:?}"),
    };
    assert_eq!(
        rejected.kind,
        DependencyKind::AnswerUncommitted,
        "the arm carries the dependency engine's own kind, not a transaction one wearing its code"
    );
    assert_eq!(early.code(), code::DEP_ANSWER_UNCOMMITTED);
    assert_eq!(
        early.band(),
        Some("dependency"),
        "the arm says which engine refused and the band proves it: {early:?}"
    );
    assert!(
        !code::TRANSACTION.contains(&early.code()),
        "a derived answer's trust is not a transaction decision"
    );
    assert!(
        !code::MEMORY.contains(&early.code()) && !code::EXECUTION.contains(&early.code()),
        "nor is it the file's integrity or an instruction's failure"
    );
    assert!(code::DEPENDENCY.contains(&early.code()));
    assert!(code::is_runtime(early.code()), "UAR064");
    assert!(code::ALL.contains(&early.code()), "UAR064 is listed");
    assert!(
        early.is_caller_fault(),
        "the only dependency refusal a retry can clear, because nothing moved"
    );
    assert!(
        !early.diagnostic().hint.unwrap_or_default().is_empty(),
        "and it says what to do instead"
    );
    assert!(
        store.answers().is_empty(),
        "a refusal caches nothing: an answer may not survive the question that refused it"
    );
    assert_eq!(
        store.staged().len(),
        0,
        "and it stages no record, because the refusal is about an answer rather than a write"
    );
    assert!(
        window.changes().is_none(),
        "a window that has not committed has no change set to hand over"
    );

    // The commit is what turns the hoped-for version into the acknowledged one, so the same entry is then kept:
    // the refusal was an ordering complaint, not a damaged cache.
    shop.restock(&mut store, &mut window, mug, 11);
    let receipt = window
        .commit(&mut store, Some(&schema))
        .expect("the window still believes version 1, which is what it read");
    assert_eq!(pair(&receipt), (1, 2));
    assert_eq!(
        receipt.changes.changes().to_vec(),
        vec![Change::Cell {
            field: stock,
            obj: mug
        }],
        "the receipt names the cell the transaction made durable"
    );
    let acknowledged = store.version();
    window
        .note_answer(
            &mut store,
            available,
            held,
            Entry::new(Value::Int(8), basis, acknowledged),
        )
        .expect("eleven minus three, at a version the log has proved");
    assert_eq!(store.answers().len(), 1, "and it is held");
    assert_eq!(
        window.changes().map(Delta::changes),
        Some(receipt.changes.changes()),
        "the window keeps the delta its own commit produced, so a caller need not have kept the receipt"
    );
}
