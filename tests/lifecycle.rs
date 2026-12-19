//! Milestone 8's 8D integration: one directory, three commands, one word.
//!
//! # What this file holds that a unit test cannot
//!
//! `src/lifecycle/` checks its decision in one address space, where a header is a struct and a contradiction is
//! two lines. That is the right place for the ordering table — and it is the wrong place for the promise the
//! phase is actually about, which is that **`uar run`, `uar ui` and `uar memory` agree**. Agreement between three
//! processes about one directory is only observable from outside: each command has its own argument parsing, its
//! own exit-code line, its own report, and each used to own its own copy of the storage format number. So every
//! scenario below writes real bytes into a real directory and asks the real binary what it thinks of it.
//!
//! # The six verdicts a caller can actually meet
//!
//! | scenario | word | code | exit |
//! |---|---|---|---|
//! | the command that acts found nothing to open | `fresh` | — | 0 |
//! | the header, scheme, application and version all agree | `current` | — | 0 |
//! | the version moved and a declared step carries it | `migrated` | — | 0, and only a command that acts meets it |
//! | another application owns the directory | `refused` | `UAR034` | 2 for `run`/`ui`, 1 for `memory` |
//! | every identity in the file means something else | `refused` | `UAR033` | as above |
//! | the schema version moved with no declared migration | `refused` | `UAR035` | as above |
//! | the layout is one this build cannot read | `refused` | `UAR032` | as above |
//!
//! The exit codes differ on purpose and the *word* does not: a command that could not run is a mistake in the
//! invocation, while `memory` ran and got an answer about a file. That is the distinction milestone 3 drew and 8D
//! keeps, and it is why `lifecycle` is a key in both shapes rather than a verdict that replaces one. `migrated` is
//! the one verdict a report cannot reach: carrying a store changes it, so only `run` is offered the step — which is
//! why the migration rows below see `ui` and `memory` refuse an uncarried directory with `UAR035` and then agree
//! with `run` once it has been carried.
//!
//! # What is asserted about every refusal
//!
//! Three things, and the third is the reason the phase exists: the same code, the same location and **the same
//! sentence**. A refusal of a foreign directory that reads differently in two reports is a failure no amount of
//! further checking makes safe, so `run`'s `lifecycle.detail`, `ui`'s and `memory`'s are compared to each other
//! rather than to a string written here. The refused directory is also proven untouched — being refused must not
//! be an excuse to write.
//!
//! # The two claims that hold the design in place
//!
//! [`shutdown`](uar::lifecycle::shutdown)'s report is re-read by `uar memory`, in a second process, from the file
//! it describes — a closing session may not be the only witness to what it closed. And the module direction is
//! audited as text: lifecycle consults the engines below it and none of them consult it, which is the one property
//! that quietly rots first.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use uar::diagnostic::code;
use uar::execution::{Host, Runtime};
use uar::lifecycle::{Failure, Opening, Verdict, expect, shutdown, startup};
use uar::memory::{LOCK_FILE, STORE_FORMAT, Store, StoreHeader};
use uar::value::Value as Literal;

const ACCEPTED: i32 = 0;
const REJECTED: i32 = 1;
const CANNOT_RUN: i32 = 2;

struct Run {
    code: i32,
    out: String,
    err: String,
}

impl Run {
    fn of(args: &[&str]) -> Run {
        let run = Command::new(env!("CARGO_BIN_EXE_uar"))
            .args(args)
            .output()
            .expect("cargo builds the `uar` binary before this test runs");
        Run {
            code: run.status.code().expect("the process exits with a code"),
            out: String::from_utf8_lossy(&run.stdout).into_owned(),
            err: String::from_utf8_lossy(&run.stderr).into_owned(),
        }
    }

    /// The one-document contract, held to here as everywhere else: a verdict printed beside the JSON would turn
    /// stdout into a stream, which is the mistake a report about `lifecycle` cannot afford to make.
    fn document(&self) -> Value {
        assert!(
            self.err.is_empty(),
            "--json folds diagnostics into the document, but stderr held {:?}",
            self.err
        );
        let trimmed = self.out.trim();
        assert!(
            trimmed.starts_with('{') && trimmed.ends_with('}'),
            "stdout must be exactly one JSON object, got {trimmed:?}"
        );
        serde_json::from_str(trimmed).expect("stdout is one JSON document")
    }
}

fn shop() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples/shop.uar")
        .to_str()
        .expect("fixture paths are unicode")
        .to_string()
}

/// A directory of one scenario's making, removed again. These tests write stores on purpose, so the helper that
/// names them has to clean up after them.
struct Stock {
    dir: PathBuf,
}

impl Stock {
    fn new(tag: &str) -> Stock {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("uar-lifecycle-{}-{tag}-{nth}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Stock { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    fn text(&self) -> String {
        self.dir.display().to_string()
    }

    fn bytes(&self) -> u64 {
        std::fs::metadata(Store::journal_path(&self.dir))
            .expect("the store wrote its journal")
            .len()
    }

    /// The log exactly as the file holds it. `bytes` answers *how much* a command cost a store; this answers
    /// *where* it paid it, which is the difference between an append and a rewrite — and 8E's promise is that a
    /// migration is only ever an append.
    fn journal(&self) -> Vec<u8> {
        std::fs::read(Store::journal_path(&self.dir)).expect("the store wrote its journal")
    }
}

impl Drop for Stock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// shop, loaded as a library — the only honest source of the identities a store is written against, and of the
/// header a store is believed to hold.
fn runtime() -> Runtime {
    let source =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shop.uar"))
            .expect("the shop example ships with the crate");
    let (artifact, diagnostics) = uar::build_verbose(&source);
    assert!(
        !diagnostics.has_errors(),
        "shop must build: {:?}",
        diagnostics.items()
    );
    Runtime::new(artifact.expect("an accepted definition produces an artifact")).expect("it loads")
}

/// What this definition requires a directory to claim. Taken from the engine rather than spelled out, so a test
/// cannot create a store that is refused for a reason it did not intend.
fn header(rt: &Runtime) -> StoreHeader {
    expect(&rt.ir)
}

/// Two products, in one transaction — the smallest state whose audit is worth reading.
fn stocked(rt: &Runtime, stock: &Stock) -> Store {
    writing(rt, stock, header(rt), None)
}

/// A store whose header disagrees with the definition in exactly one way, chosen by `lie`.
///
/// The state under the lying header is real, and on purpose: an empty journal would make "nothing past the header
/// was ever interpreted" unfalsifiable, which is the promise the scenario about an undeclared cell has to be able
/// to break.
fn deviating(rt: &Runtime, stock: &Stock, lie: impl FnOnce(&mut StoreHeader)) -> Store {
    let mut ask = header(rt);
    lie(&mut ask);
    writing(rt, stock, ask, None)
}

/// The same, holding one cell more than the definition declares, under a header `lie` picks.
///
/// The undeclared field is what a *record* check would catch, so it makes the header verdict's ordering observable
/// rather than asserted: agree on the header and the cell becomes the news; lie about the header and the cell is
/// never reached.
fn haunted(
    rt: &Runtime,
    stock: &Stock,
    lie: impl FnOnce(&mut StoreHeader),
    ghost: uar::identity::SymbolId,
) -> Store {
    let mut ask = header(rt);
    lie(&mut ask);
    writing(rt, stock, ask, Some(ghost))
}

/// Write `ask` into the directory and stock it. The header is the caller's rather than this function's, which is
/// how a store comes to claim something this definition never said.
fn writing(
    rt: &Runtime,
    stock: &Stock,
    ask: StoreHeader,
    undeclared: Option<uar::identity::SymbolId>,
) -> Store {
    let mut store = Store::create(stock.path(), &ask).expect("a store can be initialized");
    let product = rt.unit("product").expect("shop declares a product unit");
    for (sku, name, held) in [("MUG-1", "Mug", 10), ("CUP-2", "Cup", 4)] {
        let row = store.create(product);
        for (field, value) in [
            ("product.sku", Literal::text(sku)),
            ("product.name", Literal::text(name)),
            ("product.price", Literal::decimal(1250, 2)),
            ("product.stock", Literal::Int(held)),
            ("product.reserved", Literal::Int(3)),
            ("product.listed", Literal::Bool(true)),
        ] {
            store.write(
                row,
                rt.field(field).expect("shop declares the field"),
                value,
            );
        }
        if let Some(ghost) = undeclared {
            store.write(row, ghost, Literal::text("never declared"));
        }
    }
    store.commit().expect("the shelf is one transaction");
    store
}

/// The three commands that touch a directory, as a caller would run them, in `--json` mode.
fn all_three(dir: &str) -> (Value, Value, Value) {
    let file = shop();
    let acted = Run::of(&[
        "run",
        &file,
        "list_products",
        "--as",
        "shopper",
        "--state",
        dir,
        "--json",
    ]);
    let audited = Run::of(&["memory", &file, "--state", dir, "--json"]);
    let painted = Run::of(&["ui", &file, "--state", dir, "--view", "counter", "--json"]);
    (acted.document(), audited.document(), painted.document())
}

/// The verdict block, from whichever document a command produced.
fn verdict(document: &Value) -> &Value {
    &document["lifecycle"]
}

// --------------------------------------------------------------------------- the two words a store can be

#[test]
fn one_directory_gets_one_word_from_the_three_commands_that_touch_it() {
    // The acceptance case for the whole phase, in one directory: after a `run` has created it, `run`, `memory` and
    // `ui` must say the same word about it, carry the same cost beside the word, and never disagree because one of
    // them happened to ask the store's questions in a different order.
    let file = shop();
    let stock = Stock::new("agree");
    let dir = stock.text();

    let first = Run::of(&[
        "run",
        &file,
        "list_products",
        "--as",
        "shopper",
        "--state",
        &dir,
        "--json",
    ]);
    assert_eq!(first.code, ACCEPTED, "stderr said {}", first.err);
    assert_eq!(
        verdict(&first.document())["verdict"],
        "fresh",
        "the command that acts found nothing to open and says so"
    );

    let (acted, audited, painted) = all_three(&dir);
    for (name, document) in [("run", &acted), ("memory", &audited), ("ui", &painted)] {
        assert_eq!(
            verdict(document)["verdict"],
            "current",
            "`{name}` described an existing store differently"
        );
        assert_eq!(
            verdict(document)["snapshot"],
            acted["lifecycle"]["snapshot"],
            "`{name}` printed a different cost beside the same word"
        );
    }
    // The snapshot block is the policy, not a copy of a report: aborting restores the clone, checkpoints are held
    // to the floor `memory` prunes to, and no orderly shutdown is required.
    let snapshot = &acted["lifecycle"]["snapshot"];
    assert_eq!(snapshot["on_abort"], "clone");
    assert_eq!(
        snapshot["checkpoints"].as_u64(),
        Some(uar::memory::KEEP_CHECKPOINTS as u64),
        "the report carries the pruning floor rather than a number of its own"
    );
    assert_eq!(snapshot["shutdown_required"], false);

    // Text mode says the same thing, and `run` leads the file's numbers with the verdict: what the directory *was*
    // is the question a caller of `--state` asked, and it is answered before the version is printed.
    let said = Run::of(&[
        "run",
        &file,
        "list_products",
        "--as",
        "shopper",
        "--state",
        &dir,
    ]);
    assert_eq!(said.code, ACCEPTED, "stderr said {}", said.err);
    let lines = said.out.lines().collect::<Vec<_>>();
    let at = lines
        .iter()
        .position(|line| line.starts_with("  lifecycle  current"))
        .unwrap_or_else(|| {
            panic!(
                "`run` printed no verdict for the store it wrote to: {:?}",
                said.out
            )
        });
    assert!(
        lines[at + 1].starts_with("  memory"),
        "the verdict does not lead the file's numbers: {lines:?}"
    );
    // The same directory, the same sentence, character for character, from the command whose whole job is
    // describing files. This is the claim the phase is named for.
    let told = Run::of(&["memory", &file, "--state", &dir]);
    assert_eq!(told.code, ACCEPTED, "stderr said {}", told.err);
    assert!(
        told.out.lines().any(|line| line == lines[at]),
        "`memory` printed a different sentence for the same directory: {:?}",
        told.out
    );
    // `ui`'s text form is the frame and nothing else: `uar ui … > frame` either holds a frame or holds nothing and
    // a reason beside it, so its verdict travels in the document only.
    let painted = Run::of(&["ui", &file, "--state", &dir, "--view", "counter"]);
    assert_eq!(painted.code, ACCEPTED, "stderr said {}", painted.err);
    assert!(
        !painted.out.contains("lifecycle"),
        "a banner would break the redirect: {:?}",
        painted.out
    );
}

#[test]
fn a_directory_that_is_not_there_is_fresh_only_to_the_command_that_acts() {
    // `fresh` is a verdict about an ask, not about a path. A reporting command that initialized a store would end
    // up certifying a typo as an empty answer, which is the accident [`Opening::READ`] exists to prevent.
    let acting = Stock::new("acts");
    let absent = Stock::new("absent");
    assert!(!acting.path().exists() && !absent.path().exists());

    let file = shop();
    let made = Run::of(&[
        "run",
        &file,
        "list_products",
        "--as",
        "shopper",
        "--state",
        &acting.text(),
        "--json",
    ]);
    assert_eq!(made.code, ACCEPTED, "stderr said {}", made.err);
    assert_eq!(verdict(&made.document())["verdict"], "fresh");
    // Exactly one state file: the journal, and no checkpoint nobody asked for. A claim is a handle's name rather
    // than state, so it is filtered here — `tests/lock.rs` is where the file itself is asserted.
    let entries: Vec<String> = std::fs::read_dir(acting.path())
        .expect("made")
        .map(|entry| {
            entry
                .expect("one readable entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name != LOCK_FILE)
        .collect();
    assert_eq!(entries, ["state.uamj"], "a run wrote {entries:?}");

    // Two commands, two exit codes and one word. `memory` ran and got an answer about a file; `ui` could not run
    // at all. The codes differing is milestone 3's distinction, and 8D keeps it while making the *verdict* common
    // to both.
    for (command, expected) in [("memory", REJECTED), ("ui", CANNOT_RUN)] {
        let dir = absent.text();
        let mut args = vec![command, &file, "--state", &dir, "--json"];
        // `--view` names the frame `ui` paints. Handing it to `memory` is a different refusal entirely, and this
        // test must not quietly become that one.
        if command == "ui" {
            args.extend(["--view", "counter"]);
        }
        let refused = Run::of(&args);
        assert_eq!(
            refused.code, expected,
            "`{command}` reported a store that does not exist"
        );
        let document = refused.document();
        assert_eq!(verdict(&document)["verdict"], "refused");
        assert_eq!(document["lifecycle"]["code"], code::MEM_UNREADABLE);
        assert!(
            !matches!(document["lifecycle"]["verdict"].as_str(), Some("fresh")),
            "`{command}` was allowed to make what it was asked to describe"
        );
    }
    assert!(
        !absent.path().exists(),
        "a reporting command wrote into a directory it was only asked about"
    );
}

// --------------------------------------------------------------------------- one refusal, one sentence

/// The claim every scenario below ends with: one location, one remedy and one sentence across three commands.
///
/// "One code" is not among those claims, and one row proves why: an unreadable layout is the single contradiction
/// whose *band* changes with the ask, and the three commands do not all make the same ask. `run` offers to migrate,
/// so it is told that no migration reaches across a layout; `memory` and `ui` report a state and keep the store's
/// own code. Every other disagreement is about meaning, which an offer to migrate says nothing about.
///
/// Returns `memory`'s document, because the scenarios that go on to audit the same directory again need
/// something to compare the second answer with.
fn one_sentence(dir: &str, expected: &'static str) -> Value {
    /// What a command that asked for a migration reports about a directory a read-only ask refuses with `expected`.
    fn offered(expected: &'static str) -> &'static str {
        if expected == code::MEM_FORMAT_UNSUPPORTED {
            code::LIF_FORMAT_UNMIGRATABLE
        } else {
            expected
        }
    }
    let acted_code = offered(expected);
    let file = shop();
    let acted = Run::of(&[
        "run",
        &file,
        "list_products",
        "--as",
        "shopper",
        "--state",
        dir,
        "--json",
    ]);
    assert_eq!(
        acted.code, CANNOT_RUN,
        "nothing executed, so the command is at fault: {}",
        acted.out
    );
    let audited = Run::of(&["memory", &file, "--state", dir, "--json"]);
    assert_eq!(
        audited.code, REJECTED,
        "the verdict is about the file, not the command"
    );
    let painted = Run::of(&["ui", &file, "--state", dir, "--view", "counter", "--json"]);
    assert_eq!(painted.code, CANNOT_RUN, "nothing was painted either");

    let (acted, audited, painted) = (acted.document(), audited.document(), painted.document());
    for (name, document, at) in [
        ("run", &acted, acted_code),
        ("memory", &audited, expected),
        ("ui", &painted, expected),
    ] {
        let block = verdict(document);
        assert_eq!(
            block["verdict"], "refused",
            "`{name}` did not refuse: {block}"
        );
        assert_eq!(block["code"], at, "`{name}` reported a different band");
        assert!(
            block["location"]
                .as_str()
                .is_some_and(|at| at.starts_with("store.header")),
            "`{name}` pointed somewhere other than the header field that disagrees: {block}"
        );
        assert!(
            !block["detail"].as_str().is_some_and(str::is_empty),
            "`{name}` refused without saying why"
        );
        assert!(
            block["help"].is_string(),
            "`{name}` refused without a remedy: {block}"
        );
    }
    // The sentence is shared by the commands that asked the same question. `run` is the one that asked something
    // else — an offer to repair — so its words may differ, and the two read-only commands may not.
    assert_eq!(
        audited["lifecycle"]["detail"], painted["lifecycle"]["detail"],
        "two commands, two sentences for one file"
    );
    if expected == acted_code {
        assert_eq!(
            acted["lifecycle"]["detail"], painted["lifecycle"]["detail"],
            "one ask, two sentences for one file"
        );
    }
    // `memory` also reports it the way it always has, in its own `failure` block — and the two must be one
    // finding rather than the same problem described twice in two voices.
    assert_eq!(audited["failure"]["code"], expected);
    assert_eq!(
        audited["failure"]["message"],
        painted["lifecycle"]["detail"]
    );
    assert_eq!(audited["status"], "not believed");
    // The `error` line a person reads carries the store's sentence too, so a refusal cannot be quieter in text
    // than it is in JSON.
    assert!(
        acted["error"]
            .as_str()
            .is_some_and(|text| text.contains("holds no usable store")
                && text.contains(acted["lifecycle"]["detail"].as_str().expect("a detail"))),
        "{acted}"
    );
    audited
}

#[test]
fn another_applications_directory_is_refused_without_being_interpreted() {
    let rt = runtime();
    let stock = Stock::new("foreign");
    let store = deviating(&rt, &stock, |header| {
        header.app = uar::identity::fingerprint("someone.elses.app");
    });
    let before = store.journal_bytes();
    drop(store);
    drop(rt);

    let audited = one_sentence(&stock.text(), code::MEM_APP_MISMATCH);
    let file = shop();
    // Being refused is not an invitation to repair: the directory is exactly as the other application left it.
    assert_eq!(stock.bytes(), before, "`run` changed a store it refused");
    // And the answer does not drift with the asking: two audits of one contradiction are one report.
    let again = Run::of(&["memory", &file, "--state", &stock.text(), "--json"]).document();
    assert_eq!(
        again["lifecycle"], audited["lifecycle"],
        "one answer, twice"
    );
}

#[test]
fn a_different_identity_scheme_is_refused_rather_than_translated() {
    // Every identity in the file means something else, so there is nothing to map it back to: this is the refusal
    // whose remedy is not "ask again", and the report has to say so.
    let rt = runtime();
    let stock = Stock::new("scheme");
    let store = deviating(&rt, &stock, |header| header.identity_scheme += 1);
    let before = store.journal_bytes();
    drop(store);
    drop(rt);
    one_sentence(&stock.text(), code::MEM_SCHEME_MISMATCH);
    assert_eq!(
        stock.bytes(),
        before,
        "a scheme this build cannot read was not made readable"
    );
}

#[test]
fn a_moved_schema_version_is_refused_and_not_migrated() {
    // Until a definition *states* a migration, a version difference is the store's refusal and not lifecycle's
    // invitation. `migrated` appearing here would mean state moved on an inference nobody declared.
    let rt = runtime();
    let stock = Stock::new("version");
    let store = deviating(&rt, &stock, |header| header.version.patch += 1);
    let before = store.journal_bytes();
    drop(store);
    drop(rt);
    one_sentence(&stock.text(), code::MEM_VERSION_MISMATCH);
    let document = Run::of(&["memory", &shop(), "--state", &stock.text(), "--json"]).document();
    assert_ne!(
        verdict(&document)["verdict"],
        "migrated",
        "the store was carried across a version no migration was declared for"
    );
    assert_eq!(stock.bytes(), before);
}

#[test]
fn an_unknown_layout_is_refused_before_any_record_is_guessed_at() {
    // A format this build cannot read makes the fields after it uninterpretable, which is why the refusal names
    // the format and never the version that happens to sit behind it — and why the records are not replayed to
    // find out.
    let rt = runtime();
    let stock = Stock::new("format");
    let store = deviating(&rt, &stock, |header| header.format = STORE_FORMAT + 1);
    let before = store.journal_bytes();
    drop(store);
    drop(rt);
    one_sentence(&stock.text(), code::MEM_FORMAT_UNSUPPORTED);
    assert_eq!(
        stock.bytes(),
        before,
        "an unreadable log was rewritten rather than refused"
    );
}

// --------------------------------------------------------------------------- a declared step
//
// Everything above is about a definition that says nothing about how its state moved, which is why a version
// difference is a refusal. 8E gives an author a way to say it:
//
// ```json
// "migrations": [ { "from": "0.1.0", "to": "0.2.0",
//                   "renames": [ { "from": "product.stock", "to": "product.stock_on_hand" } ] } ]
// ```
//
// `examples/shop_v2.uar` is `examples/shop.uar` with exactly that sentence, one renamed property and a version
// bump — and nothing else: `tests/cli.rs`'s
// `version_two_compiles_to_the_first_versions_image_except_for_the_name_that_moved` compares the two compiled
// images and finds only the renamed path. So what follows is about *state*, and every directory here is one the
// v1 definition wrote.

/// shop at 0.2.0, as a path a command line can take.
fn shop_v2() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples/shop_v2.uar")
        .to_str()
        .expect("fixture paths are unicode")
        .to_string()
}

/// The v2 example with a rewritten `migrations` block, saved beside the store it will be pointed at.
///
/// Rewritten as JSON rather than as text so that a row states the *declaration* it is testing — "the step
/// renames a unit" — instead of a span of characters that breaks the next time the example is reformatted.
fn declared(stock: &Stock, name: &str, steps: Value) -> String {
    let mut document = variant_source();
    document["migrations"] = steps;
    saved(stock, name, document)
}

/// The v2 example with its `migrations` key gone: the rename declared in the units and nowhere else.
fn undeclared(stock: &Stock, name: &str) -> String {
    let mut document = variant_source();
    document
        .as_object_mut()
        .expect("a definition is one object")
        .remove("migrations");
    saved(stock, name, document)
}

fn variant_source() -> Value {
    serde_json::from_str(
        &std::fs::read_to_string(shop_v2()).expect("the v2 example ships with the crate"),
    )
    .expect("the v2 example is one JSON document")
}

fn saved(stock: &Stock, name: &str, document: Value) -> String {
    let file = stock.path().join(format!("{name}.uar"));
    std::fs::write(&file, document.to_string()).expect("a variant definition can be written");
    file.to_str()
        .expect("fixture paths are unicode")
        .to_string()
}

/// One answer column of a `run` document, found by the canonical path the column names itself by.
fn column(document: &Value, path: &str) -> Vec<String> {
    let columns = document["columns"]
        .as_array()
        .expect("a run answers in columns");
    let column = columns
        .iter()
        .find(|column| column["column"] == path)
        .unwrap_or_else(|| panic!("no {path} column in {document}"));
    column["values"]
        .as_array()
        .expect("a column holds values")
        .iter()
        .map(|value| {
            value
                .as_str()
                .expect("values are printed as text")
                .to_string()
        })
        .collect()
}

/// The records the last transactions left, as `uar memory` describes them.
fn records(document: &Value) -> Vec<String> {
    document["history"]
        .as_array()
        .expect("a verified audit reports its transactions")
        .iter()
        .flat_map(|frame| {
            frame["records"]
                .as_array()
                .expect("a frame holds records")
                .iter()
                .map(|record| {
                    record
                        .as_str()
                        .expect("a record is a sentence about one cell")
                        .to_string()
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// One directory, three commands, a definition other than the one `one_sentence` uses.
///
/// Two codes, because two questions are being asked: `acted` is what the command that *offers* to carry a step
/// reports, `read` what the two commands that only describe a store report. They are the same code exactly when
/// no step was declared — the refusal is then the file's own — and differ when lifecycle said no to a step an
/// author had stated, which is the `Opening` distinction 8E made load-bearing.
fn refused_under(dir: &str, file: &str, acted: &str, read: &str) -> (Value, Value) {
    let running = Run::of(&[
        "run",
        file,
        "list_products",
        "--as",
        "shopper",
        "--state",
        dir,
        "--json",
    ]);
    assert_eq!(
        running.code, CANNOT_RUN,
        "a store this build will not bring up is a mistake in the command: {}",
        running.out
    );
    let auditing = Run::of(&["memory", file, "--state", dir, "--json"]);
    assert_eq!(auditing.code, REJECTED, "{}", auditing.out);
    let painting = Run::of(&["ui", file, "--state", dir, "--view", "counter", "--json"]);
    assert_eq!(painting.code, CANNOT_RUN, "{}", painting.out);

    let (acting, audited, painted) = (running.document(), auditing.document(), painting.document());
    for (name, document, expected) in [
        ("run", &acting, acted),
        ("memory", &audited, read),
        ("ui", &painted, read),
    ] {
        assert_eq!(
            verdict(document)["verdict"],
            "refused",
            "`{name}` did not refuse: {document}"
        );
        assert_eq!(
            verdict(document)["code"],
            expected,
            "`{name}` blamed the wrong engine: {document}"
        );
    }
    // The two commands that only ever read one directory agree on the sentence as well as the code.
    assert_eq!(
        audited["lifecycle"]["detail"], painted["lifecycle"]["detail"],
        "two read-only commands, two sentences for one file"
    );
    assert_eq!(audited["failure"]["code"], read);
    assert_eq!(audited["status"], "not believed");
    (acting, audited)
}

#[test]
fn a_declared_step_carries_a_store_and_says_so() {
    // The rename from §4.5's own example, run end to end: `product.stock` becomes `product.stock_on_hand`, the
    // values move with it, the instances do not move at all, and the log is the only place the change is written.
    let rt = runtime();
    let stock = Stock::new("carried");
    let shelf = stocked(&rt, &stock);
    let written = shelf.journal_bytes();
    drop(shelf);
    let before = stock.journal();
    drop(rt);
    let (dir, file) = (stock.text(), shop_v2());

    let carried = Run::of(&[
        "run",
        &file,
        "list_products",
        "--as",
        "shopper",
        "--state",
        &dir,
        "--json",
    ])
    .document();
    assert_eq!(
        verdict(&carried)["verdict"],
        "migrated",
        "a declared step is spent, not merely noticed: {carried}"
    );
    assert_eq!(carried["status"], "executed");
    assert_eq!(
        column(&carried, "shop.prop.product.sku"),
        ["MUG-1", "CUP-2"],
        "the shelf the old definition stocked"
    );
    assert_eq!(
        column(&carried, "shop.prop.product.available"),
        ["7", "1"],
        "ten less three and four less three, derived from values stored under a name this version declares"
    );
    assert_eq!(
        carried["state"]["objects"], 2,
        "renaming a field is not creating rows"
    );

    let audited = Run::of(&["memory", &file, "--state", &dir, "--json"]).document();
    assert_eq!(audited["status"], "verified", "{audited}");
    assert_eq!(
        verdict(&audited)["verdict"],
        "current",
        "a store the build carried is at the version its records reached, which is what a second process reads"
    );
    assert_eq!(audited["header"]["schema"], "0.2.0");
    assert_eq!(
        audited["migration"],
        serde_json::json!({
            "created": "0.1.0",
            "reached": "0.2.0",
            "transactions": 1,
            "steps": [{ "from": "0.1.0", "to": "0.2.0" }],
        }),
        "{audited}"
    );
    assert_eq!(audited["state"]["objects"], 2);
    assert_eq!(
        audited["state"]["cells"], 12,
        "two products of six stored fields, moved and not multiplied"
    );

    // The step as a fact in the log: the old name let go, the same value kept under the new one, and the upgrade
    // that says why the two numbers differ. `product-1` in all three lines is the instance-preservation claim —
    // the row was never minted again, so nothing pointing at it had to be rewritten either.
    let lines = records(&audited);
    for said in [
        "create product-1",
        "set product-1.stock = 10",
        "unset product-1.stock",
        "set product-1.stock_on_hand = 10",
        "migrate 0.1.0 -> 0.2.0",
    ] {
        assert!(
            lines.iter().any(|line| line == said),
            "{said} is missing: {lines:?}"
        );
    }

    // The header still states where the store was created, and `memory` says so in its own field: the version a
    // reader wants is `header.schema`, and `migration.created` is the history. Both are true of one file because
    // no byte above the records had to change for the second one to be honest.
    assert!(
        audited["header"]["schema"] != audited["migration"]["created"],
        "{audited}"
    );
    // The one difference between a store and a definition that 8E cannot settle: a carried store's header still
    // fingerprints the definition that *created* it, so the build that migrated it looks like one whose logic
    // moved. Named in `lifecycle`'s module doc and reported as the warning it is, never as a refusal.
    assert_eq!(audited["header"]["logic_changed"], true);
    assert_eq!(audited["warning"]["code"], code::MEM_LOGIC_CHANGED);

    // And the file: the step cost frames and nothing else. Everything below the migration is byte for byte what
    // the old definition wrote, which is the "no window in which a store is half-migrated" argument made visible.
    assert!(
        stock.bytes() > written,
        "a migration that moved cells wrote no transaction"
    );
    let after = stock.journal();
    assert_eq!(
        &after[..before.len()],
        &before[..],
        "the step rewrote history instead of appending to it"
    );
}

#[test]
fn a_carried_store_is_the_state_the_next_process_finds() {
    // `migrated` is a verdict about one step, not a permanent condition of the file: the version lives in the
    // records, so the next process folds it and needs nothing. That is also the whole reason the migration is a
    // record rather than a header edit.
    let rt = runtime();
    let stock = Stock::new("restarted");
    let shelf = stocked(&rt, &stock);
    drop(shelf);
    drop(rt);
    let (dir, file) = (stock.text(), shop_v2());

    let once = Run::of(&[
        "run",
        &file,
        "list_products",
        "--as",
        "shopper",
        "--state",
        &dir,
        "--json",
    ])
    .document();
    assert_eq!(verdict(&once)["verdict"], "migrated", "{once}");
    let carried = stock.journal();

    let twice = Run::of(&[
        "run",
        &file,
        "list_products",
        "--as",
        "shopper",
        "--state",
        &dir,
        "--json",
    ])
    .document();
    assert_eq!(
        verdict(&twice)["verdict"],
        "current",
        "a second process offered the same step: {twice}"
    );
    assert_eq!(column(&twice, "shop.prop.product.available"), ["7", "1"]);
    assert_eq!(
        stock.journal(),
        carried,
        "a store that needed no step was migrated again, and wrote something"
    );

    // The claim §8E's "preserve existing instances" actually makes: not that the rows still exist, but that the
    // shop means the same row when it says `MUG-1`. A find by the unique sku resolves the instance the old
    // definition made, the body writes through the new name, and the derivation follows.
    let restocked = Run::of(&[
        "run",
        &file,
        "add_stock",
        "sku=MUG-1",
        "quantity=5",
        "--as",
        "clerk",
        "--state",
        &dir,
        "--json",
    ])
    .document();
    assert_eq!(verdict(&restocked)["verdict"], "current");
    assert_eq!(restocked["status"], "executed", "{restocked}");
    let listed = Run::of(&[
        "run",
        &file,
        "list_products",
        "--as",
        "shopper",
        "--state",
        &dir,
        "--json",
    ])
    .document();
    assert_eq!(
        column(&listed, "shop.prop.product.available"),
        ["12", "1"],
        "the delivery reached the row that already existed"
    );

    // Three commands, one word, now that the directory is at the version all of them read.
    let audited = Run::of(&["memory", &file, "--state", &dir, "--json"]).document();
    assert_eq!(
        audited["migration"]["transactions"], 1,
        "only the step was ever a migration"
    );
    assert_eq!(
        audited["journal"]["commits"], 3,
        "the shelf, the step, the delivery"
    );
    let painted =
        Run::of(&["ui", &file, "--state", &dir, "--view", "counter", "--json"]).document();
    assert_eq!(verdict(&audited)["verdict"], "current");
    assert_eq!(verdict(&painted)["verdict"], "current");
}

#[test]
fn the_definition_that_made_a_store_is_refused_by_the_state_it_left_behind() {
    // The negative proof the design gives for free. `check_against` compares the *replayed* version, so a carried
    // store refuses the definition that wrote it: nothing was destroyed and no byte was rewritten, and yet the
    // older build is the one that can no longer claim the directory. That is a migration being one-way in the
    // report rather than in the file.
    let rt = runtime();
    let stock = Stock::new("downgrade");
    let shelf = stocked(&rt, &stock);
    drop(shelf);
    drop(rt);
    let dir = stock.text();
    let carried = Run::of(&[
        "run",
        &shop_v2(),
        "list_products",
        "--as",
        "shopper",
        "--state",
        &dir,
        "--json",
    ])
    .document();
    assert_eq!(verdict(&carried)["verdict"], "migrated");
    let written = stock.journal();

    let (acted, _) = refused_under(
        &dir,
        &shop(),
        code::MEM_VERSION_MISMATCH,
        code::MEM_VERSION_MISMATCH,
    );
    assert!(
        acted["lifecycle"]["detail"]
            .as_str()
            .is_some_and(|text| text.contains("0.2.0") && text.contains("0.1.0")),
        "the refusal has to state both numbers, or it cannot be acted on: {acted}"
    );
    assert_eq!(
        stock.journal(),
        written,
        "being refused by a newer store was an invitation to repair it"
    );
    // The directory is not damaged, merely unclaimed: the definition that states the step still audits it.
    let believed = Run::of(&["memory", &shop_v2(), "--state", &dir, "--json"]).document();
    assert_eq!(believed["status"], "verified", "{believed}");
}

#[test]
fn a_rename_the_author_forgot_to_declare_is_the_stores_own_refusal() {
    // §8E's undeclared case, from a document rather than a corrupted header: the property moved and the
    // `migrations` block is absent, so nothing here entitles any build to move state. Lifecycle has no say,
    // which is the point — the code, the sentence and the bytes are all the file's.
    let rt = runtime();
    let stock = Stock::new("silent");
    let shelf = stocked(&rt, &stock);
    drop(shelf);
    drop(rt);
    let dir = stock.text();
    let file = undeclared(&stock, "silent");
    let written = stock.journal();

    let (acted, _) = refused_under(
        &dir,
        &file,
        code::MEM_VERSION_MISMATCH,
        code::MEM_VERSION_MISMATCH,
    );
    assert!(
        acted["lifecycle"]["location"]
            .as_str()
            .is_some_and(|at| at.starts_with("store.header")),
        "an undeclared rename is settled from the header, not from a migration: {acted}"
    );
    assert_eq!(
        stock.journal(),
        written,
        "a refusal wrote the state it refused to read"
    );
}

#[test]
fn a_declared_step_that_cannot_be_walked_refuses_and_costs_the_state_nothing() {
    // The three refusals that are lifecycle's own, each from a definition the compiler accepted: the codes are
    // allocated in §7's `UAR08x` band, they reach only a command that was *offered* the step, and none of them
    // leaves the directory changed. Together they are the reason a migration is all-or-nothing: a caller that
    // cannot carry every rename of a step carries none of them.
    let rows = [
        (
            "forgot-the-rename",
            serde_json::json!([{ "from": "0.1.0", "to": "0.2.0", "renames": [] }]),
            code::LIF_MIGRATION_INCOMPLETE,
            "left a state",
        ),
        (
            "renamed-a-unit",
            serde_json::json!([{ "from": "0.1.0", "to": "0.2.0", "renames": [
                { "from": "customer", "to": "product" } ] }]),
            code::LIF_RENAME_UNSUPPORTED,
            "cannot be carried",
        ),
        (
            "two-ways-to-arrive",
            serde_json::json!([
                { "from": "0.1.0", "to": "0.1.5" },
                { "from": "0.1.0", "to": "0.2.0", "renames": [
                    { "from": "product.stock", "to": "product.stock_on_hand" } ] },
                { "from": "0.1.5", "to": "0.2.0" },
            ]),
            code::LIF_ALIAS_AMBIGUOUS,
            "two ways to arrive",
        ),
    ];
    let rt = runtime();
    for (name, steps, expected, said) in rows {
        let stock = Stock::new(name);
        let shelf = stocked(&rt, &stock);
        let written = shelf.journal_bytes();
        drop(shelf);
        let before = stock.journal();
        let dir = stock.text();
        let file = declared(&stock, name, steps.clone());

        // The offer is refused by lifecycle, in its own band; the two commands that merely read the directory
        // keep the store's code, because nobody asked them to repair anything.
        let (acted, _) = refused_under(&dir, &file, expected, code::MEM_VERSION_MISMATCH);
        assert!(
            acted["lifecycle"]["detail"]
                .as_str()
                .is_some_and(|text| text.contains(said)),
            "`{name}` refused without saying what was refused: {acted}"
        );
        assert!(
            acted["lifecycle"]["help"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "`{name}` refused without a remedy: {acted}"
        );
        assert_eq!(stock.bytes(), written, "`{name}` wrote while refusing");
        assert_eq!(stock.journal(), before, "`{name}` damaged the log");
    }
    drop(rt);
}

// --------------------------------------------------------------------------- the band, and who may report it

#[test]
fn the_lifecycle_band_fires_only_from_lifecycles_own_decision() {
    // `UAR08x` means *this build and this directory were never going to meet*, and only one thing here says that:
    // a caller who asked for a migration across a storage format. Every other refusal is carried with the Memory
    // Engine's code, which is what the same directory reports when nobody offered to migrate it.
    let rt = runtime();
    let stock = Stock::new("unmigratable");
    let store = deviating(&rt, &stock, |header| header.format = STORE_FORMAT + 1);
    let written = store.journal_bytes();
    drop(store);

    // The same bytes, two asks. Read as a store, it is the file's finding; offered a migration, it is lifecycle's.
    let plain = startup(&rt.ir, stock.path(), Opening::READ)
        .expect_err("a layout this build cannot read is not opened");
    assert_eq!(plain.code(), code::MEM_FORMAT_UNSUPPORTED);
    assert_eq!(plain.band(), Some("memory"));
    let offered = startup(
        &rt.ir,
        stock.path(),
        Opening {
            create: false,
            migrate: true,
        },
    )
    .expect_err("no migration reaches across a layout");
    assert_eq!(offered.code(), code::LIF_FORMAT_UNMIGRATABLE);
    assert_eq!(offered.band(), Some("lifecycle"));
    assert!(matches!(offered, Failure::Lifecycle(_)));
    assert!(
        !offered.is_caller_fault(),
        "a different order of asking cannot read these bytes: {offered}"
    );
    assert_eq!(offered.diagnostic().code, code::LIF_FORMAT_UNMIGRATABLE);
    assert_eq!(stock.bytes(), written, "offering a migration wrote nothing");

    // The audit in the other direction, and it now says the opposite of what it did when this row was written:
    // every command that *acts* asks for a migration, so an unreadable layout reaches a caller as lifecycle's
    // refusal. `memory` is the command that keeps the store's code, because reporting is not an offer to repair.
    let document = Run::of(&[
        "run",
        &shop(),
        "list_products",
        "--as",
        "shopper",
        "--state",
        &stock.text(),
        "--json",
    ])
    .document();
    assert_eq!(document["lifecycle"]["code"], code::LIF_FORMAT_UNMIGRATABLE);
    for band in [
        code::EXECUTION,
        code::MEMORY,
        code::TRANSACTION,
        code::DEPENDENCY,
        code::EXPERIENCE,
    ] {
        for shared in band {
            assert!(
                !code::LIFECYCLE.contains(shared),
                "{shared} is claimed by two engines"
            );
        }
    }
    for reserved in code::LIFECYCLE {
        assert!(code::ALL.contains(reserved), "{reserved} is unreserved");
        assert!(
            code::is_runtime(reserved),
            "{reserved} reaches a caller as a runtime verdict"
        );
    }
    assert_eq!(
        code::LIFECYCLE,
        &[
            code::LIF_FORMAT_UNMIGRATABLE,
            code::LIF_ALIAS_AMBIGUOUS,
            code::LIF_RENAME_UNSUPPORTED,
            code::LIF_MIGRATION_INCOMPLETE,
        ],
        "lifecycle makes four decisions, and since 8E all four can reach a caller: the format gap through a \
         command that acts, the other three through a step that is declared and cannot be carried"
    );
    drop(rt);
}

#[test]
fn a_verdict_refuses_before_a_record_is_interpreted() {
    // The order inside the verdict is a promise about work as well as about words. A directory that is not this
    // application's is settled from its header, and its records are never read through the definition — so the
    // undeclared field below stays unreported under a lie and is the whole answer when the header agrees. The
    // third directory draws the remaining line: a log this build cannot parse is refused as the *file's* problem
    // (`UAR036`), while a file it can parse but does not authorise is reported `current` with a separate failure.
    let rt = runtime();
    let sku = rt.field("product.sku").expect("shop declares sku");
    // A property identity shaped like shop's own, for a field it never declared. Derived from a declared sibling
    // rather than spelled out, so this cannot silently stop testing anything if the spelling of an identity moves.
    let ghost = uar::identity::fingerprint(&rt.ir.symbol_path(sku).replace(".sku", ".note"));
    assert!(
        rt.ir.field(ghost).is_none() && sku != ghost,
        "shop declares a `note` after all, so the pair proves nothing"
    );

    let file = shop();
    let lied = Stock::new("refused-first");
    let store = haunted(
        &rt,
        &lied,
        |header| {
            header.app = uar::identity::fingerprint("someone.elses.app");
        },
        ghost,
    );
    let before = store.journal_bytes();
    drop(store);

    let document = Run::of(&["memory", &file, "--state", &lied.text(), "--json"]).document();
    assert_eq!(verdict(&document)["verdict"], "refused");
    assert_eq!(
        verdict(&document)["code"],
        code::MEM_APP_MISMATCH,
        "the header was not settled before the records were read: {document}"
    );
    assert_eq!(document["failure"]["code"], code::MEM_APP_MISMATCH);
    assert_eq!(document["status"], "not believed");
    assert_eq!(
        lied.bytes(),
        before,
        "auditing a refused directory rewrote nothing"
    );

    // The same records under the header this definition writes: nothing is refused about the directory, and the
    // cell the file holds is now the finding — which is what makes the case above a claim about order rather than
    // about which code a corrupted byte happens to produce.
    let asked = Stock::new("heard-second");
    let store = haunted(&rt, &asked, |_| {}, ghost);
    drop(store);
    let document = Run::of(&["memory", &file, "--state", &asked.text(), "--json"]).document();
    assert_eq!(
        verdict(&document)["verdict"],
        "current",
        "the directory was weighed and agreed, so the record could be the news"
    );
    assert_eq!(document["failure"]["code"], code::MEM_FIELD_UNDECLARED);
    assert_eq!(document["status"], "not believed");

    // A whole header over a log that stops making sense: the verdict is a refusal, and it is the store's own
    // finding carried upward, because a file this build cannot read was never a definition's to authorise.
    let torn = Stock::new("torn-under-agreeing-header");
    let store = stocked(&rt, &torn);
    drop(store);
    let journal = Store::journal_path(torn.path());
    let mut bytes = std::fs::read(&journal).expect("the journal is readable");
    let tail = bytes.len() - 4;
    bytes[tail..].iter_mut().for_each(|byte| *byte ^= 0xff);
    std::fs::write(&journal, bytes).expect("the damage can be written");
    drop(rt);

    let document = Run::of(&["memory", &file, "--state", &torn.text(), "--json"]).document();
    assert_eq!(verdict(&document)["verdict"], "refused");
    assert_eq!(verdict(&document)["code"], code::MEM_RECORD_CORRUPT);
    assert!(
        document["note"]
            .as_str()
            .is_some_and(|note| note.contains("nothing was repaired")),
        "a refused audit ended without saying nothing was healed: {document}"
    );
}

// --------------------------------------------------------------------------- ending a session

#[test]
fn a_closed_session_says_what_a_second_process_audits() {
    // Every field of [`shutdown`]'s report is re-read from the file by the command that exists to describe files.
    // A report only the closing process could check would be a memory of a state rather than a statement about
    // one, and the second directory proves the other half: closing appended nothing, so an abandoned store
    // recovers to the same version and the same state.
    let rt = runtime();
    let closed = Stock::new("closed");
    let abandoned = Stock::new("abandoned");
    let mut store = stocked(&rt, &closed);
    let report = shutdown(&mut store).expect("a store that verifies closes");
    let journal = std::fs::read(Store::journal_path(closed.path())).expect("the log is readable");
    let mut left = stocked(&rt, &abandoned);
    let untouched =
        std::fs::read(Store::journal_path(abandoned.path())).expect("and so is the other one");
    left.abort();
    drop(left);
    drop(store);
    assert_eq!(report.version, 1);
    assert_eq!(report.commits, 1);
    assert_eq!(report.discarded, 0, "the session ended between activations");
    assert_eq!(report.policy, uar::lifecycle::SnapshotPolicy::CURRENT);
    let checkpoint = report
        .checkpoint
        .expect("a closing session flushes a recovery point");
    assert!(
        checkpoint.exists(),
        "and the file it names is there: {checkpoint:?}"
    );

    let file = shop();
    let audited = Run::of(&["memory", &file, "--state", &closed.text(), "--json"]).document();
    assert_eq!(audited["status"], "verified", "{audited}");
    assert_eq!(verdict(&audited)["verdict"], "current");
    assert_eq!(audited["journal"]["version"], report.version);
    assert_eq!(
        audited["journal"]["commits"].as_u64(),
        Some(report.commits as u64)
    );
    assert_eq!(audited["journal"]["bytes"], report.journal_bytes);
    assert_eq!(
        audited["state"]["digest"],
        format!("{:016x}", report.digest),
        "the state the report digested is the state the log replays to"
    );
    assert_eq!(
        audited["recovery"]["checkpoint"],
        checkpoint.to_str().expect("a unicode path"),
        "`memory` fell back to a different recovery point than the one closing wrote"
    );

    let orphan = Run::of(&["memory", &file, "--state", &abandoned.text(), "--json"]).document();
    assert_eq!(orphan["status"], "verified", "{orphan}");
    assert_eq!(
        orphan["journal"]["version"], report.version,
        "a store nobody closed did not come back as far as one somebody did"
    );
    assert_eq!(orphan["state"]["digest"], audited["state"]["digest"]);
    assert!(
        orphan["recovery"]["checkpoint"].is_null(),
        "the unclosed directory holds no checkpoint, which is the point of the pair"
    );
    assert_eq!(
        journal, untouched,
        "closing wrote a record, so a killed process would be reporting a different history"
    );
    assert_eq!(
        std::fs::read(Store::journal_path(closed.path())).expect("unchanged"),
        journal
    );
    drop(rt);
}

// --------------------------------------------------------------------------- the direction, audited

/// Every Rust file under `src/`, so the module direction can be read rather than trusted.
fn sources() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut queue = vec![root.clone()];
    let mut found = Vec::new();
    while let Some(dir) = queue.pop() {
        for entry in std::fs::read_dir(&dir).expect("src is readable") {
            let path = entry.expect("one readable entry").path();
            if path.is_dir() {
                queue.push(path);
            } else if path.extension().is_some_and(|end| end == "rs") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn nothing_below_lifecycle_asks_lifecycle_a_question() {
    // `src/lib.rs` states the edge and `src/lifecycle/mod.rs` depends on it: lifecycle consults the engines below
    // it and none of them consult it, because a store does not get an opinion about whether it may be read — the
    // process holding it does. A `crate::lifecycle` inside `src/memory/` would be that opinion, and it would
    // arrive quietly, as one extra `use` line.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut callers = 0;
    let mut offenders = Vec::new();
    for file in sources() {
        let here = file
            .strip_prefix(&root)
            .expect("every source is under src")
            .to_path_buf();
        let text = std::fs::read_to_string(&file).expect("a readable file");
        // Prose is not a dependency. Milestone 8 states *which engine decides what* in doc comments — the checker
        // says the alias table judges a rename's walkability, the definition says the same — and a doc link is how a
        // reader reaches the module that decides. An import or a call is what would break the edge, so comments are
        // dropped and the code that remains is what this audit reads.
        let code = text
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let module = here
            .components()
            .next()
            .and_then(|part| part.as_os_str().to_str());
        if !code.contains("crate::lifecycle") {
            continue;
        }
        match module {
            // The engine may name itself, and the command line is its only caller today.
            Some("lifecycle") => {
                if code.contains("use crate::memory") || code.contains("use crate::transaction") {
                    callers += 1;
                }
            }
            Some("cli") => {}
            other => offenders.push((other.unwrap_or("?").to_string(), here.display().to_string())),
        }
    }
    assert!(
        offenders.is_empty(),
        "an engine below lifecycle asked it something: {offenders:?}"
    );
    assert!(
        callers > 0,
        "lifecycle consults nothing below it, so this audit is checking an empty set"
    );
}

#[test]
fn no_command_line_file_carries_the_storage_format() {
    // The mechanical half of the phase: the format number is lifecycle's to combine with a definition, and a CLI
    // file that names it has started deciding what a directory is again. Checked as text because the point is
    // that the knowledge is gone from the directory, not merely unreachable.
    let cli = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cli");
    let mut carriers = Vec::new();
    for entry in std::fs::read_dir(&cli).expect("src/cli is readable") {
        let path = entry.expect("one readable entry").path();
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("a readable file");
        if text.contains("STORE_FORMAT") {
            carriers.push(path.display().to_string());
        }
    }
    assert!(
        carriers.is_empty(),
        "the command line knows the layout version: {carriers:?}"
    );
}

#[test]
fn the_command_line_neither_prunes_nor_deletes_by_itself() {
    // 8F's edge, read mechanically. `uar erase` and `uar memory --keep` are the only two commands that make a file
    // go away, and in both the removal is the Lifecycle Engine's — `erase` and `retain` in `lifecycle::safety`.
    // A command line file holding `fs::remove_file` or a `prune` call of its own would carry a second copy of the
    // decision about what may be destroyed, and the copies would drift the way the storage format would have
    // drifted had the audit above not existed. Text is checked rather than types because what is being refused is a
    // future edit, not a present one: the borrow checker cannot say that a power belongs to another engine.
    let cli = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cli");
    let mut scanned = 0;
    let mut offenders = Vec::new();
    for file in sources() {
        if !file.starts_with(&cli) {
            continue;
        }
        scanned += 1;
        let text = std::fs::read_to_string(&file).expect("a readable file");
        // A test module removes its own temporary directories, which is fixture housekeeping rather than the
        // product destroying a person's state, so the shipped half of each file is all this reads. Comments go for
        // the same reason as in the direction audit — `memory` documents that it prunes and `mod` says so in
        // USAGE — while the USAGE string itself stays in, since only the call forms below can take a file.
        let shipped = match text.find("#[cfg(test)]") {
            Some(at) => &text[..at],
            None => &text,
        };
        let code = shipped
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for power in [".prune(", "remove_file", "remove_dir"] {
            if code.contains(power) {
                offenders.push(format!("{} names {power}", file.display()));
            }
        }
    }
    assert!(scanned > 0, "the audit found no command line file to read");
    assert!(
        offenders.is_empty(),
        "the command line holds a destructive power of its own: {offenders:?}"
    );

    // And the same powers must exist where they are claimed, or a passing audit above would only prove that both
    // halves had been deleted together.
    let safety = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lifecycle/safety.rs"),
    )
    .expect("the safety module ships");
    assert!(
        safety.contains("fs::remove_file") && safety.contains(".prune("),
        "lifecycle::safety no longer contains the only deletion and the only pruning in this build"
    );
}

// --------------------------------------------------------------------------- the vocabulary itself

#[test]
fn the_verdict_vocabulary_is_four_words_and_every_one_means_something() {
    // The words belong to the engine, so a report cannot invent one. `migrated` was spelled here as vocabulary
    // before 8E gave it a referent; it now has one, and the rows in `a_declared_step_carries_a_store_and_says_so`
    // are what a report prints it from.
    assert_eq!(Verdict::Fresh.word(), "fresh");
    assert_eq!(Verdict::Current.word(), "current");
    let ir = shop_ir();
    assert_eq!(
        Verdict::Migrate {
            from: ir.app.version,
            to: ir.app.version,
        }
        .word(),
        "migrated"
    );
    let refused = startup(&ir, Path::new("__never_here__"), Opening::READ)
        .expect_err("no journal, so nothing to describe");
    assert_eq!(Verdict::Refused(refused).word(), "refused");

    // And a command that cannot reach a verdict prints `null` rather than a word, so `null` and an absent key
    // never mean the same thing to a consumer.
    let transient =
        Run::of(&["run", &shop(), "list_products", "--as", "shopper", "--json"]).document();
    assert!(
        transient["lifecycle"].is_null(),
        "a run with no store claimed a verdict: {transient}"
    );
    let unaccepted = Run::of(&[
        "memory",
        &rejected_file(),
        "--state",
        &Stock::new("wordless").text(),
        "--json",
    ])
    .document();
    assert_eq!(unaccepted["status"], "not audited");
    assert!(
        unaccepted["lifecycle"].is_null(),
        "a refused definition produced a store verdict: {unaccepted}"
    );
}

fn shop_ir() -> uar::definition::ir::ApplicationIr {
    let source =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shop.uar"))
            .expect("the shop example ships with the crate");
    let (ir, _) = uar::compile_verbose(&source);
    ir.expect("shop compiles")
}

fn rejected_file() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/rejected.uar")
        .to_str()
        .expect("fixture paths are unicode")
        .to_string()
}
