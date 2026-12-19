//! Milestone 8 integration: what the runtime costs, counted rather than timed.
//!
//! # Why counts
//!
//! [`Limits`](uar::execution::Limits) already defines every budget the execution engine enforces as *work
//! performed* — instructions retired, nesting levels entered, instances materialised, answers one write obliges —
//! and its own module doc says why: a wall-clock budget would make a call's outcome depend on the machine that ran
//! it, which would break both reproducibility and replay. A measurement built on milliseconds would inherit the
//! flaw the budgets exist to avoid, so every claim in this file is about a count. Elapsed time is printed under
//! `--nocapture` so a reader can see that the work is small, and no test reads it back.
//!
//! `benches/` is deliberately absent. `cargo bench` wants either a nightly harness or criterion, and the project
//! rule is two dependencies. What a reader can run instead is this suite:
//!
//! ```text
//! cargo test --test performance -- --nocapture
//! ```
//!
//! # The eight areas, and the number each one prints
//!
//! | area | test | counts |
//! |---|---|---|
//! | parsing | [`a_bigger_definition_costs_exactly_its_own_size`] | bytes, declarations, recorded locations |
//! | compiling | [`a_body_costs_instructions_and_never_the_whole_unit`] | instructions per plan, per entry, `MAX_STEPS` headroom |
//! | execution | [`a_call_reports_the_work_it_did_on_either_machine`] | steps, peak depth, rows, folded delta |
//! | commit | [`the_largest_test_write_set_fits_one_frame_with_room`] | records, frame bytes, `MAX_FRAME` headroom, records and instances undone |
//! | recovery | [`a_checkpoint_buys_back_the_replay_it_costs`] | frames and records replayed, which checkpoint was chosen |
//! | dependency | [`one_cell_write_reaches_its_bindings_and_not_the_unit`] | changes, reached, scheduled, answered, swept |
//! | experience | [`one_row_of_a_frame_costs_exactly_one_line`] | drawn lines, columns, shown against total |
//! | migration | [`a_rename_moves_two_records_per_instance_and_one_step`] | records rewritten per instance holding the field |
//!
//! Two of these are measurements the plan asked for by name rather than bounds invented here. R7 asked whether a
//! compiled body could crowd [`MAX_STEPS`], so the compiling test prints the busiest plan beside the ceiling. R4
//! asked that the abort path's graph copy be named and measured instead of quietly traded away, so the commit test
//! counts the records an aborted activation throws away, the instances its restored graph holds, and proves the log
//! never noticed.
//!
//! # The two scale tests, which are `#[ignore]`d
//!
//! Milestone 4's audit closure asked for a measured baseline before anything is optimized, and a baseline does not
//! fit the table above: the cost it records grows with the state, so the suite that must stay fast cannot carry it.
//! Both tests therefore sit behind `--ignored`, print timings and assert no duration.
//!
//! ```text
//! cargo test --release --test performance -- --ignored --nocapture --test-threads=1
//! ```
//!
//! | test | what it measures | run cost here |
//! |---|---|---|
//! | [`the_milestone_4_memory_baseline`] | population, single-cell update latency, write-set ladder, commit components, sizes, reopen, checkpoint, raw journal append, at 1 000 / 10 000 / 100 000 rows | about three minutes |
//! | [`a_bigger_store_meets_the_encoding_limits`] | where the format refuses: one frame, one checkpoint, one encoded section, and the wall-clock curve of a growing store | about three and a half minutes |
//!
//! What they found is written up in [`docs/benchmarks/milestone-4-memory-baseline.md`], including the two limits
//! neither constant reveals on its own: a snapshot carries the whole state as one `MAX_BLOB` field, and a section
//! the writer accepts is a section the reader refuses above `MAX_ITEMS`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};
use uar::Artifact;
use uar::compiler::image::{Instr, MAX_STEPS, Op, Options};
use uar::dependency::Observer;
use uar::diagnostic::Loc;
use uar::execution::{Caller, Engine, Focus, Host, Limits, LiveState, Request, Runtime, Shows};
use uar::experience::{Ask, Frame, Tree};
use uar::identity::{ObjId, SymbolId};
use uar::lifecycle::{Opening, expect, startup};
use uar::memory::{Graph, Indexes, JOURNAL_FILE, Journal, MAX_FRAME, Record, Schema, Store};
use uar::value::Value;

// ----- the harness: one shop, one generated definition, and a number a reader can check

/// Whether this run should show its counts. Nothing else reads them.
fn verbose() -> bool {
    std::env::args().any(|argument| argument == "--nocapture")
}

/// Print one area's counts, then how long they took. The elapsed line is the only timing in this file, and it is
/// the only number no assertion touches.
fn measured(area: &str, started: Instant, counts: &[(&str, String)]) {
    if !verbose() {
        return;
    }
    println!("{area}");
    for (name, value) in counts {
        println!("  {name:<18} {value}");
    }
    println!(
        "  {:<18} {:?}  (printed, never asserted)",
        "elapsed",
        started.elapsed()
    );
}

fn shop_source() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shop.uar"))
        .expect("the shop example ships with the crate")
}

fn shop_v2_source() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/shop_v2.uar"))
        .expect("the v2 example ships with the crate")
}

/// Compile with the optimizer running, which is what every shipped command does.
fn built(source: &str) -> Artifact {
    let (artifact, diagnostics) = uar::build_verbose(source);
    assert!(
        !diagnostics.has_errors(),
        "a measured definition has to compile: {:?}",
        diagnostics.items()
    );
    artifact.expect("an accepted definition produces an artifact")
}

/// The same bytes without the 8B pass, so the two artifacts can be counted against each other.
fn unoptimized(source: &str) -> Artifact {
    let outcome = uar::pipeline_with(source, &Options { optimize: false });
    assert!(
        !outcome.diagnostics.has_errors(),
        "the unoptimized build must compile too, or there is nothing to compare: {:?}",
        outcome.diagnostics.items()
    );
    outcome
        .artifact
        .expect("an accepted definition produces an artifact")
}

/// A temporary directory holding one store, removed whatever the test asserts.
struct Dir {
    path: PathBuf,
}

impl Dir {
    fn new(tag: &str) -> Dir {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "uar-performance-{}-{tag}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        Dir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The sku a seeded row answers to, so a measured call can name the instance it means to reach.
fn sku_at(nth: usize) -> String {
    format!("SKU-{nth:04}")
}

/// Fill a store with `count` products, six declared cells each, staged and uncommitted.
///
/// The rows are the shop's own declaration exercised through [`Host`], which is the boundary both the memory
/// engine and the transient state answer through — so the same helper serves a journaled store and a `LiveState`.
/// Numbering starts at zero because every caller of this one measures a single shelf; the baseline below needs a
/// row that keeps counting across batches and so calls [`shelve`](Baseline::shelve) directly.
fn stock<H>(rt: &Runtime, state: &mut H, count: usize) -> Vec<ObjId>
where
    H: Host,
{
    let product = rt.unit("product").expect("shop declares a product unit");
    let mut rows = Vec::with_capacity(count);
    for nth in 0..count {
        let row = state.create(product);
        for (path, value) in [
            ("product.sku", Value::text(sku_at(nth))),
            ("product.name", Value::text(format!("Item {nth}"))),
            ("product.price", Value::decimal(1250, 2)),
            ("product.stock", Value::Int(10)),
            ("product.reserved", Value::Int(3)),
            ("product.listed", Value::Bool(true)),
        ] {
            let field = rt
                .field(path)
                .unwrap_or_else(|| panic!("shop declares {path}"));
            state.write(row, field, value);
        }
        rows.push(row);
    }
    rows
}

/// Paint one view of a store: ask the machine once, then lay the answer out. Exactly what `uar ui` does.
fn paint(rt: &Runtime, store: &mut Store, tree: &Tree, code: &[Instr], ask: &Ask) -> Frame {
    let outcome = rt
        .invoke(
            store,
            &Caller::none(),
            &Request {
                operation: None,
                code,
                program: None,
                focus: Focus::Whole,
                args: Vec::new(),
                effects: &[],
            },
        )
        .expect("painting needs no capability");
    let rows = store.state().members(tree.unit);
    Frame::compose(&rt.ir, tree, &outcome.rendered, &rows, ask).expect("the frame fits")
}

/// One unit with a restock command whose body branches, repeated `units` times.
///
/// Generated rather than hand-written because the claim is about *size*: doubling the declarations has to double
/// the work, and no example in the repository is long enough to show that. Each copy is the same shape with a
/// different name, so every count below is exact arithmetic instead of an approximation.
fn warehouse(units: usize) -> String {
    let mut document = json!({
        "format": "uar/1",
        "app": { "name": "warehouse", "version": "0.1.0" },
        "capabilities": [{ "name": "keeper", "operations": [] }],
        "units": [],
        "operations": [],
    });
    let mut kept = Vec::with_capacity(units);
    for nth in 0..units {
        let bin = format!("bin{nth}");
        let restock = format!("restock_bin_{nth}");
        kept.push(restock.clone());
        document["units"]
            .as_array_mut()
            .expect("units")
            .push(json!({
                "name": bin,
                "title": "label",
                "properties": [
                    { "name": "code", "type": "text(32)", "required": true },
                    { "name": "label", "type": "text(80)", "required": true },
                    { "name": "held", "type": "int", "required": true, "default": 0, "min": 0 },
                    { "name": "moved", "type": "int", "required": true, "default": 0, "min": 0 },
                    { "name": "free", "type": "int", "derived": "held - moved" },
                    { "name": "note", "type": "text(40)" },
                    { "name": "rank", "type": "int", "required": true, "default": 1 },
                    { "name": "sealed", "type": "bool", "required": true, "default": false }
                ]
            }));
        document["operations"]
            .as_array_mut()
            .expect("operations")
            .push(json!({
                "name": restock,
                "mode": "command",
                "requires": "keeper",
                "reads": [format!("unit:{bin}")],
                "writes": [format!("unit:{bin}")],
                "inputs": [
                    { "name": "code", "type": "text(32)", "required": true },
                    { "name": "quantity", "type": "int", "required": true, "min": 1 }
                ],
                "outputs": [{ "name": "free", "type": "int" }],
                "precondition": "quantity >= 1",
                "body": [
                    { "find": bin, "as": "row", "where": "row.code == code" },
                    { "if": "row.sealed",
                      "then": [{ "refuse": "true", "message": "the bin is sealed" }],
                      "else": [{ "unset": "row.note" }] },
                    { "set": "row.held", "to": "row.held + quantity" },
                    { "return": ["row.free"] }
                ]
            }));
    }
    document["capabilities"][0]["operations"] =
        Json::Array(kept.into_iter().map(Json::String).collect::<Vec<_>>());
    document.to_string()
}

/// One unit whose operation's body holds `writes` store statements and nothing else that varies.
///
/// The properties it writes are plain stored integers with no derived reader, so the impact tail is identical in
/// every version of the document. Any difference in the plan's length therefore belongs to the body alone.
fn rack(writes: usize) -> String {
    let mut properties = vec![json!({ "name": "code", "type": "text(32)", "required": true })];
    let mut body = vec![json!({ "find": "crate", "as": "row", "where": "row.code == code" })];
    for nth in 0..writes {
        let field = format!("q{nth}");
        properties.push(json!({ "name": field, "type": "int", "required": true, "default": 0 }));
        body.push(json!({ "set": format!("row.{field}"), "to": format!("row.{field} + amount") }));
    }
    body.push(json!({ "return": ["row.code"] }));
    json!({
        "format": "uar/1",
        "app": { "name": "rack", "version": "0.1.0" },
        "capabilities": [{ "name": "keeper", "operations": ["fill"] }],
        "units": [{ "name": "crate", "title": "code", "properties": properties }],
        "operations": [{
            "name": "fill",
            "mode": "command",
            "requires": "keeper",
            "reads": ["unit:crate"],
            "writes": ["unit:crate"],
            "inputs": [
                { "name": "code", "type": "text(32)", "required": true },
                { "name": "amount", "type": "int", "required": true, "min": 1 }
            ],
            "outputs": [{ "name": "code", "type": "text(32)" }],
            "precondition": "amount >= 1",
            "body": body
        }]
    })
    .to_string()
}

// ----- parsing

#[test]
fn a_bigger_definition_costs_exactly_its_own_size() {
    // Parsing is linear in the document, and "linear" is a claim a test can make exactly rather than one a reader
    // has to trust a graph for: two definitions where the second is the first written twice must produce twice the
    // declarations, twice the compiled sequences, and twice the recorded locations. The location half is the one
    // worth the byte — a pass that reported a diagnostic for a declaration it had thrown the address of would be a
    // compiler that could not say where it was looking.
    let started = Instant::now();
    let small = warehouse(6);
    let large = warehouse(12);
    let (a, b) = (built(&small), built(&large));

    let declared = |artifact: &Artifact| -> usize {
        artifact.ir.units.len()
            + artifact
                .ir
                .units
                .iter()
                .map(|unit| unit.properties.len())
                .sum::<usize>()
            + artifact.ir.operations.len()
    };
    let located = |artifact: &Artifact| -> usize {
        artifact.image.plans.len() + artifact.image.entries.len()
    };

    for artifact in [&a, &b] {
        assert_eq!(
            artifact.image.plans.len(),
            artifact.ir.operations.len(),
            "one plan per declared operation, so an operation cannot compile to nothing"
        );
        for plan in &artifact.image.plans {
            assert!(
                matches!(plan.location, Loc::Field(_)),
                "a plan must point at the declaration it came from, got {:?}",
                plan.location
            );
        }
        for entry in &artifact.image.entries {
            assert!(
                matches!(entry.location, Loc::Field(_)),
                "a recomputation must point at the declaration it came from, got {:?}",
                entry.location
            );
        }
    }
    assert_eq!(
        declared(&b),
        2 * declared(&a),
        "declarations scale with the file"
    );
    assert_eq!(
        located(&b),
        2 * located(&a),
        "and so does the count of recorded locations"
    );
    assert!(
        large.len() <= 2 * small.len(),
        "twice the definitions cost {} bytes against {}, so the file grew faster than the document",
        large.len(),
        small.len()
    );
    // Bytes per declaration stays inside one band at both sizes. A definition whose cost per declaration grew with
    // its length would be quadratic, and one with a fixed cost amortised over a handful of names would be hiding it.
    let mut band = Vec::new();
    for (source, artifact) in [(&small, &a), (&large, &b)] {
        let per = source.len() / declared(artifact);
        assert!(
            (60..=400).contains(&per),
            "{per} bytes per declaration is not the shape this file measured"
        );
        band.push(per.to_string());
    }

    measured(
        "parsing",
        started,
        &[
            ("bytes", format!("{} / {}", small.len(), large.len())),
            (
                "declarations",
                format!("{} / {}", declared(&a), declared(&b)),
            ),
            ("locations", format!("{} / {}", located(&a), located(&b))),
            ("bytes per decl", band.join(" / ")),
        ],
    );
}

// ----- compiling

#[test]
fn a_body_costs_instructions_and_never_the_whole_unit() {
    // 8A put an operation's statements in the plan and 8B folded what they made provable. Both halves need a count:
    // adding a `set` to a body has to cost the instructions that `set` needs — no more, since a body that rewrote
    // the plan around it would be a compiler editing an author's work, and no less, since a plan that skipped one
    // of the author's statements would be a compiler ignoring it. The equality of two differences is the whole
    // claim: the cost per statement is constant.
    //
    // The fold count printed below is zero, and that is the number to print: shop's expressions all reach live
    // state, so there is nothing for rule 1 to answer. `tests/optimize.rs` is where a real retirement is counted,
    // over a fixture that states `12 - 2` in a body. What belongs here is the price of a plan and its headroom.
    let started = Instant::now();
    let shop = built(&shop_source());
    let plain = unoptimized(&shop_source());

    assert!(
        !plain.image.optimized.ran && plain.image.optimized.removed == 0,
        "asked not to optimize, the pass neither claims to have run nor removes anything"
    );
    assert!(
        shop.image.optimized.ran,
        "the shipped build runs the pass, so a reader can tell the two apart"
    );
    assert_eq!(
        plain.image.steps() - shop.image.steps(),
        shop.image.optimized.removed,
        "the pass reports exactly the instructions it took out"
    );

    let mut busiest = 0;
    for plan in &shop.image.plans {
        assert!(
            plan.steps() < MAX_STEPS,
            "a compiled plan of {} steps has to fit the {MAX_STEPS} the image allows",
            plan.steps()
        );
        busiest = busiest.max(plan.steps());
    }
    // R7 asked whether a real body could crowd the compiled ceiling. It cannot: shop's fullest plan is the one
    // that mints a purchase, a line and two links, and it still fits a quarter of the ceiling.
    assert!(
        busiest * 4 <= MAX_STEPS,
        "{busiest} steps of a compiled plan against a ceiling of {MAX_STEPS} is not the headroom R7 asked for"
    );

    let statements = [2usize, 4, 6];
    let mut steps = Vec::new();
    let mut per = Vec::new();
    for count in statements {
        let artifact = built(&rack(count));
        let plan = artifact
            .image
            .plan(
                artifact
                    .ir
                    .operations
                    .iter()
                    .find(|operation| &*operation.name == "fill")
                    .expect("rack declares fill")
                    .id,
            )
            .expect("every operation compiles to a plan");
        steps.push(plan.steps());
        per.push(format!("{}/{} statements", plan.steps(), count + 2));
    }
    let first = steps[1] - steps[0];
    let second = steps[2] - steps[1];
    assert!(
        first > 0,
        "a statement that costs nothing is a dropped statement"
    );
    assert_eq!(
        first, second,
        "two more store statements cost {first} instructions and then {second}: the price per statement moved, \
         which is what a body must not do"
    );
    assert!(
        steps[2] < MAX_STEPS / 4,
        "six written cells cost {}, nowhere near the {MAX_STEPS} ceiling",
        steps[2]
    );

    measured(
        "compiling",
        started,
        &[
            (
                "image steps",
                format!("{} / {}", plain.image.steps(), shop.image.steps()),
            ),
            ("folded", shop.image.optimized.removed.to_string()),
            ("plans", shop.image.plans.len().to_string()),
            ("entries", shop.image.entries.len().to_string()),
            ("busiest plan", format!("{busiest} of {MAX_STEPS}")),
            ("steps per body", per.join(", ")),
            ("per statement", first.to_string()),
        ],
    );
}

// ----- execution

#[test]
fn a_call_reports_the_work_it_did_on_either_machine() {
    // Milestone 3's two machines and milestone 8's optimizer all claim to change how a call is done and not what it
    // costs or answers. Counts are the way to hold them to it: interpreter and bytecode must retire the same
    // instructions, and folding a constant may only take work away — never add a row, a level, or a different
    // answer. The delta is bounded by the number the compiler itself reported removing.
    let started = Instant::now();
    let folded = built(&shop_source());
    let plain = unoptimized(&shop_source());

    let mut seen: Vec<(u64, u32, u32, Option<Value>)> = Vec::new();
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let rt = Runtime::new(folded.clone())
            .expect("shop's artifact loads")
            .configure(engine, Limits::DEFAULT);
        let mut state = LiveState::new();
        let rows = stock(&rt, &mut state, 3);
        let caller = Caller::holding([rt.capability("clerk").expect("shop declares a clerk")]);
        let outcome = rt
            .run(
                "add_stock",
                &[("sku", Value::text(sku_at(0))), ("quantity", Value::Int(5))],
                &mut state,
                &caller,
            )
            .expect("a clerk restocking a row that exists is not refused");
        assert!(
            (outcome.rows as u64) * 100 <= Limits::DEFAULT.max_rows as u64,
            "a restock materialised {} rows across every read it made, a hundredth of the {} a call may receive",
            outcome.rows,
            Limits::DEFAULT.max_rows
        );
        assert_eq!(rows.len(), 3, "three products were seeded");
        seen.push((
            outcome.steps,
            outcome.peak_depth,
            outcome.rows,
            outcome.value.clone(),
        ));
        assert!(
            outcome.steps * 20 <= Limits::DEFAULT.max_steps,
            "a restock spent {} of the {} instructions an activation may spend, which is not the case a budget \
             exists for",
            outcome.steps,
            Limits::DEFAULT.max_steps
        );
        assert!(outcome.peak_depth < Limits::DEFAULT.max_depth);
    }
    assert_eq!(
        seen[0], seen[1],
        "the two machines retired different work over one state"
    );

    // Then the same call over an unfolded artifact, which is where 8B's price has to be visible.
    let plain_rt = Runtime::new(plain.clone())
        .expect("the unoptimized artifact loads")
        .configure(Engine::Interpreter, Limits::DEFAULT);
    let mut state = LiveState::new();
    stock(&plain_rt, &mut state, 3);
    let caller = Caller::holding([plain_rt.capability("clerk").expect("shop declares a clerk")]);
    let before = plain_rt
        .run(
            "add_stock",
            &[("sku", Value::text(sku_at(0))), ("quantity", Value::Int(5))],
            &mut state,
            &caller,
        )
        .expect("the same call over the same state");
    let (steps, depth, rows, value) = (seen[0].0, seen[0].1, seen[0].2, seen[0].3.clone());
    assert_eq!(
        (before.peak_depth, before.rows, before.value),
        (depth, rows, value)
    );
    assert!(
        steps <= before.steps,
        "the optimized call spent {steps} and the unoptimized one {}, so folding added work",
        before.steps
    );
    let saved = before.steps - steps;
    assert!(
        saved <= plain.image.optimized.removed as u64,
        "the call saved {saved} instructions, more than the {} the whole image reported removing",
        plain.image.optimized.removed
    );

    measured(
        "execution",
        started,
        &[
            ("steps", format!("{steps} (unfolded {})", before.steps)),
            ("peak depth", depth.to_string()),
            ("rows", rows.to_string()),
            ("saved", saved.to_string()),
            ("budget", Limits::DEFAULT.max_steps.to_string()),
            (
                "budget used",
                format!("{}%", steps * 100 / Limits::DEFAULT.max_steps),
            ),
        ],
    );
}

// ----- commit

#[test]
fn the_largest_test_write_set_fits_one_frame_with_room() {
    // `MAX_FRAME` is a promise about what one transaction may hold, and a promise nobody measures is a limit nobody
    // understands. The largest write set any test in this repository stages goes on one frame here, and the claim
    // is that it fits with two orders of magnitude to spare — so a caller that hits the ceiling is writing
    // something no application should put in one transaction rather than doing ordinary work badly.
    //
    // The second half is R4's measurement: an aborted activation throws its write set away by discarding the
    // staged records, and the log is the proof that nothing of it escaped.
    let started = Instant::now();
    let rt = Runtime::new(built(&shop_source())).expect("shop's artifact loads");
    let dir = Dir::new("frame");
    let mut opened =
        startup(&rt.ir, dir.path(), Opening::ACT).expect("a measured directory comes up");
    let count = 200;
    stock(&rt, opened.store_mut(), count);
    let staged = opened.store().staged().len();
    let receipt = opened
        .store_mut()
        .commit_as(0)
        .expect("one transaction for the whole shelf");
    assert_eq!(
        receipt.records, staged,
        "every staged record reached the frame"
    );
    assert_eq!(receipt.version, 1);
    assert!(receipt.frame_bytes > receipt.records);
    let per_record = receipt.frame_bytes / receipt.records;
    assert!(
        (4..=256).contains(&per_record),
        "{per_record} bytes per record is not the encoding this file measured"
    );
    assert!(receipt.frame_bytes < MAX_FRAME);
    let room = MAX_FRAME / receipt.frame_bytes;
    assert!(
        room >= 16,
        "the largest test write set leaves only {room}x inside a {MAX_FRAME} byte frame"
    );
    let held = opened
        .store()
        .digest()
        .expect("the committed state digests");
    let written = opened.store().journal_bytes();

    // Then the same shape of work, refused by its own caller.
    stock(&rt, opened.store_mut(), 40);
    let undone = opened.store_mut().abort();
    assert_eq!(undone, 40 * 7, "the abort reports what it threw away");
    assert!(opened.store().is_clean());
    assert_eq!(
        opened.store().journal_bytes(),
        written,
        "an abort wrote nothing"
    );
    assert_eq!(opened.store().digest(), Ok(held), "…and changed nothing");
    // `SnapshotPolicy::clone_on_abort` is the policy's claim about how an undo happens, so its cost is counted
    // here: the graph a trapped activation restores is the committed one, instance for instance, and the 40 rows
    // the aborted call had built are in neither the state nor the file.
    let restored = opened.store().state().objects();
    assert_eq!(
        restored, count,
        "the clone came back holding {restored} instances rather than the {count} that were committed"
    );

    let reader = startup(&rt.ir, dir.path(), Opening::READ).expect("the frame comes back up");
    assert_eq!(reader.store().commits(), 1);
    assert_eq!(
        reader.store().digest().expect("a recovered state digests"),
        held,
        "one frame, replayed to the state it was written from"
    );

    measured(
        "commit",
        started,
        &[
            ("instances", count.to_string()),
            ("records", receipt.records.to_string()),
            ("frame bytes", receipt.frame_bytes.to_string()),
            ("bytes per record", per_record.to_string()),
            ("MAX_FRAME", format!("{MAX_FRAME} ({room}x room)")),
            ("aborted records", undone.to_string()),
            (
                "clone on abort",
                format!(
                    "{restored} object(s), {} link(s)",
                    opened.store().state().links()
                ),
            ),
        ],
    );
}

// ----- recovery

#[test]
fn a_checkpoint_buys_back_the_replay_it_costs() {
    // A checkpoint is bought with a file and paid for in replay. Two directories with one history each — four
    // transactions, a checkpoint in the middle of one of them — say what the trade is: the checkpointed log folds
    // the transactions after its version and none of the ones before it, and lands on the same state.
    let started = Instant::now();
    let rt = Runtime::new(built(&shop_source())).expect("shop's artifact loads");
    let product = rt.unit("product").expect("shop declares a product unit");
    let stock_field = rt
        .field("product.stock")
        .expect("shop declares product.stock");

    let kept = Dir::new("checkpointed");
    let path;
    let digest;
    {
        let mut opened = startup(&rt.ir, kept.path(), Opening::ACT).expect("the store comes up");
        stock(&rt, opened.store_mut(), 2);
        opened
            .store_mut()
            .commit()
            .expect("the seed is one transaction");
        let at = opened.store().version();
        path = opened.store_mut().checkpoint().expect("a checkpoint of it");
        assert_eq!(at, 1);
        for nth in 0..3 {
            let row = opened.store().state().members(product)[0];
            opened
                .store_mut()
                .write(row, stock_field, Value::Int(11 + nth));
            opened
                .store_mut()
                .commit()
                .expect("a transaction after the checkpoint");
        }
        digest = opened.store().digest().expect("the state digests");
    }
    let read =
        startup(&rt.ir, kept.path(), Opening::READ).expect("the checkpointed directory comes back");
    let with = read.recovered().clone();
    assert_eq!(
        with.checkpoint.as_deref(),
        Some(path.as_path()),
        "the newest valid checkpoint was chosen"
    );
    assert_eq!(with.checkpoint_version, 1);
    assert_eq!(
        with.replayed, 3,
        "the three transactions after it, and no others"
    );
    assert!(!with.replayed_from_the_beginning());
    assert!(with.refused.is_empty(), "{:?}", with.refused);
    assert_eq!(read.store().digest().expect("recovered"), digest);

    let bare = Dir::new("uncheckpointed");
    {
        let mut opened = startup(&rt.ir, bare.path(), Opening::ACT).expect("the store comes up");
        stock(&rt, opened.store_mut(), 2);
        opened
            .store_mut()
            .commit()
            .expect("the seed is one transaction");
        for nth in 0..3 {
            let row = opened.store().state().members(product)[0];
            opened
                .store_mut()
                .write(row, stock_field, Value::Int(11 + nth));
            opened
                .store_mut()
                .commit()
                .expect("a transaction after the seed");
        }
        assert_eq!(
            opened.store().digest().expect("the state digests"),
            digest,
            "one history, written twice, lands twice"
        );
    }
    let plain = startup(&rt.ir, bare.path(), Opening::READ).expect("the bare directory comes back");
    let without = plain.recovered().clone();
    assert!(without.replayed_from_the_beginning());
    assert_eq!(without.checkpoint, None);
    assert_eq!(without.checkpoint_version, 0);
    assert_eq!(
        without.replayed,
        with.replayed + 1,
        "the checkpoint saved exactly the seed's replay"
    );
    assert!(
        without.records > with.records,
        "a checkpointed log replays strictly fewer records: {} against {}",
        with.records,
        without.records
    );
    assert_eq!(
        plain.store().digest().expect("recovered"),
        digest,
        "and the replay still arrives at the state the log proves"
    );

    measured(
        "recovery",
        started,
        &[
            (
                "frames",
                format!("{} / {}", with.replayed, without.replayed),
            ),
            ("records", format!("{} / {}", with.records, without.records)),
            (
                "checkpoint",
                path.file_name()
                    .expect("a named file")
                    .display()
                    .to_string(),
            ),
            ("at version", with.checkpoint_version.to_string()),
        ],
    );
}

// ----- dependency

#[test]
fn one_cell_write_reaches_its_bindings_and_not_the_unit() {
    // Milestone 6's whole argument, in four numbers. A write of one cell obliges the runtime to rebuild the answers
    // that cell stands in — reached, scheduled, answered — and nothing else. The count this test is built to refuse
    // is a schedule that sweeps the unit: it is the difference between restocking a mug and repainting the shop.
    let started = Instant::now();
    let rt = Runtime::new(built(&shop_source())).expect("shop's artifact loads");
    let dir = Dir::new("impact");
    let mut opened = startup(&rt.ir, dir.path(), Opening::ACT).expect("the store comes up");
    let rows = stock(&rt, opened.store_mut(), 3);
    opened
        .store_mut()
        .commit()
        .expect("the shelf is one transaction");
    let held = opened
        .store()
        .state()
        .members(rt.unit("product").expect("shop declares a product unit"));
    assert_eq!(
        held.len(),
        3,
        "three products, so that narrowing means something"
    );

    // Warm the Reactive region first. An answer can only be expired if it was on file, and a store that has never
    // been asked anything has nothing to throw away — so a cold cache would make the count below prove nothing
    // about narrowing. One paint of the whole view is exactly what `uar ui` does before a press.
    let counter = Tree::build(
        &rt.ir,
        rt.ir
            .view_by_name("counter")
            .expect("shop declares a counter view")
            .id,
    )
    .expect("a declared view builds its own tree");
    let code: Vec<Instr> = counter
        .nodes()
        .iter()
        .map(|node| Instr {
            op: Op::Render(Observer::Element(node.element)),
            at: Loc::Whole,
        })
        .collect();
    paint(&rt, opened.store_mut(), &counter, &code, &Ask::default());
    let warmed = opened.store().answers().len();
    assert!(
        warmed >= held.len(),
        "{warmed} answers on file for three products: a paint must cache what it derived, or nothing expires"
    );

    let caller = Caller::holding([rt.capability("clerk").expect("shop declares a clerk")]);
    let (receipt, changes, reached, scheduled, answered, swept, painted, dropped, left) = {
        let mut window = opened.activate();
        let outcome = rt
            .run(
                "add_stock",
                &[("sku", Value::text(sku_at(1))), ("quantity", Value::Int(5))],
                window.store_mut(),
                &caller,
            )
            .expect("restocking a row that exists is not refused");
        window.absorb(&outcome.trace);
        let receipt = window.commit().expect("the write commits");
        let graph = &rt.image.graph;
        let schedule = graph
            .schedule(
                &rt.ir,
                &receipt.changes,
                graph.order(),
                rt.limits.max_impact,
                window.store(),
            )
            .expect("one cell's write is inside the impact budget");
        let answered = schedule.answers();
        let dropped = window.store_mut().settle(&answered);
        if verbose() {
            // The schedule's own reasons, so a reader who wants to know *why* an answer is in the set can ask the
            // graph instead of reading the scheduler.
            for reason in schedule.describe(&rt.ir) {
                println!("  reach            {reason}");
            }
        }
        (
            receipt,
            schedule.changes(),
            schedule.reached(),
            schedule.len(),
            answered.len(),
            schedule.swept().len(),
            schedule.objects(),
            dropped,
            window.store().answers().len(),
        )
    };
    assert_eq!(receipt.records, 1, "one cell, one record: {receipt:?}");
    assert_eq!(
        changes, receipt.records,
        "and the delta carries it as one change"
    );
    assert_eq!(
        painted,
        vec![rows[1]],
        "the schedule names the row the write moved and none of the ones it did not"
    );
    assert_eq!(
        swept, 0,
        "no observer swept its unit: the graph narrowed the closure to the instance"
    );
    assert!(reached >= 1, "a restock reaches the availability it feeds");
    assert!(
        scheduled >= reached,
        "{scheduled} scheduled work covers {reached} reached answers"
    );
    assert!(
        reached < held.len() * 10,
        "{reached} answers for three products is a sweep, not a closure"
    );
    assert!(answered >= 1, "a restock answers the availability it moved");
    assert!(
        dropped <= answered,
        "{dropped} answers went out of {answered} the schedule named: it cannot expire what it did not reach"
    );
    assert_eq!(
        left,
        warmed - dropped,
        "the answers still on file are the ones the schedule did not name"
    );
    assert!(
        dropped < warmed,
        "{dropped} of {warmed} cached answers expired: a write that reached every answer would be a sweep, which \
         is the thing milestone 6 removed"
    );
    assert!(
        (reached as u64) < rt.limits.max_impact as u64,
        "{reached} answers reached, against a budget of {}",
        rt.limits.max_impact
    );

    measured(
        "dependency",
        started,
        &[
            ("changes", changes.to_string()),
            ("reached", reached.to_string()),
            ("scheduled", scheduled.to_string()),
            ("answered", answered.to_string()),
            ("swept", swept.to_string()),
            ("instances", painted.len().to_string()),
            ("cached", format!("{dropped} of {warmed} → {left}")),
            ("budget", rt.limits.max_impact.to_string()),
        ],
    );
}

// ----- experience

#[test]
fn one_row_of_a_frame_costs_exactly_one_line() {
    // A frame is not a snapshot of a unit, it is a layout of the answers the machine gave. Two counts say so: the
    // lines drawn grow by exactly one per row — the overhead is the view's declarations and never the unit's
    // membership — and a paint narrowed to one row shows one row while still reporting the rows the unit holds.
    let started = Instant::now();
    let rt = Runtime::new(built(&shop_source())).expect("shop's artifact loads");
    let dir = Dir::new("frame-paint");
    let mut opened = startup(&rt.ir, dir.path(), Opening::ACT).expect("the store comes up");
    stock(&rt, opened.store_mut(), 4);
    opened
        .store_mut()
        .commit()
        .expect("the shelf is one transaction");

    let counter = Tree::build(
        &rt.ir,
        rt.ir
            .view_by_name("counter")
            .expect("shop declares a counter view")
            .id,
    )
    .expect("a declared view builds its own tree");
    let code: Vec<Instr> = counter
        .nodes()
        .iter()
        .map(|node| Instr {
            op: Op::Render(Observer::Element(node.element)),
            at: Loc::Whole,
        })
        .collect();
    let ask = Ask::default();
    let whole = paint(&rt, opened.store_mut(), &counter, &code, &ask);
    assert_eq!(
        (whole.shown, whole.total),
        (4, 4),
        "the frame is the whole view"
    );
    let columns = whole.columns().len();
    assert!(columns >= 1, "a list paints at least one column");
    let fixed = whole.drawn().len() - whole.shown;

    // The same view, painted from an activation that wrote one row: the answer set is narrowed, so the frame is.
    let caller = Caller::holding([rt.capability("clerk").expect("shop declares a clerk")]);
    let rendered = {
        let mut window = opened.activate();
        let outcome = rt
            .run(
                "add_stock",
                &[("sku", Value::text(sku_at(2))), ("quantity", Value::Int(5))],
                window.store_mut(),
                &caller,
            )
            .expect("restocking a row that exists is not refused");
        window.absorb(&outcome.trace);
        window.commit().expect("the write commits");
        outcome.rendered
    };
    assert!(
        rendered
            .iter()
            .any(|repaint| matches!(repaint.shows, Shows::Rows(_))),
        "the call repainted per row: {rendered:?}"
    );
    let rows = opened
        .store()
        .state()
        .members(rt.unit("product").expect("shop declares a product unit"));
    let narrow = Frame::compose(&rt.ir, &counter, &rendered, &rows, &ask)
        .expect("a narrowed answer still lays out");
    assert_eq!(narrow.shown, 1, "one row was reached, so one row is drawn");
    assert_eq!(
        narrow.total, 4,
        "…and the frame still says how many the unit holds"
    );
    assert_eq!(
        narrow.columns().len(),
        columns,
        "narrowing which rows are drawn may not drop a column the view declared"
    );
    assert_eq!(
        narrow.drawn().len(),
        narrow.shown + fixed,
        "three rows less drew {} lines less, so a row is one line and the rest is the view",
        whole.drawn().len() - narrow.drawn().len()
    );
    assert!(
        narrow.drawn().len() <= narrow.shown + whole.drawn().len() - whole.shown + 1,
        "the plan's bound, rows + 3, is met by the table alone: the view's own headings and buttons are the rest"
    );

    measured(
        "experience",
        started,
        &[
            (
                "drawn lines",
                format!("{} / {}", whole.drawn().len(), narrow.drawn().len()),
            ),
            ("columns", columns.to_string()),
            ("shown", format!("{} / {}", whole.shown, narrow.shown)),
            ("total", whole.total.to_string()),
            ("overhead", fixed.to_string()),
        ],
    );
}

// ----- migration

#[test]
fn a_rename_moves_two_records_per_instance_and_one_step() {
    // A migration is charged per instance that holds the renamed property, and one extra record says the schema
    // moved. Linear means exactly that: nine instances cost five more pairs than four, and no instance costs a
    // second transaction. The alternative — rewriting every row of the unit — is what the count would show if the
    // step walked instances that never held the field.
    let started = Instant::now();
    let v1 = Runtime::new(built(&shop_source())).expect("shop's artifact loads");
    let v2 = Runtime::new(built(&shop_v2_source())).expect("shop v2's artifact loads");

    let mut counted = Vec::new();
    let mut upgraded = Vec::new();
    let mut committed = Vec::new();
    for count in [4usize, 9] {
        let dir = Dir::new("migrate");
        {
            let mut opened = startup(&v1.ir, dir.path(), Opening::ACT)
                .expect("the v1 directory comes up under v1");
            stock(&v1, opened.store_mut(), count);
            opened
                .store_mut()
                .commit()
                .expect("the shelf is one transaction");
        }
        let carried = startup(&v2.ir, dir.path(), Opening::ACT)
            .expect("the step is declared, walkable and offered by a command");
        assert_eq!(carried.word(), "migrated");
        let audit = Store::audit(dir.path(), &expect(&v2.ir))
            .expect("a carried store audits under the definition that carried it");
        let frame = audit
            .recent(1)
            .last()
            .expect("the step was the last transaction");
        counted.push(
            frame
                .records
                .iter()
                .filter(|record| matches!(record, Record::Set { .. } | Record::Unset { .. }))
                .count(),
        );
        upgraded.push(
            frame
                .records
                .iter()
                .filter(|record| matches!(record, Record::Upgraded { .. }))
                .count(),
        );
        committed.push(audit.carried_by());
        assert_eq!(
            audit.migrations,
            vec![(at("0.1.0"), at("0.2.0"))],
            "one declared step, recorded once"
        );
    }
    assert_eq!(
        counted[1] - counted[0],
        2 * 5,
        "five more instances moved ten cells: {} against {}",
        counted[0],
        counted[1]
    );
    assert_eq!(
        counted[0],
        2 * 4,
        "the cheaper run is two records per instance"
    );
    assert_eq!(upgraded, vec![1, 1], "one step record, whoever is counting");
    assert_eq!(
        committed,
        vec![1, 1],
        "…inside one transaction, not one per row"
    );

    measured(
        "migration",
        started,
        &[
            ("instances", "4 / 9".to_string()),
            (
                "records rewritten",
                format!("{} / {}", counted[0], counted[1]),
            ),
            ("step records", upgraded[1].to_string()),
            ("carried by", committed[1].to_string()),
        ],
    );
}

// ----- milestone 4 memory baseline
//
// Every section above counts work and refuses to time it, for the reason `Limits` gives: a budget that reads the
// clock makes an application's outcome depend on the machine that ran it. This section is the one place that does
// read the clock, because an audit of the Memory Engine also has to say what a commit, an append and a recovery
// *cost*, and the plan's rule 12 forbids quoting a number nobody measured.
//
// It asserts nothing about time — no threshold, no ratio between two sizes, no comparison between two runs — so a
// slower machine produces a different report and a valid one. What it does assert is about state: a store that was
// populated, checkpointed, closed and reopened has to come back with the digest it held, because a measurement of
// a broken engine is not a baseline.
//
// Both tests are `#[ignore]`d rather than ordinary because they are slow by construction: the 100 000-row case
// commits twenty times and a commit's cost *is* the subject. A reader reproduces the report with
//
// ```text
// cargo test --release --test performance -- --ignored --nocapture
// ```

/// Time one call and hand back both the elapsed time and whatever it returned.
fn timed<T>(call: impl FnOnce() -> T) -> (Duration, T) {
    let started = Instant::now();
    let value = call();
    (started.elapsed(), value)
}

/// One printed number, in the shape the report's tables are pasted from.
fn report(name: &str, value: &str) {
    println!("  {name:<22} {value}");
}

/// A duration in microseconds, which is the resolution a commit needs.
fn micros(elapsed: Duration) -> String {
    format!("{:.1}", elapsed.as_secs_f64() * 1_000_000.0)
}

/// A duration in milliseconds, for the operations that are measured in whole milliseconds.
fn millis(elapsed: Duration) -> String {
    format!("{:.2}", elapsed.as_secs_f64() * 1_000.0)
}

/// Bytes in kibibytes, because a journal size in raw bytes is a number nobody can read off a screen.
fn kib(bytes: u64) -> String {
    format!("{:.1} KiB", bytes as f64 / 1_024.0)
}

/// `min / p50 / p95 / max / mean` in microseconds. Spread rather than a mean, because the interesting fact about a
/// commit that occasionally takes forty times longer is that it happened at all.
fn spread(samples: &[Duration]) -> String {
    let mut sorted = samples.to_vec();
    sorted.sort();
    let last = sorted.len() - 1;
    let at = |fraction: f64| -> Duration { sorted[((last as f64 * fraction).round()) as usize] };
    let mean = sorted.iter().sum::<Duration>() / sorted.len() as u32;
    format!(
        "min {} / p50 {} / p95 {} / max {} / mean {} us",
        micros(at(0.0)),
        micros(at(0.50)),
        micros(at(0.95)),
        micros(sorted[last]),
        micros(mean),
    )
}

/// The shared inputs of every baseline row: one compiled definition, the schema its declaration authorises, and
/// the symbols the workload touches resolved once so no lookup lands inside a timed section.
struct Baseline {
    rt: Runtime,
    schema: Schema,
    product: SymbolId,
    /// The six stored properties of a product row, in the order `shelve` writes them.
    fields: Vec<SymbolId>,
    /// `product.stock`, the cell a single-object update writes.
    stock: SymbolId,
}

impl Baseline {
    fn new() -> Baseline {
        let rt = Runtime::new(built(&shop_source())).expect("shop's artifact loads");
        let mut fields = Vec::with_capacity(6);
        for path in [
            "product.sku",
            "product.name",
            "product.price",
            "product.stock",
            "product.reserved",
            "product.listed",
        ] {
            fields.push(
                rt.field(path)
                    .unwrap_or_else(|| panic!("shop declares {path}")),
            );
        }
        let stock = fields[3];
        Baseline {
            product: rt.unit("product").expect("shop declares a product unit"),
            schema: Schema::of(&rt.ir),
            fields,
            stock,
            rt,
        }
    }

    /// Stage `count` product rows whose skus begin at `first`.
    ///
    /// [`stock`] numbers from zero every call, which is right for a single shelf and wrong here: twenty batches
    /// of five thousand rows would all claim `SKU-0000`, and a uniqueness scan over twenty duplicates measures a
    /// different shape of work than a uniqueness scan over a hundred thousand distinct values.
    fn shelve(&self, store: &mut Store, first: usize, count: usize) {
        for nth in first..first + count {
            let row = store.create(self.product);
            for (index, field) in self.fields.iter().enumerate() {
                let value = match index {
                    0 => Value::text(sku_at(nth)),
                    1 => Value::text(format!("Item {nth}")),
                    2 => Value::decimal(1250, 2),
                    3 => Value::Int(10),
                    4 => Value::Int(3),
                    _ => Value::Bool(true),
                };
                store.write(row, *field, value);
            }
        }
    }

    /// One size's row: population, ordinary transactions, the components a commit is built from, and recovery
    /// with and without a checkpoint.
    fn measure(&self, size: usize) {
        println!("size {size} rows");
        let dir = Dir::new("baseline");
        let batch = 5_000.min(size);
        let updates = if size >= 100_000 {
            30
        } else if size >= 10_000 {
            100
        } else {
            200
        };
        let rounds = if size >= 100_000 {
            1
        } else if size >= 10_000 {
            2
        } else {
            3
        };

        // 1. Initial population, and the cost of an ordinary transaction reported separately from it. Seeding a
        //    shelf once is a migration-shaped expense; a click that moves one cell is the cost an application pays
        //    a million times, and a baseline that blurs the two says nothing about either.
        let started = Instant::now();
        let mut batches = Vec::new();
        let mut placed = 0;
        let mut records = 0;
        let mut frame_bytes = 0;
        let mut timings = Vec::with_capacity(updates);
        let mut sets = Vec::new();
        let (held, journal, objects);
        {
            let mut opened = startup(&self.rt.ir, dir.path(), Opening::ACT)
                .expect("a baseline directory comes up");
            while placed < size {
                let take = batch.min(size - placed);
                self.shelve(opened.store_mut(), placed, take);
                let (elapsed, receipt) = timed(|| {
                    let at = opened.store().version();
                    opened
                        .store_mut()
                        .commit_as(at)
                        .expect("a population batch is one transaction")
                });
                records += receipt.records;
                frame_bytes = receipt.frame_bytes;
                batches.push(elapsed);
                placed += take;
            }
            let population = started.elapsed();
            let rows = opened.store().state().members(self.product).to_vec();
            report(
                "population",
                &format!(
                    "{} commit(s), {records} records, {} ms total, {} us per row, last batch {} ms",
                    batches.len(),
                    millis(population),
                    micros(population / size as u32),
                    millis(batches[batches.len() - 1]),
                ),
            );

            // 2. A single-object update: the smallest transaction an application makes, and the one a commit
            //    budget is really about.
            for nth in 0..updates {
                let row = rows[nth % rows.len()];
                opened
                    .store_mut()
                    .write(row, self.stock, Value::Int(10 + nth as i64));
                let (elapsed, receipt) = timed(|| {
                    let at = opened.store().version();
                    opened
                        .store_mut()
                        .commit_as(at)
                        .expect("a one-cell update commits")
                });
                frame_bytes = receipt.frame_bytes;
                timings.push(elapsed);
            }
            report(
                "update n records",
                &format!(
                    "n={updates} frame {frame_bytes} bytes, {}",
                    spread(&timings)
                ),
            );

            // 3. Write sets from one cell to a thousand, which is where an O(state) commit either disappears
            //    behind the fixed cost or starts to dominate it.
            for width in [1usize, 10, 100, 1_000] {
                let mut timings = Vec::with_capacity(rounds);
                let mut staged = 0;
                for round in 0..rounds {
                    for offset in 0..width {
                        let row = rows[(offset * 31 + round * 7) % rows.len()];
                        opened
                            .store_mut()
                            .write(row, self.stock, Value::Int(offset as i64));
                    }
                    let (elapsed, receipt) = timed(|| {
                        let at = opened.store().version();
                        opened
                            .store_mut()
                            .commit_as(at)
                            .expect("a write set commits")
                    });
                    staged = receipt.records;
                    timings.push(elapsed);
                }
                sets.push((width, staged, spread(&timings)));
            }
            for (width, staged, line) in &sets {
                // Fewer records than writes is normal and is the store's own rule: a write that leaves a cell
                // holding the value it already held stages nothing, because there is nothing for the log to
                // remember. Reporting both numbers keeps that visible instead of hiding it behind a width.
                report(
                    &format!("write set {width:>5}"),
                    &format!("n={rounds} {staged} of {width} writes became records, {line}"),
                );
            }

            // 4. The parts a commit is made of, called one at a time on the state the population left behind.
            //    This is the attribution the milestone asked for: if a commit costs more than these four summed,
            //    the difference is the file.
            objects = opened.store().state().objects();
            let (clone, cloned) = timed(|| opened.store().state().clone());
            let (digest, digest_value) = timed(|| {
                opened
                    .store()
                    .digest()
                    .expect("the committed state digests")
            });
            let (index, built) = timed(|| {
                Indexes::build(opened.store().state(), opened.store().version())
                    .expect("the derived index builds")
            });
            let (clash, found) = timed(|| {
                opened
                    .store()
                    .clash(&self.schema)
                    .expect("the uniqueness scan runs")
            });
            assert!(
                found.is_none(),
                "a shelf of distinct skus must not report a clash"
            );
            drop((cloned, built));
            report(
                "component clone",
                &format!("{} us for {objects} objects", micros(clone)),
            );
            report("component digest", &format!("{} us", micros(digest)));
            report("component indexes", &format!("{} us", micros(index)));
            report("component clash", &format!("{} us", micros(clash)));

            journal = opened.store().journal_bytes();
            held = digest_value;
            report(
                "sizes",
                &format!(
                    "journal {} for {objects} objects ({} bytes per object), {records} records seeded",
                    kib(journal),
                    journal / objects as u64,
                ),
            );
        }

        // 5. Recovery with no checkpoint at all: the whole log is folded, and this is the number that grows with
        //    a store's life rather than its size.
        let (before_cost, reader) = timed(|| {
            startup(&self.rt.ir, dir.path(), Opening::READ).expect("the directory comes back")
        });
        let bare = reader.recovered().clone();
        assert_eq!(
            reader.store().digest().expect("a recovered state digests"),
            held,
            "a replay returns the state the log was written from"
        );
        report(
            "reopen no checkpoint",
            &format!(
                "{} ms over {} frame(s) / {} record(s) from version {}",
                millis(before_cost),
                bare.replayed,
                bare.records,
                bare.checkpoint_version,
            ),
        );
        drop(reader);

        // 6. The checkpoint itself, and the same reopen afterwards. Both costs are printed because the trade is
        //    the whole argument for checkpoints: a file written now against a replay paid later.
        //
        //    A checkpoint can also be refused, and that is a measurement rather than a failure to report. The
        //    snapshot writes the encoded graph as one field, and the format carries a field of at most
        //    `MAX_BLOB` bytes, so a state whose encoding passes 1 MiB has no checkpoint available to it at all —
        //    the encoded length is therefore printed beside the answer, which is what makes the ceiling's
        //    arithmetic checkable from the report alone.
        let (reopen_cost, mut opened) = timed(|| {
            startup(&self.rt.ir, dir.path(), Opening::ACT)
                .expect("the directory comes back for writing")
        });
        report("reopen for writing", &format!("{} ms", millis(reopen_cost)));
        let encoded = opened
            .store()
            .state()
            .encode()
            .expect("the committed state encodes, since the same bytes give its digest");
        report(
            "encoded state",
            &format!("{} for {objects} objects", kib(encoded.len() as u64)),
        );
        drop(encoded);
        let (elapsed, checkpoint) = timed(|| opened.store_mut().checkpoint());
        match checkpoint {
            Ok(path) => {
                let bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
                report(
                    "checkpoint write",
                    &format!(
                        "{} ms, {} written to {}",
                        millis(elapsed),
                        kib(bytes),
                        path.file_name().expect("a named file").display(),
                    ),
                );
                let (after_cost, reader) = timed(|| {
                    startup(&self.rt.ir, dir.path(), Opening::READ)
                        .expect("the checkpointed directory comes back")
                });
                let kept = reader.recovered().clone();
                assert_eq!(
                    reader
                        .store()
                        .digest()
                        .expect("a checkpointed recovery digests"),
                    held,
                    "a checkpoint plus its tail returns the same state as the whole log"
                );
                report(
                    "reopen checkpointed",
                    &format!(
                        "{} ms over {} frame(s) / {} record(s) from version {}, snapshot {}",
                        millis(after_cost),
                        kept.replayed,
                        kept.records,
                        kept.checkpoint_version,
                        kib(bytes),
                    ),
                );
            }
            Err(error) => {
                report(
                    "checkpoint write",
                    &format!(
                        "refused after {} ms: {:?} {} : {}",
                        millis(elapsed),
                        error.kind,
                        error.kind.code(),
                        error,
                    ),
                );
                report(
                    "reopen checkpointed",
                    "not measured, because nothing was written to reopen from",
                );
            }
        }
    }

    /// What an append and its `sync_all` cost with none of the store's reasoning around it: a journal on its own,
    /// frames of one to a thousand records, the record vectors built before any clock is started.
    fn journal(&self) {
        println!("journal append (a log on its own: no clone, no digest, no index)");
        let header = expect(&self.rt.ir);
        for width in [1usize, 10, 100, 1_000] {
            let dir = Dir::new("append");
            let path = dir.path().join(JOURNAL_FILE);
            let mut journal =
                Journal::create(&path, &header).expect("an empty journal takes its header frame");
            let rounds = 300;
            let frames: Vec<Vec<Record>> = (0..rounds)
                .map(|round| {
                    (0..width)
                        .map(|nth| {
                            Record::create(ObjId::new(
                                self.product,
                                1 + (round * width + nth) as u64,
                            ))
                        })
                        .collect()
                })
                .collect();
            let mut timings = Vec::with_capacity(rounds);
            let mut written = 0;
            for frame in &frames {
                let (elapsed, bytes) = timed(|| journal.commit(frame).expect("a frame appends"));
                written += bytes;
                timings.push(elapsed);
            }
            let replay = Journal::read(&path, &header).expect("what was appended reads back");
            assert_eq!(
                replay.commits(),
                rounds,
                "every frame is there to be folded"
            );
            report(
                &format!("frame {width:>5} records"),
                &format!(
                    "n={rounds} {} bytes per frame, {} per record, {}",
                    written / rounds,
                    written / rounds / width.max(1),
                    spread(&timings),
                ),
            );
        }
    }
}

#[test]
#[ignore = "scale baseline: prints timings and asserts no number"]
fn the_milestone_4_memory_baseline() {
    let base = Baseline::new();
    println!("== uar milestone 4 memory baseline ==");
    report(
        "definition",
        "examples/shop.uar, six stored cells per product row",
    );
    report(
        "profile",
        "cargo test --release (opt-level 3, lto fat, codegen-units 1)",
    );
    report(
        "platform",
        &format!(
            "{} {} {}-bit, {} logical CPU(s)",
            std::env::consts::OS,
            std::env::consts::ARCH,
            usize::BITS,
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(0),
        ),
    );
    report(
        "limits",
        &format!(
            "MAX_FRAME {} bytes per transaction, MAX_BLOB {} bytes per field, MAX_ITEMS {} items per section",
            MAX_FRAME,
            uar::memory::codec::MAX_BLOB,
            uar::memory::codec::MAX_ITEMS,
        ),
    );
    for size in [1_000usize, 10_000, 100_000] {
        base.measure(size);
    }
    base.journal();
}

/// The three ceilings a store can reach, found by walking into them rather than by reading the constants: what one
/// transaction may hold, how large a state may become before it cannot be checkpointed, and how large before it
/// cannot be written down at all.
#[test]
#[ignore = "limit probe: grows state and write sets until the encoding or the frame refuses"]
fn a_bigger_store_meets_the_encoding_limits() {
    let base = Baseline::new();
    println!("== uar milestone 4 limit probe ==");

    // The frame ceiling. A transaction bigger than `MAX_FRAME` is refused before a byte of it reaches the log, so
    // the number a caller wants is how many records fit — and that depends entirely on the record's shape. The
    // size is therefore measured from a commit of the *same* shape being staged afterwards: a create plus six
    // writes costs three times what a bare create costs, and arithmetic done on the wrong shape accepts a frame it
    // should have refused. That mistake is left visible in the report rather than hidden.
    let dir = Dir::new("frame");
    let mut opened =
        startup(&base.rt.ir, dir.path(), Opening::ACT).expect("the probe directory comes up");
    let mixed = {
        base.shelve(opened.store_mut(), 0, 1_000);
        let at = opened.store().version();
        opened
            .store_mut()
            .commit_as(at)
            .expect("a thousand rows seed the store")
    };
    let per_write = (mixed.frame_bytes / mixed.records).max(1);
    for _ in 0..1_000 {
        opened.store_mut().create(base.product);
    }
    let at = opened.store().version();
    let bare = opened
        .store_mut()
        .commit_as(at)
        .expect("a thousand bare creates are one transaction");
    let per_create = (bare.frame_bytes / bare.records).max(1);
    let ceiling = MAX_FRAME / per_create;
    report(
        "bytes per record",
        &format!(
            "{per_write} for a create plus six writes, {per_create} for a bare create, so one frame holds about {ceiling} creates"
        ),
    );
    let before = opened.store().journal_bytes();
    let over = ceiling + ceiling / 4;
    for _ in 0..over {
        opened.store_mut().create(base.product);
    }
    let refused = opened.store_mut().commit().err();
    report(
        "frame ceiling",
        &format!(
            "{over} creates in one transaction, {} bytes claimed, gave {}",
            over * per_create,
            refused
                .map(|error| format!("{:?} {}", error.kind, error.kind.code()))
                .unwrap_or_else(|| "an accepted frame".to_string()),
        ),
    );
    report(
        "refusal cost",
        &format!(
            "the log holds {} after {} commits, exactly the {} it held before, so the refused frame wrote nothing",
            kib(opened.store().journal_bytes()),
            opened.store().commits(),
            kib(before),
        ),
    );
    drop(opened);

    // The checkpoint ceiling, which is tighter than either of the other two and easy to miss because nothing in
    // the store's own vocabulary suggests it: a snapshot carries the whole encoded graph as one field, so
    // `MAX_BLOB` — a limit declared for a property's text — decides the largest store that can be checkpointed.
    // Growing a store a batch at a time and checkpointing after each batch finds the row where it stops, and
    // reports the encoding at the last checkpoint that worked as well as the one that did not.
    let shelf = Dir::new("snapshot");
    let mut opened = startup(&base.rt.ir, shelf.path(), Opening::ACT)
        .expect("the snapshot probe directory comes up");
    let batch = 250;
    let mut placed = 0;
    let mut kept: Option<(usize, u64)> = None;
    let mut stopped = None;
    while placed < 20_000 {
        base.shelve(opened.store_mut(), placed, batch);
        opened
            .store_mut()
            .commit()
            .expect("a snapshot probe batch is one transaction");
        placed += batch;
        let width = opened
            .store()
            .state()
            .encode()
            .expect("the state encodes")
            .len() as u64;
        match opened.store_mut().checkpoint() {
            Ok(_) => kept = Some((placed, width)),
            Err(error) => {
                stopped = Some((placed, width, error));
                break;
            }
        }
    }
    if let Some((rows, width)) = kept {
        report(
            "checkpoint ceiling",
            &format!(
                "last checkpoint at {rows} rows, whose state encoded to {width} bytes against a field limit of {}",
                uar::memory::codec::MAX_BLOB,
            ),
        );
    }
    report(
        "first refusal",
        &match stopped {
            Some((rows, width, error)) => format!(
                "{rows} rows, {width} encoded bytes: {:?} {} : {error}",
                error.kind,
                error.kind.code(),
            ),
            None => "checkpointed 20 000 rows without refusing".to_string(),
        },
    );
    drop(opened);

    // The section ceiling, measured on a bare graph rather than on a store, because the two sides of the format
    // do not agree and a store cannot show it: `encode` writes each of its five sections behind one length
    // prefix, and a prefix refuses only past `u32::MAX`, while `decode` refuses the same count above
    // `MAX_ITEMS`. A state whose cell section passes the reader's bound therefore still digests, still commits
    // and still answers every query — and cannot be read back from an image.
    //
    // Every cell sits on one instance, which is what makes this cheap and what makes the same measurement
    // expensive if written the ordinary way: creating an instance scans that unit's member list, so a million
    // instances cost a million scans (measured on this machine at 986 s for 1 048 577 of them), while a million
    // fields on one instance cost one insert each. The section counts cells either way, so the count being
    // proved is the same count.
    let mut thin = Graph::default();
    let cells = uar::memory::codec::MAX_ITEMS + 1;
    let one = thin.create(base.product);
    let started = Instant::now();
    for nth in 0..cells {
        Host::write(&mut thin, one, SymbolId(1 + nth as u64), Value::Int(1));
    }
    let built = started.elapsed();
    let image = thin
        .encode()
        .expect("the writer's bound is u32::MAX, so a section of a million cells encodes");
    let back = Graph::decode(&image);
    report(
        "section ceiling",
        &format!(
            "{} cells on one instance, built in {} ms, encoded to {}, decoded as {}",
            thin.cells(),
            millis(built),
            kib(image.len() as u64),
            match back {
                Some(graph) => format!("a graph holding {} cells", graph.cells()),
                None => "nothing, because the reader refuses above MAX_ITEMS".to_string(),
            },
        ),
    );
    drop(thin);
    drop(image);

    // The store walk, capped. Growing a journaled store shows what the linear commit costs in wall-clock terms
    // as the state it reasons about grows, and where the machine gives up before the format does. On the run
    // this baseline was taken from, the walk passed 225 000 rows without any refusal — one commit there took
    // about five minutes on a machine short of free memory — so it stops at 150 000 rows and reports the curve
    // it measured rather than a ceiling it cannot reach in a reasonable time.
    let store = Dir::new("state");
    let mut opened = startup(&base.rt.ir, store.path(), Opening::ACT)
        .expect("the state probe directory comes up");
    let batch = 5_000;
    let target = 150_000;
    let mut placed = 0;
    let mut timings = Vec::new();
    let started = Instant::now();
    while placed < target {
        base.shelve(opened.store_mut(), placed, batch);
        let (elapsed, outcome) = timed(|| opened.store_mut().commit());
        match outcome {
            Ok(_) => {
                placed += batch;
                timings.push(elapsed);
                println!(
                    "  .. {placed} rows committed in {} s, journal {}, {} cells, this batch {} ms",
                    started.elapsed().as_secs_f64().round(),
                    kib(opened.store().journal_bytes()),
                    opened.store().state().cells(),
                    millis(elapsed),
                );
            }
            Err(error) => {
                report(
                    "state refusal",
                    &format!(
                        "at {placed} rows: {:?} {} : {error}",
                        error.kind,
                        error.kind.code(),
                    ),
                );
                break;
            }
        }
    }
    if !timings.is_empty() {
        let first = timings[0];
        let last = timings[timings.len() - 1];
        report(
            "state walk",
            &format!(
                "{placed} rows in {} s, {} cells, journal {}, first batch {} ms and last {} ms",
                started.elapsed().as_secs_f64().round(),
                opened.store().state().cells(),
                kib(opened.store().journal_bytes()),
                millis(first),
                millis(last),
            ),
        );
        report(
            "walk limit",
            "stopped by design at 150 000 rows, not by a refusal",
        );
    }
}

/// The two versions `shop_v2.uar` declares a step between.
fn at(text: &str) -> uar::identity::AppVersion {
    uar::identity::AppVersion::parse(text).expect("a version this file names is well formed")
}
