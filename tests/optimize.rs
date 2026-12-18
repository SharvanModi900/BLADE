//! Milestone 8 §8B: the optimizer retires instructions and nothing else.
//!
//! A pass over a plan is only safe if the call it shortens still answers the same way, so this file runs each
//! definition twice — once through [`uar::pipeline_with`] with the pass on, once with `optimize: false` — over
//! identically seeded state, and compares the two answers field by field. Everything but two fields must match:
//! [`steps`](Outcome::steps), which is the whole point of the pass, and
//! [`trace`](Outcome::trace), which lists what the activation retired and therefore cannot be the same length
//! once instructions are gone. Nothing else about a call is allowed to move.
//!
//! The direction of the evidence matters as much as the comparison. `tests/fixtures/fold.uar` is the only
//! definition in this repository that states arithmetic the runtime could have answered while compiling, so it
//! is where a real retirement is asserted; `examples/shop.uar` and `tests/fixtures/restock.uar` are asserted to
//! retire *nothing*, which is the honest expectation for definitions whose expressions all reach live state. A
//! pass that removed instructions from those two would be the interesting failure, and one test is written for
//! exactly that.

use uar::compiler::image::{Optimized, Options};
use uar::execution::{
    Caller, Engine, Focus, Host, Kind, Limits, LiveState, Outcome, Runtime, Trap,
};
use uar::identity::ObjId;
use uar::value::Value;

const FOLD: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fold.uar");

/// The two artifacts one definition produces: the shortened one and the one the pass never saw.
fn pair(path: &str) -> (uar::Artifact, uar::Artifact) {
    let source =
        std::fs::read_to_string(path).unwrap_or_else(|_| panic!("{path} ships with the crate"));
    let built = |optimize: bool| {
        let outcome = uar::pipeline_with(&source, &Options { optimize });
        assert!(
            !outcome.diagnostics.has_errors(),
            "{path} must compile: {:?}",
            outcome.diagnostics.items()
        );
        outcome
            .artifact
            .expect("an accepted definition produces an artifact")
    };
    (built(true), built(false))
}

/// The dump minus its `optimize:` line. That one header line is the only part of a dump allowed to differ
/// between two builds of one definition; everything below it is the artifact, and the artifact of a definition
/// with nothing to retire must be identical.
fn body(dump: &str) -> String {
    dump.lines()
        .filter(|line| !line.starts_with("optimize:"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `optimize:` line itself, which is where each build says what it did.
fn report(dump: &str) -> String {
    dump.lines()
        .find(|line| line.starts_with("optimize:"))
        .expect("every dump states what the pass did")
        .to_string()
}

/// A loaded application and the one bin its command moves.
struct Fold {
    rt: Runtime,
    state: LiveState,
    bin: ObjId,
}

fn put(rt: &Runtime, state: &mut LiveState, obj: ObjId, path: &str, value: Value) {
    let field = rt
        .field(path)
        .unwrap_or_else(|| panic!("'{path}' is not a field of the definition"));
    state.write(obj, field, value);
}

impl Fold {
    fn open(artifact: uar::Artifact, engine: Engine) -> Fold {
        let rt = Runtime::new(artifact)
            .expect("fold's artifact loads, which is its plan compiling")
            .configure(engine, Limits::DEFAULT);
        let unit = rt.unit("bin").expect("fold declares a bin unit");
        let mut state = LiveState::new();
        let bin = state.create(unit);
        put(&rt, &mut state, bin, "bin.sku", Value::text("BIN-1"));
        put(&rt, &mut state, bin, "bin.count", Value::Int(100));
        Fold { rt, state, bin }
    }

    /// The fixture's one command, holding the capability it requires.
    fn call(&mut self, quantity: i64) -> Result<Outcome, Trap> {
        self.run("BIN-1", quantity)
    }

    fn run(&mut self, sku: &str, quantity: i64) -> Result<Outcome, Trap> {
        let caller = Caller::holding(vec![
            self.rt
                .capability("clerk")
                .expect("fold grants the clerk capability"),
        ]);
        self.rt.run(
            "top_up",
            &[
                ("sku", Value::text(sku)),
                ("quantity", Value::Int(quantity)),
            ],
            &mut self.state,
            &caller,
        )
    }

    fn holds(&self, path: &str) -> Option<Value> {
        let field = self
            .rt
            .field(path)
            .unwrap_or_else(|| panic!("'{path}' is not a field of fold.uar"));
        self.state.field(Focus::Instance(self.bin), field)
    }
}

/// Everything a call is answered with, apart from what the pass is allowed to change.
fn agrees(short: &Outcome, long: &Outcome, what: &str) {
    assert_eq!(short.operation, long.operation, "{what}: which plan ran");
    assert_eq!(short.columns, long.columns, "{what}: the receipt");
    assert_eq!(short.value, long.value, "{what}: the scalar answer");
    assert_eq!(short.rendered, long.rendered, "{what}: the repaints");
    assert_eq!(short.violations, long.violations, "{what}: the warnings");
    assert_eq!(
        short.recomputed, long.recomputed,
        "{what}: how much was re-derived"
    );
    assert_eq!(
        short.verified, long.verified,
        "{what}: how much was re-proved"
    );
    assert_eq!(
        short.answered, long.answered,
        "{what}: what the cache served"
    );
    assert_eq!(short.rows, long.rows, "{what}: how many rows were met");
    assert_eq!(
        short.peak_depth, long.peak_depth,
        "{what}: how deep reading went"
    );
}

#[test]
fn a_folded_plan_answers_the_call_the_plain_plan_answers() {
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let (short, long) = pair(FOLD);
        // The fixture states four literal pairs — a derived field, a precondition and one write per command — so
        // eight instructions are what its own arithmetic costs. Pinning the number is the point: a pass that
        // stopped folding, or one that started removing more, fails here first.
        assert_eq!(
            short.image.optimized,
            Optimized {
                ran: true,
                removed: 8
            }
        );
        assert_eq!(
            long.image.optimized,
            Optimized {
                ran: false,
                removed: 0
            },
            "a build that skipped the pass must say it skipped the pass"
        );
        assert_eq!(short.image.entries.len(), long.image.entries.len());
        assert_eq!(short.image.plans.len(), long.image.plans.len());
        assert_eq!(
            short.image.steps() + short.image.optimized.removed,
            long.image.steps(),
            "the count is the difference the dump shows, not a claim beside it"
        );
        // A fold replaces operands, never reach: the concepts the plan names are the same set either way.
        for (built, plain) in short.image.plans.iter().zip(&long.image.plans) {
            assert_eq!(
                built.identity(&short.ir),
                plain.identity(&long.ir),
                "a shorter plan may not name another concept"
            );
            assert_eq!(built.mode, plain.mode);
            assert_eq!(built.footprint, plain.footprint);
        }

        let mut optimized = Fold::open(short, engine);
        let mut unoptimized = Fold::open(long, engine);
        let fast = optimized
            .call(20)
            .expect("twenty is at least the ten the guard states");
        let slow = unoptimized
            .call(20)
            .expect("the same guard, unbuilt, states the same ten");
        agrees(&fast, &slow, "top_up of 20");
        assert!(
            fast.steps < slow.steps,
            "the folded plan retired six instructions and the call retired {} against {}",
            fast.steps,
            slow.steps
        );
        // `6 * 7` became `42` at compile time, and the write still added forty-two.
        let given = optimized
            .rt
            .symbol("fold.field.top_up.out0.count")
            .expect("an output is interned with the operation");
        assert_eq!(fast.columns, vec![(given, vec![Value::Int(142)])]);
        assert_eq!(optimized.holds("bin.count"), Some(Value::Int(142)));
        assert_eq!(unoptimized.holds("bin.count"), Some(Value::Int(142)));
    }
}

#[test]
fn a_folded_guard_refuses_the_call_the_plain_guard_refuses() {
    // The case a fold is most feared to break: the arithmetic that would have failed is gone, and with it the
    // refusal. `12 - 2` answers `10`, so the guard still compares against ten — but a five is refused by the
    // same instruction, under the same trap, either way.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let (short, long) = pair(FOLD);
        let mut optimized = Fold::open(short, engine);
        let mut unoptimized = Fold::open(long, engine);
        let fast = optimized.call(5).expect_err("five is below the folded ten");
        let slow = unoptimized
            .call(5)
            .expect_err("and below the unfolded twelve minus two");
        assert_eq!(fast.kind, slow.kind);
        assert_eq!(fast.op, slow.op, "the trap names the same instruction");
        assert_eq!(fast.detail, slow.detail);
        assert_eq!(fast.kind, Kind::GuardFailed);
        assert_eq!(
            optimized.holds("bin.count"),
            Some(Value::Int(100)),
            "a refused call wrote nothing, folded or not"
        );
        assert_eq!(unoptimized.holds("bin.count"), Some(Value::Int(100)));
    }
}

#[test]
fn a_folded_find_still_refuses_the_row_it_cannot_name() {
    // Nothing in this call is folded — the sku is an argument and the key comes from state — so the two runs
    // differ only in the guard's arithmetic, and the refusal must arrive identically.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let (short, long) = pair(FOLD);
        let mut optimized = Fold::open(short, engine);
        let mut unoptimized = Fold::open(long, engine);
        let fast = optimized.call(20).expect("the guard is passed");
        let slow = unoptimized.call(20).expect("on both builds");
        agrees(&fast, &slow, "a call that found its bin");
        assert!(
            fast.steps < slow.steps,
            "the plan retired four instructions, and the call that ran it paid for them: {} against {}",
            fast.steps,
            slow.steps
        );

        let before = optimized.state.objects();
        let miss = optimized
            .run("NO-SUCH-BIN", 20)
            .expect_err("no bin is labelled that");
        let same = unoptimized
            .run("NO-SUCH-BIN", 20)
            .expect_err("on either build");
        assert_eq!(miss.kind, same.kind);
        assert_eq!(miss.detail, same.detail);
        assert_eq!(miss.op, "MEM.FIND");
        assert_eq!(
            optimized.state.objects(),
            before,
            "a refused call mints nothing"
        );
    }
}

#[test]
fn every_shipped_definition_that_reaches_for_state_retires_nothing() {
    // The honest half of the claim. No definition in this repository computes a number from two literals
    // except `fold.uar`, so the pass must hand every one of them back with the same bytes: same steps, same
    // dump, same plan. A pass that quietly shortened shop.uar would be changing a plan its own tests pin
    // instruction for instruction, and this is the test that notices.
    let paths = [
        concat!(env!("CARGO_MANIFEST_DIR"), "/examples/shop.uar"),
        FOLD,
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/restock.uar"),
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/valid.uar"),
    ];
    for path in paths {
        let (short, long) = pair(path);
        assert!(
            short.image.optimized.ran,
            "{path}: the default build runs the pass"
        );
        assert!(
            !long.image.optimized.ran,
            "{path}: the plain build does not"
        );
        let untouched = !path.ends_with("fold.uar");
        let short_dump = short.image.dump(&short.ir);
        let long_dump = long.image.dump(&long.ir);
        assert_eq!(
            report(&long_dump),
            "optimize: skipped",
            "{path}: a build without the pass says so instead of claiming it found nothing"
        );
        if untouched {
            assert_eq!(
                short.image.optimized.removed, 0,
                "{path} states no literal pair, so nothing may go"
            );
            assert_eq!(
                report(&short_dump),
                "optimize: ran, nothing retired",
                "{path}: the pass ran and had nothing to say about it"
            );
            assert_eq!(
                short.image.steps(),
                long.image.steps(),
                "{path}: the step count is the same because the sequence is"
            );
            assert_eq!(
                body(&short_dump),
                body(&long_dump),
                "{path}: every instruction below the header is the one without the pass"
            );
        } else {
            assert_eq!(
                report(&short_dump),
                format!(
                    "optimize: ran, {} instructions retired",
                    short.image.optimized.removed
                ),
                "{path} was written to be folded, and its dump counts the retirements"
            );
            assert_ne!(
                body(&short_dump),
                body(&long_dump),
                "{path} states literal pairs, so its instructions must differ"
            );
        }
    }
}

#[test]
fn two_builds_of_one_definition_agree_about_the_pass_that_ran() {
    // The pass is deterministic — same bytes in, same instructions out — which is what lets a report state a
    // retirement count at all rather than a range.
    let (first, _) = pair(FOLD);
    let (again, _) = pair(FOLD);
    assert_eq!(first.image.optimized, again.image.optimized);
    assert_eq!(first.image.dump(&first.ir), again.image.dump(&again.ir));
    let default = uar::pipeline(&std::fs::read_to_string(FOLD).expect("the fold fixture ships"));
    assert_eq!(
        default.artifact.expect("fold compiles").image.optimized,
        first.image.optimized,
        "`pipeline` is the default `Options`"
    );
}
