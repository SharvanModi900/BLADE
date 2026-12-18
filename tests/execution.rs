//! Milestone 3 integration: shop's compiled image, actually executed.
//!
//! # What is being proved, and by which test
//!
//! The subsystem's central claim is that **one definition has one meaning, whichever machine runs it**. The
//! plan and entry listings in `tests/image.rs` prove the artifact is the right *sequence*; this file proves
//! the sequence *answers*. Three kinds of evidence, in this order:
//!
//! * **equivalence** — every plan and every entry is run twice, over two identically seeded states, once by
//!   the interpreter and once by the bytecode VM, and the whole [`Outcome`] is compared. Equal instruction
//!   counts are part of the assertion rather than an afterthought: the two machines must retire one
//!   instruction per word *and* per stack operation, which is what makes the rest of the comparison mean
//!   anything.
//! * **the business answer** — the numbers. `available` is stock minus reserved for the row asked about,
//!   `sum(bought.total)` counts this customer's purchases and nobody else's, a binding repaints with what
//!   the state now holds.
//! * **failure and recovery** — §I of the architecture. A caller without a capability, an argument outside
//!   its declared range, a false precondition, a state that breaks a rule, a budget that runs out, a store
//!   that panics: each refuses *one* call, and the caller's state is the one the call started with.
//!
//! # Why some tests hand in their own instruction sequence
//!
//! A body's statements reach `MEM.STORE`, `MEM.CREATE` and `GR.LINK` through the compiler now, because
//! `examples/shop.uar` states them — and the last section of this file runs those compiled plans rather than
//! hand-built ones. Four instructions no definition in the repository states remain: `MEM.DROP`, `GR.UNLINK`,
//! `LOG.NEG` and `LOG.AT`. Those are still driven through [`Request::operation`] = `None` with a declared effect
//! footprint, which is the same path a host takes for an instruction no definition reached yet, and it is honest
//! about which sequences the compiler never wrote.
//!
//! Milestone 8 adds five more that a body needs — `LOG.BIND`, `LOG.LOCAL`, `MEM.STAND`, `LOG.BRANCH` and
//! `LOG.REFUSE`. They are driven the same way, at the end of the hand-built section, and one of the properties
//! that proves is that a branch costs the *same* number of budget steps whichever arm it takes — which is only
//! observable because both machines count instructions rather than words.
//!
//! `tests/fixtures/restock.uar` is the counterpart: a definition that *does* state bodies, so the last section
//! runs a compiled plan rather than a hand-built one and compares the two machines over its answer, its writes
//! and its refusals.
//!
//! Together the two routes cover the whole set: every opcode in [`Op`] is retired by at least one call in this
//! file, on the interpreter and on the VM, which is the property that lets the plan-vs-body split change
//! later without the machines drifting apart. Verified by listing the mnemonics `uar image examples/shop.uar`
//! emits against the `Op` variants the hand-built sequences above name.

use std::cell::Cell;

use uar::compiler::image::{Instr, Op};
use uar::definition::expression::BinOp;
use uar::definition::ir::Effect;
use uar::dependency::Observer;
use uar::diagnostic::Loc;
use uar::diagnostic::code;
use uar::execution::{
    Caller, Engine, Focus, Host, Kind, Limits, LiveState, Outcome, Repaint, Request, Runtime,
    Shows, Trap,
};
use uar::identity::{ObjId, SymbolId, fingerprint};
use uar::value::{Timestamp, Value};

/// shop, compiled. Not the subject of these tests, but the only honest source of a plan: hand-writing one
/// would be testing my memory of the compiler instead of the compiler's output.
fn artifact() -> uar::Artifact {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/shop.uar");
    let source = std::fs::read_to_string(path).expect("the shop example ships with the crate");
    let (artifact, diagnostics) = uar::build_verbose(&source);
    assert!(
        !diagnostics.has_errors(),
        "shop must build: {:?}",
        diagnostics.items()
    );
    artifact.expect("an accepted definition produces an artifact")
}

/// The instances this fixture mints, named the way the shop talks about them.
struct Rows {
    mug: ObjId,
    cup: ObjId,
    ann: ObjId,
    bo: ObjId,
    ann_order: ObjId,
    bo_order: ObjId,
    /// Only the first line is named: it is the one the relation-narrowing test stands on.
    mug_line: ObjId,
}

/// A loaded application and the state it is running against.
struct Shop {
    rt: Runtime,
    state: LiveState,
    rows: Rows,
}

/// Seed a graph through the [`Host`] contract — the same boundary the engine reads through, so the fixture
/// cannot accidentally depend on storage the runtime never sees.
///
/// Two products (one listed at a price, one unlisted at zero, which the shop's own rule permits), two
/// customers, one purchase each with the lines that make the totals add up exactly to what was paid, and a
/// wish list whose second entry breaks a `warning` rule.
fn seed(rt: &Runtime) -> (LiveState, Rows) {
    let mut state = LiveState::new();
    let product = rt.unit("product").expect("shop declares a product unit");
    let customer = rt.unit("customer").expect("shop declares a customer unit");
    let purchase = rt.unit("purchase").expect("shop declares a purchase unit");
    let line = rt.unit("line").expect("shop declares a line unit");
    let mug = state.create(product);
    let cup = state.create(product);
    let ann = state.create(customer);
    let bo = state.create(customer);
    let ann_order = state.create(purchase);
    let bo_order = state.create(purchase);
    let mug_line = state.create(line);
    let cup_line = state.create(line);
    let bo_line = state.create(line);

    put(rt, &mut state, mug, "product.sku", Value::text("MUG-1"));
    put(rt, &mut state, mug, "product.name", Value::text("Mug"));
    put(
        rt,
        &mut state,
        mug,
        "product.price",
        Value::decimal(1250, 2),
    );
    put(rt, &mut state, mug, "product.stock", Value::Int(10));
    put(rt, &mut state, mug, "product.reserved", Value::Int(3));
    put(rt, &mut state, mug, "product.listed", Value::Bool(true));

    put(rt, &mut state, cup, "product.sku", Value::text("CUP-2"));
    put(rt, &mut state, cup, "product.name", Value::text("Cup"));
    put(rt, &mut state, cup, "product.price", Value::decimal(0, 2));
    put(rt, &mut state, cup, "product.stock", Value::Int(0));
    put(rt, &mut state, cup, "product.reserved", Value::Int(0));
    // Unlisted at zero: `not listed or price > 0.00` holds because of its first half, which is the case the
    // constraint was written for.
    put(rt, &mut state, cup, "product.listed", Value::Bool(false));

    put(rt, &mut state, ann, "customer.display", Value::text("Ann"));
    put(rt, &mut state, bo, "customer.display", Value::text("Bo"));

    for (order, reference, paid) in [(ann_order, "A-1", 3000), (bo_order, "B-1", 500)] {
        put(
            rt,
            &mut state,
            order,
            "purchase.reference",
            Value::text(reference),
        );
        put(
            rt,
            &mut state,
            order,
            "purchase.placed_at",
            Value::Timestamp(Timestamp::from_micros(1_700_000_000_000_000)),
        );
        put(
            rt,
            &mut state,
            order,
            "purchase.paid",
            Value::decimal(paid, 2),
        );
    }

    for (row, position, quantity, unit_price) in [
        (mug_line, 1, 2, 1250),
        (cup_line, 2, 1, 500),
        (bo_line, 1, 1, 500),
    ] {
        put(rt, &mut state, row, "line.position", Value::Int(position));
        put(rt, &mut state, row, "line.quantity", Value::Int(quantity));
        put(
            rt,
            &mut state,
            row,
            "line.unit_price",
            Value::decimal(unit_price, 2),
        );
    }

    let bought = rt.symbol("shop.rel.bought").expect("bought is declared");
    let purchase_line = rt
        .symbol("shop.rel.purchase_line")
        .expect("purchase_line is declared");
    let line_product = rt
        .symbol("shop.rel.line_product")
        .expect("line_product is declared");
    let wishlist = rt
        .symbol("shop.rel.wishlist")
        .expect("wishlist is declared");
    state.connect(bought, ann, ann_order);
    state.connect(bought, bo, bo_order);
    state.connect(purchase_line, ann_order, mug_line);
    state.connect(purchase_line, ann_order, cup_line);
    state.connect(purchase_line, bo_order, bo_line);
    state.connect(line_product, mug_line, mug);
    state.connect(line_product, cup_line, cup);
    state.connect(line_product, bo_line, cup);

    // An attribute of an edge, read by `MEM.EDGE` off the edge and not off either customer.
    let rank = rt
        .symbol("shop.attr.wishlist.added_rank")
        .expect("added_rank is declared");
    state.connect(wishlist, ann, mug);
    state.write_edge(wishlist, ann, mug, rank, Value::Int(4));
    // Tenth-plus-one wish: the rule is a warning, so the shop keeps working and says so.
    state.connect(wishlist, bo, mug);
    state.write_edge(wishlist, bo, mug, rank, Value::Int(11));

    (
        state,
        Rows {
            mug,
            cup,
            ann,
            bo,
            ann_order,
            bo_order,
            mug_line,
        },
    )
}

fn put(rt: &Runtime, state: &mut LiveState, obj: ObjId, path: &str, value: Value) {
    let field = rt
        .field(path)
        .unwrap_or_else(|| panic!("'{path}' is not a field of the definition"));
    state.write(obj, field, value);
}

impl Shop {
    fn open(engine: Engine) -> Self {
        Self::bounded(engine, Limits::DEFAULT)
    }

    fn bounded(engine: Engine, limits: Limits) -> Self {
        let rt = Runtime::new(artifact())
            .expect("shop's artifact loads")
            .configure(engine, limits);
        let (state, rows) = seed(&rt);
        Shop { rt, state, rows }
    }

    fn symbol(&self, path: &str) -> SymbolId {
        self.rt
            .symbol(path)
            .unwrap_or_else(|| panic!("'{path}' is not a concept in shop.uar"))
    }

    fn field(&self, path: &str) -> SymbolId {
        self.rt
            .field(path)
            .unwrap_or_else(|| panic!("'{path}' is not a field in shop.uar"))
    }

    /// How the definition spells one identity, so an assertion can name a column and be read back.
    fn name(&self, field: SymbolId) -> &str {
        self.rt
            .ir
            .symbols
            .path(field)
            .unwrap_or("<an identity the definition never declared>")
    }

    /// Run a plan by name, holding one capability.
    fn call(
        &mut self,
        operation: &str,
        args: &[(&str, Value)],
        capability: &str,
    ) -> Result<Outcome, Trap> {
        let caller = self.caller(capability);
        self.rt.run(operation, args, &mut self.state, &caller)
    }

    fn caller(&self, capability: &str) -> Caller {
        Caller::holding(vec![
            self.rt
                .capability(capability)
                .unwrap_or_else(|| panic!("'{capability}' is not a capability")),
        ])
    }

    /// Ask one declaration directly, at one focus: the path a plan takes through `TX.RECOMPUTE`, taken
    /// without a plan, so a derivation's answer is measurable on its own.
    fn derive(&mut self, path: &str, focus: Focus) -> Result<Outcome, Trap> {
        let observer = Observer::Derived(self.symbol(path));
        self.watch(observer, focus)
    }

    fn watch(&mut self, observer: Observer, focus: Focus) -> Result<Outcome, Trap> {
        let entry = self
            .rt
            .image
            .entry(observer)
            .expect("the declaration has a compiled entry");
        let request = Request {
            operation: None,
            code: &entry.code,
            program: None,
            focus,
            args: Vec::new(),
            effects: &[],
        };
        self.rt.invoke(&mut self.state, &Caller::none(), &request)
    }

    /// Run an instruction sequence the compiler cannot yet emit, with the footprint it would have declared.
    fn execute(
        &mut self,
        code: &[Instr],
        focus: Focus,
        effects: &[Effect],
    ) -> Result<Outcome, Trap> {
        let request = Request {
            operation: None,
            code,
            program: None,
            focus,
            args: Vec::new(),
            effects,
        };
        self.rt.invoke(&mut self.state, &Caller::none(), &request)
    }

    fn holds(&self, obj: ObjId, path: &str) -> Option<Value> {
        self.state.field(Focus::Instance(obj), self.field(path))
    }
}

/// Both machines, over two identically seeded states, one call each.
fn agree<F>(build: F) -> (Outcome, Outcome)
where
    F: Fn(&mut Shop) -> Result<Outcome, Trap>,
{
    let mut first = Shop::open(Engine::Interpreter);
    let mut second = Shop::open(Engine::Bytecode);
    let left = build(&mut first).expect("the interpreter's answer");
    let right = build(&mut second).expect("the VM's answer");
    assert_eq!(
        left.steps, right.steps,
        "one instruction per word, and per stack operation"
    );
    (left, right)
}

/// One call as the application makes it: the operation, the arguments typed for it, and the capability its
/// caller holds. Named because the equivalence harness below hands one of these to two machines, and a reader
/// should see three parts rather than count parentheses.
type Call = (&'static str, Vec<(&'static str, Value)>, &'static str);

/// Every plan, called the way the application calls it.
fn calls() -> Vec<Call> {
    vec![
        ("list_products", vec![], "shopper"),
        (
            "product_detail",
            vec![("sku", Value::text("MUG-1"))],
            "shopper",
        ),
        (
            "add_stock",
            vec![("sku", Value::text("MUG-1")), ("quantity", Value::Int(5))],
            "clerk",
        ),
        (
            "price_product",
            vec![
                ("sku", Value::text("MUG-1")),
                ("price", Value::decimal(1199, 2)),
            ],
            "clerk",
        ),
        (
            "record_purchase",
            vec![
                ("reference", Value::text("R-7")),
                ("sku", Value::text("MUG-1")),
                ("quantity", Value::Int(2)),
                (
                    "placed_at",
                    Value::Timestamp(Timestamp::from_micros(1_700_000_000_000_000)),
                ),
            ],
            "clerk",
        ),
        (
            "retire_product",
            vec![("sku", Value::text("MUG-1"))],
            "owner",
        ),
    ]
}

#[test]
fn every_plan_answers_the_same_on_both_machines() {
    for (name, args, capability) in calls() {
        let mut first = Shop::open(Engine::Interpreter);
        let mut second = Shop::open(Engine::Bytecode);
        let borrowed: Vec<(&str, Value)> = args.clone();
        let left = first
            .call(name, &borrowed, capability)
            .unwrap_or_else(|trap| panic!("{name} on the interpreter: {trap}"));
        let right = second
            .call(name, &borrowed, capability)
            .unwrap_or_else(|trap| panic!("{name} on the VM: {trap}"));
        assert_eq!(
            left, right,
            "{name} must not depend on which machine ran it"
        );
        assert_eq!(
            left.operation,
            first.rt.operation(name),
            "the outcome says which plan ran"
        );
    }
}

#[test]
fn every_entry_answers_the_same_on_both_machines() {
    // The entries are the other half of the artifact: four derivations, five constraints, five bindings,
    // reached through a plan here and directly there, so an entry is compared over every focus the state
    // can offer rather than only the ones a plan happens to visit.
    let paths = [
        "shop.prop.product.available",
        "shop.prop.line.total",
        "shop.prop.purchase.total",
        "shop.prop.customer.spent",
    ];
    for path in paths {
        let mut left = Shop::open(Engine::Interpreter);
        let mut right = Shop::open(Engine::Bytecode);
        // Each derivation is asked at every instance of the unit that owns it.
        for focus in instances(&left, path) {
            let a = left
                .derive(path, focus)
                .unwrap_or_else(|trap| panic!("{path} on the interpreter: {trap}"));
            let b = right
                .derive(path, focus)
                .unwrap_or_else(|trap| panic!("{path} on the VM: {trap}"));
            assert_eq!(a, b, "{path} at {} agreed with itself", focus.describe());
        }
    }
}

/// Every instance the derivation of `path` can stand on.
fn instances(shop: &Shop, path: &str) -> Vec<Focus> {
    let owner = shop
        .rt
        .ir
        .field_owner(shop.symbol(path))
        .and_then(|owner| match owner {
            uar::definition::ir::FieldOwner::Unit(index, _) => Some(shop.rt.ir.units[index].id),
            _ => None,
        })
        .expect("every derivation belongs to a unit");
    shop.state
        .members(owner)
        .into_iter()
        .map(Focus::Instance)
        .collect()
}

#[test]
fn a_query_returns_the_columns_the_operation_declared_and_no_invented_scalar() {
    let (outcome, _) = agree(|shop| shop.call("list_products", &[], "shopper"));
    let namer = Shop::open(Engine::Interpreter);
    let names: Vec<&str> = outcome
        .columns
        .iter()
        .map(|(field, _)| namer.name(*field))
        .collect();
    assert_eq!(
        names,
        [
            "shop.prop.product.sku",
            "shop.prop.product.name",
            "shop.prop.product.price",
            "shop.prop.product.available",
        ],
        "the plan's declared outputs, by identity, in declaration order"
    );
    let values: Vec<Vec<Value>> = outcome
        .columns
        .iter()
        .map(|(_, rows)| rows.clone())
        .collect();
    assert_eq!(
        values,
        vec![
            vec![Value::text("MUG-1"), Value::text("CUP-2")],
            vec![Value::text("Mug"), Value::text("Cup")],
            vec![Value::decimal(1250, 2), Value::decimal(0, 2)],
            // 10 - 3 and 0 - 0, computed rather than stored.
            vec![Value::Int(7), Value::Int(0)],
        ],
        "one column per output, in declaration order, in the state's own row order"
    );
    assert_eq!(
        outcome.value, None,
        "a plan that returns rows has no scalar answer, and inventing one would put a number on a receipt \
         that had none"
    );
    assert_eq!(outcome.recomputed, 0, "a query does not re-derive anything");
    assert!(outcome.rendered.is_empty(), "nothing repaints in a query");
}

#[test]
fn a_derivation_is_never_written_to_state() {
    let mut shop = Shop::open(Engine::Interpreter);
    let available = shop.field("product.available");
    shop.call("list_products", &[], "shopper").unwrap();
    assert!(
        shop.state
            .cells()
            .iter()
            .all(|(_, field, _)| *field != available),
        "the shop's claim is that two rules cannot disagree with `available` because there is nothing to \
         disagree about — which is only true if nothing stores it"
    );
    assert_eq!(
        shop.holds(shop.rows.mug, "product.stock"),
        Some(Value::Int(10))
    );
}

#[test]
fn a_relation_read_sees_only_the_row_being_asked_about() {
    // `sum(bought.total)` for Ann is her two lines, not the shop's ledger: Bo's purchase is real and must
    // not arrive in her answer. This is the requirement that `GR.FOLLOW` then `MEM.SCAN` narrows instead of
    // widens, and it is the reason the scan records the followed set rather than rediscovering it.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let ann = shop
            .derive("shop.prop.customer.spent", Focus::Instance(shop.rows.ann))
            .expect("Ann's derivation runs");
        assert_eq!(ann.value, Some(Value::decimal(3000, 2)), "25.00 + 5.00");
        let bo = shop
            .derive("shop.prop.customer.spent", Focus::Instance(shop.rows.bo))
            .expect("Bo's derivation runs");
        assert_eq!(bo.value, Some(Value::decimal(500, 2)));
        assert_eq!(
            shop.derive(
                "shop.prop.purchase.total",
                Focus::Instance(shop.rows.ann_order)
            )
            .expect("the purchase total")
            .value,
            Some(Value::decimal(3000, 2))
        );
        assert_eq!(
            shop.derive(
                "shop.prop.purchase.total",
                Focus::Instance(shop.rows.bo_order)
            )
            .expect("the other purchase, with one line instead of two")
            .value,
            Some(Value::decimal(500, 2))
        );
        assert_eq!(
            shop.derive("shop.prop.line.total", Focus::Instance(shop.rows.mug_line))
                .expect("a line total")
                .value,
            Some(Value::decimal(2500, 2)),
            "2 × 12.50 at the declared scale"
        );
    }
}

#[test]
fn scanning_without_a_followed_set_is_the_whole_unit() {
    // The contrast that makes the narrowing test above meaningful: the same field, summed across every
    // purchase, answers 35.00. A scan of a unit is a table read; a scan inside a chain is one row's facts.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let total = shop_field_sum(engine, "shop.prop.purchase.total");
        assert_eq!(total, Value::decimal(3500, 2));
    }
}

fn shop_field_sum(engine: Engine, path: &str) -> Value {
    let mut shop = Shop::open(engine);
    let code = vec![
        instr(Op::Scan(shop.symbol("shop.unit.purchase"))),
        instr(Op::Column(shop.symbol(path))),
        instr(Op::Apply {
            func: uar::definition::expression::Func::Sum,
            args: 1,
        }),
    ];
    shop.execute(&code, Focus::Whole, &[])
        .expect("a whole-unit read")
        .value
        .unwrap_or_else(|| panic!("summing a column produces a value"))
}

#[test]
fn an_edge_attribute_is_read_off_the_edge_and_not_off_either_end() {
    // `this.added_rank <= 10`, standing on the edge itself. The dependency engine distinguishes a field
    // write from a link change for the same reason, and the ISA has to keep them apart too.
    let wishlist = "shop.rel.wishlist";
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let relation = shop.symbol(wishlist);
        let held = shop
            .watch(
                Observer::Constraint(shop.symbol("shop.constraint.wish_rank_is_within_ten")),
                Focus::Edge {
                    relation,
                    from: shop.rows.ann,
                    to: shop.rows.mug,
                },
            )
            .expect("the rule is compiled");
        assert_eq!(
            held.value,
            Some(Value::Bool(true)),
            "rank 4 of 10 is a wish"
        );
        let broken = shop
            .watch(
                Observer::Constraint(shop.symbol("shop.constraint.wish_rank_is_within_ten")),
                Focus::Edge {
                    relation,
                    from: shop.rows.bo,
                    to: shop.rows.mug,
                },
            )
            .expect("the same rule at the other edge")
            .value;
        assert_eq!(
            broken,
            Some(Value::Bool(false)),
            "rank 11 is a different feature"
        );
    }
}

#[test]
fn the_runtime_nests_no_deeper_than_the_dependency_engine_promised() {
    // The dependency engine's own static depth for each derivation, met exactly by the activation that runs
    // it. A frame enters one nesting level per derivation it depends on, so a deeper run would mean the
    // machine followed an edge nobody declared, and a shallower one that it skipped a promise.
    let paths = [
        "shop.prop.line.total",
        "shop.prop.product.available",
        "shop.prop.purchase.total",
        "shop.prop.customer.spent",
    ];
    for path in paths {
        let mut shop = Shop::open(Engine::Interpreter);
        let promised = shop
            .rt
            .image
            .graph
            .depth(Observer::Derived(shop.symbol(path)))
            .expect("every derivation is a node in the graph") as u32;
        let focus = instances(&shop, path)
            .into_iter()
            .next()
            .unwrap_or(Focus::Whole);
        let outcome = shop
            .derive(path, focus)
            .unwrap_or_else(|trap| panic!("{path}: {trap}"));
        assert_eq!(
            outcome.peak_depth, promised,
            "{path} is promised at dependency depth {promised}"
        );
    }
    // The chain must actually nest, or the four assertions above are vacuous.
    let shop = Shop::open(Engine::Interpreter);
    assert_eq!(
        shop.rt
            .image
            .graph
            .depth(Observer::Derived(shop.symbol("shop.prop.customer.spent"))),
        Some(2),
        "spent reads purchase.total, which reads line.total"
    );
}

#[test]
fn a_command_reports_what_each_binding_now_shows() {
    let (outcome, _) = agree(|shop| {
        shop.call(
            "add_stock",
            &[("sku", Value::text("MUG-1")), ("quantity", Value::Int(5))],
            "clerk",
        )
    });
    assert_eq!(outcome.recomputed, 1, "`available` was re-evaluated");
    assert_eq!(outcome.verified, 2, "both product rules were re-proved");
    let namer = Shop::open(Engine::Interpreter);
    // Structure rather than sentences. How a repaint *reads* on a screen became the experience engine's claim in
    // milestone 7, and `tests/experience.rs` pins those strings; what this test owns is which bindings the call
    // answered, in the order the plan was compiled, and what each answer actually was.
    let rendered: Vec<String> = outcome
        .rendered
        .iter()
        .map(|repaint| {
            let said = match &repaint.shows {
                // A label is the declaration's own text. A shape and a count are the machine's facts. The values
                // are `Value::render`, which is how one value is written down — not how a column is laid out.
                Shows::Label(label) => format!("label[{label}]"),
                Shows::Single(cell) => format!("{}({})", cell.shape(), cell.count()),
                Shows::Rows(rows) => format!(
                    "rows[{}]: {}",
                    rows.len(),
                    rows.iter()
                        .filter_map(|(_, cell)| cell.scalar().map(Value::render))
                        .collect::<Vec<_>>()
                        .join(" | ")
                ),
            };
            format!("{} = {said}", namer.name(repaint.element))
        })
        .collect();
    assert_eq!(
        rendered,
        vec![
            // The table binds the unit, so it answers one fact about the table rather than that fact once per
            // row; every binding below answers one value per row. Since the operation states a body, the call
            // moved one cell — `MUG-1`'s stock — and the schedule answers each binding with the rows that cell
            // reached. A price or a sku the call never touched repaints *nothing*, which is the milestone-7
            // promise being kept rather than a whole table handed over as the safe guess.
            "shop.element.counter.grid = set(2)",
            "shop.element.price_tag.price = rows[0]: ",
            "shop.element.price_tag.sku = rows[0]: ",
            "shop.element.counter.availability = rows[1]: 12",
            "shop.element.price_tag.available = rows[1]: 12",
        ],
        "five repaints, in the order the plan was compiled, each answering what the state now holds"
    );
    assert!(outcome.violations.is_empty());
    // The five are the elements that bind data: a heading and the two buttons carry labels, so they answer
    // once and are not recomputed by a write to a product.
    assert_eq!(
        outcome
            .rendered
            .iter()
            .filter(|repaint| {
                let name = namer.name(repaint.element);
                name.ends_with("available") || name.ends_with("availability")
            })
            .count(),
        2,
        "both bindings of a derived field repaint with the derived answer, never a stored one"
    );
}

#[test]
fn a_repaint_shows_the_write_the_same_call_made() {
    // The pair a compiled `add_stock` body emits, taken on its own: store the cell, then repaint the binding
    // that depends on the field. Fifteen on hand and three reserved must show as twelve, which is the whole
    // argument for deriving instead of storing.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let stock = shop.field("product.stock");
        let availability = Observer::Element(shop.symbol("shop.element.counter.availability"));
        let code = vec![
            instr(Op::Pin(shop.symbol("shop.op.add_stock"))),
            instr(Op::Constant(Value::Int(15))),
            instr(Op::Store(stock)),
            instr(Op::Render(availability)),
        ];
        let effects = [Effect::Unit(shop.symbol("shop.unit.product"))];
        let outcome = shop
            .execute(&code, Focus::Instance(shop.rows.mug), &effects)
            .expect("a declared write and a repaint");
        assert_eq!(
            shop.holds(shop.rows.mug, "product.stock"),
            Some(Value::Int(15)),
            "the write committed with the activation"
        );
        // Milestone 7 makes the expectation this test used to hold — `"12, 0"`, both products of the shelf —
        // wrong rather than merely different. The call wrote one mug's stock; CUP-2 was never touched, so a
        // repaint that answered it was reporting a row the screen had no new information about. Sweeping every
        // member of the unit is what the dependency engine exists to stop.
        let [Repaint { element, shows }] = outcome.rendered.as_slice() else {
            panic!(
                "the plan repaints the one binding this sequence asks for, met {:?}",
                outcome.rendered
            )
        };
        assert_eq!(*element, shop.symbol("shop.element.counter.availability"));
        let Shows::Rows(rows) = shows else {
            panic!("a per-row binding answers rows, met {shows:?}")
        };
        assert_eq!(
            rows.iter()
                .map(|(obj, cell)| (obj.to_string(), cell.scalar().map(Value::render)))
                .collect::<Vec<_>>(),
            vec![(shop.rows.mug.to_string(), Some("12".to_string()))],
            "the row the write reached, and no other"
        );
    }
}

// ---- failure and recovery ----

#[test]
fn a_caller_without_the_capability_is_refused_and_changes_nothing() {
    // The gate is the first thing a command does, so nothing after it has read or written anything.
    for (name, args, capability) in calls() {
        let mut shop = Shop::open(Engine::Interpreter);
        let before = shop.state.cells().len();
        let caller = Caller::none();
        let trap = shop
            .rt
            .run(name, &args, &mut shop.state, &caller)
            .expect_err("no caller holding anything may run any of shop's plans");
        assert_eq!(trap.kind, Kind::CapabilityDenied, "{name}");
        assert_eq!(trap.op, "CAP.CHECK");
        assert_eq!(
            trap.kind.code(),
            uar::diagnostic::code::EXEC_CAPABILITY_DENIED
        );
        assert_eq!(
            shop.state.cells().len(),
            before,
            "{name} refused before touching state"
        );
        // The right capability, and the plan runs.
        assert!(
            shop.call(name, &args, capability).is_ok(),
            "{name} for {capability}"
        );
    }
}

#[test]
fn a_capability_that_does_not_cover_the_operation_is_still_refused() {
    // `shopper` authorises the two queries and nothing else: capability names are not a hierarchy, and the
    // plan's own requirement is the only thing consulted.
    let mut shop = Shop::open(Engine::Bytecode);
    let trap = shop
        .call(
            "add_stock",
            &[("sku", Value::text("MUG-1")), ("quantity", Value::Int(1))],
            "shopper",
        )
        .expect_err("a shopper cannot restock");
    assert_eq!(trap.kind, Kind::CapabilityDenied);
    assert!(trap.detail.contains("shop.cap.clerk"), "{trap}");
}

#[test]
fn a_missing_required_argument_is_not_filled_in_with_a_default() {
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let trap = shop
            .call("add_stock", &[("sku", Value::text("MUG-1"))], "clerk")
            .expect_err("quantity is required");
        assert_eq!(trap.kind, Kind::ArgumentMissing);
        assert_eq!(
            trap.op, "SEM.DEMAND",
            "absence becomes a failure at the assertion, not at the read"
        );
        assert!(trap.detail.contains("'quantity'"), "{trap}");
    }
}

#[test]
fn an_argument_outside_its_declared_range_is_refused_at_the_argument() {
    // Both shop's `min` declarations are on the *signature*, so both are met by `SEM.MATCH` before the
    // plan's precondition runs. An author who also wrote a guard over the same value gets the argument
    // check first, which is the one that names the parameter.
    let cases = [
        (
            "add_stock",
            vec![("sku", Value::text("MUG-1")), ("quantity", Value::Int(0))],
            "quantity",
        ),
        (
            "price_product",
            vec![
                ("sku", Value::text("MUG-1")),
                ("price", Value::decimal(-1, 2)),
            ],
            "price",
        ),
    ];
    for (name, args, argument) in cases {
        for engine in [Engine::Interpreter, Engine::Bytecode] {
            let mut shop = Shop::open(engine);
            let trap = shop
                .call(name, &args, "clerk")
                .expect_err("{name} cannot be called outside its declared range");
            assert_eq!(trap.kind, Kind::ArgumentType, "{name}");
            assert_eq!(trap.op, "SEM.MATCH");
            assert!(
                trap.detail.contains(&format!("argument '{argument}'")),
                "{trap}"
            );
        }
    }
}

#[test]
fn an_argument_of_the_wrong_type_is_refused_by_name() {
    let mut shop = Shop::open(Engine::Interpreter);
    let trap = shop
        .call(
            "add_stock",
            &[("sku", Value::Int(12)), ("quantity", Value::Int(1))],
            "clerk",
        )
        .expect_err("a number is not a sku");
    assert_eq!(trap.kind, Kind::ArgumentType);
    assert!(trap.detail.contains("was given an int"), "{trap}");
}

#[test]
fn a_false_precondition_refuses_the_call() {
    // `retire_product` guards on `len(sku) >= 1`, and an empty sku satisfies the *type*. So the guard is the
    // instruction that refuses it, which is the distinction between a signature and a precondition.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let before = shop.state.objects();
        let trap = shop
            .call("retire_product", &[("sku", Value::text(""))], "owner")
            .expect_err("an empty sku retires nothing");
        assert_eq!(trap.kind, Kind::GuardFailed);
        assert_eq!(trap.op, "TX.GUARD");
        assert_eq!(trap.kind.code(), uar::diagnostic::code::EXEC_GUARD_FAILED);
        assert_eq!(
            shop.state.objects(),
            before,
            "the call failed; the shop did not change"
        );
    }
}

#[test]
fn a_state_that_breaks_a_declared_rule_fails_the_call() {
    // `stock_covers_reservation` is the application's promise rather than the caller's, so it is met at
    // `TX.VERIFY`, after the guard and the recomputation, and its message is the author's. The reservation is
    // twelve against ten on hand because the call now *does* deliver one: a rule the body could repair would
    // be testing the write rather than the verification.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let reserved = shop.field("product.reserved");
        shop.state.write(shop.rows.mug, reserved, Value::Int(12));
        let trap = shop
            .call(
                "add_stock",
                &[("sku", Value::text("MUG-1")), ("quantity", Value::Int(1))],
                "clerk",
            )
            .expect_err("eleven cannot cover twelve");
        assert_eq!(
            trap.kind,
            Kind::ConstraintViolated,
            "not a guard: the state is at fault"
        );
        assert_eq!(trap.op, "TX.VERIFY");
        assert_eq!(
            trap.detail, "reserved stock cannot exceed the stock the shop holds",
            "the report quotes the definition rather than inventing a message"
        );
        assert_eq!(
            shop.holds(shop.rows.mug, "product.reserved"),
            Some(Value::Int(12))
        );
    }
}

#[test]
fn a_warning_rule_is_reported_and_the_call_continues() {
    // The severity was decided in the definition. A runtime that refused the call anyway would be revising
    // an author's decision from inside a dispatch loop, which is the wrong place to have that argument.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let constraint = shop.symbol("shop.constraint.wish_rank_is_within_ten");
        let code = vec![instr(Op::Verify(Observer::Constraint(constraint)))];
        let outcome = shop
            .execute(&code, Focus::Whole, &[])
            .expect("a warning does not refuse the call");
        assert_eq!(
            outcome.verified, 1,
            "the rule was checked across every edge"
        );
        let findings: Vec<(&SymbolId, &str)> = outcome
            .violations
            .iter()
            .map(|(id, message)| (id, message.as_str()))
            .collect();
        assert_eq!(
            findings,
            vec![(
                &constraint,
                "a wish list beyond ten entries is a different feature"
            )],
            "one finding, naming the rule and quoting its message"
        );
    }
}

#[test]
fn each_budget_stops_the_work_it_bounds() {
    // Three ways to do too much, three codes. Counted rather than timed, so the same call over the same
    // state either finishes or stops the same way on every host.
    let cases = [
        // The query is seven instructions long, and each budget stops a different one of them: the third
        // cannot be paid for, the fourth cannot nest, the third cannot materialise two rows.
        (
            Limits {
                max_steps: 2,
                ..Limits::DEFAULT
            },
            Kind::Steps,
            "MEM.SCAN",
        ),
        (
            Limits {
                max_depth: 0,
                ..Limits::DEFAULT
            },
            Kind::Depth,
            "MEM.COLUMN",
        ),
        (
            Limits {
                max_rows: 1,
                ..Limits::DEFAULT
            },
            Kind::Rows,
            "MEM.SCAN",
        ),
    ];
    for (limits, kind, op) in cases {
        for engine in [Engine::Interpreter, Engine::Bytecode] {
            let mut shop = Shop::bounded(engine, limits);
            let trap = shop.call("list_products", &[], "shopper").expect_err(
                "two products cannot fit inside one row, or a query inside two instructions",
            );
            assert_eq!(trap.kind, kind, "{limits:?}");
            assert_eq!(trap.op, op, "the instruction that met the bound is named");
        }
    }
    // The fourth budget counts answers rather than instructions, and only a call that writes is asked: a query
    // moves nothing, so it owes no rebuild. One line's quantity reaches a row at each level above it, which is
    // more than `max_impact: 1` can pay for — and, unlike the three above, it is refused *whole*.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::bounded(
            engine,
            Limits {
                max_impact: 1,
                ..Limits::DEFAULT
            },
        );
        let quantity = shop.field("line.quantity");
        let line_total = Observer::Derived(shop.symbol("shop.prop.line.total"));
        let line = shop.symbol("shop.unit.line");
        let mug_line = shop.rows.mug_line;
        let code = vec![
            instr(Op::Constant(Value::Int(9))),
            instr(Op::Store(quantity)),
            instr(Op::Recompute(line_total)),
        ];
        let trap = shop
            .execute(&code, Focus::Instance(mug_line), &[Effect::Unit(line)])
            .expect_err("one answer is all this call may rebuild, and it owes more");
        assert_eq!(trap.kind, Kind::Impact);
        assert_eq!(
            trap.kind.code(),
            code::DEP_IMPACT_LIMIT,
            "the limit is the dependency engine's decision, met at an instruction"
        );
        assert_eq!(trap.op, "TX.RECOMPUTE");
        assert!(trap.detail.contains("1 allowed"), "{}", trap.detail);
        assert_eq!(
            shop.holds(mug_line, "line.quantity"),
            Some(Value::Int(2)),
            "reported rather than truncated: a call that could not do all of its rebuilding did none of it"
        );
    }
    // And the same call, unbudgeted, succeeds — which is what makes the three refusals evidence rather than
    // an artifact of a fixture that cannot run at all.
    assert!(
        Shop::open(Engine::Interpreter)
            .call("list_products", &[], "shopper")
            .is_ok()
    );
}

#[test]
fn a_panicking_store_fails_one_call_instead_of_the_process() {
    // `Host` is a trait: the memory engine that takes this role in milestone 4 is allowed to have a bug, and
    // the boundary has to survive one. The trap is reported as the call's outcome, at the plan's own
    // location, and the caller's state is the one the call started with.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let rt = Runtime::new(artifact())
            .expect("shop's artifact loads")
            .configure(engine, Limits::DEFAULT);
        let (state, _) = seed(&rt);
        let mut store = Faulty::new(state, 6);
        let caller = Caller::holding(vec![rt.capability("shopper").expect("shopper is declared")]);
        let request = plan_request(&rt, "list_products", &[]);
        let trap = rt
            .invoke(&mut store, &caller, &request)
            .expect_err("the panic must not reach the caller as a panic");
        assert_eq!(trap.kind, Kind::Panic);
        assert_eq!(trap.op, "CALL");
        assert!(trap.detail.contains("the runtime panicked"), "{trap}");
        assert!(
            store.is_untouched(),
            "rollback covers a host that failed mid-read"
        );
    }
}

#[test]
fn a_call_that_fails_after_a_write_leaves_no_partial_fact() {
    // The interesting half of recovery: a write that landed and a later instruction that refused. Without
    // the activation being the unit of rollback, the caller would be left holding a stock figure that no
    // operation ever committed.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let stock = shop.field("product.stock");
        let code = vec![
            instr(Op::Constant(Value::Int(4040))),
            instr(Op::Store(stock)),
            // Nothing in a definition produces this, and nothing in the kernel can answer it: text has no
            // sign, so the call traps after the write above has landed.
            instr(Op::Constant(Value::text("not a number"))),
            instr(Op::Negate),
        ];
        let effects = [Effect::Unit(shop.symbol("shop.unit.product"))];
        let trap = shop
            .execute(&code, Focus::Instance(shop.rows.mug), &effects)
            .expect_err("negating text has no answer");
        assert_eq!(trap.op, "LOG.NEG");
        assert_eq!(
            shop.holds(shop.rows.mug, "product.stock"),
            Some(Value::Int(10)),
            "the store is where the call started, not where its fourth instruction left it"
        );
    }
}

#[test]
fn consuming_the_last_value_leaves_the_call_without_an_answer() {
    // The rule the two machines share by construction: a program's value is the cell its last producing
    // instruction computed *and nobody took*. A write consumes what it writes, so a store-only program has
    // no answer — and neither engine may report the written number as if it were one.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let stock = shop.field("product.stock");
        let code = vec![instr(Op::Constant(Value::Int(42))), instr(Op::Store(stock))];
        let effects = [Effect::Unit(shop.symbol("shop.unit.product"))];
        let outcome = shop
            .execute(&code, Focus::Instance(shop.rows.mug), &effects)
            .expect("a declared write is allowed");
        assert_eq!(
            shop.holds(shop.rows.mug, "product.stock"),
            Some(Value::Int(42))
        );
        assert_eq!(outcome.value, None, "the value was consumed by the write");
    }
}

#[test]
fn a_write_outside_the_footprint_the_operation_declared_is_refused() {
    // Capability says who may call; the footprint says what a call may touch. `add_stock` declares
    // `writes: ["unit:product"]` and nothing else, so a plan standing on a purchase could not price it.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let price = shop.field("product.price");
        let code = vec![
            instr(Op::Constant(Value::decimal(9999, 2))),
            instr(Op::Store(price)),
        ];
        let trap = shop
            .execute(&code, Focus::Instance(shop.rows.mug), &[])
            .expect_err("nothing declared a write");
        assert_eq!(trap.kind, Kind::EffectDenied);
        assert_eq!(trap.op, "MEM.STORE");
        assert!(trap.detail.contains("never declared"), "{trap}");
        assert_eq!(
            shop.holds(shop.rows.mug, "product.price"),
            Some(Value::decimal(1250, 2)),
            "refused means it did not happen"
        );
    }
}

#[test]
fn instances_are_created_linked_and_deleted_through_the_declaration() {
    // The four state-changing instructions, none of which the compiler can emit yet. Each is checked against
    // what the caller declared it may do and against the relation's own rules, and on both machines: a create
    // the interpreter gets right and the VM gets wrong is the exact bug this milestone exists to prevent.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        state_changes(engine);
    }
}

fn state_changes(engine: Engine) {
    let mut shop = Shop::open(engine);
    let objects = shop.state.objects();
    let links = shop.state.links();
    let line = shop.symbol("shop.unit.line");
    let purchase_line = shop.symbol("shop.rel.purchase_line");
    let order = Value::Ref(shop.rows.ann_order);
    let code = vec![
        instr(Op::Constant(order)),
        instr(Op::Create(line)),
        instr(Op::Link(purchase_line)),
    ];
    let effects = [Effect::Unit(line), Effect::Relation(purchase_line)];
    shop.execute(&code, Focus::Whole, &effects)
        .expect("a declared create and link");
    assert_eq!(shop.state.objects(), objects + 1);
    assert_eq!(shop.state.links(), links + 1);

    // An unlink, across a relation the caller did declare.
    let bought = shop.symbol("shop.rel.bought");
    let code = vec![
        instr(Op::Constant(Value::Ref(shop.rows.ann))),
        instr(Op::Constant(Value::Ref(shop.rows.ann_order))),
        instr(Op::Unlink(bought)),
    ];
    shop.execute(&code, Focus::Whole, &[Effect::Relation(bought)])
        .expect("a declared unlink");
    assert_eq!(shop.state.links(), links);

    // A fresh product has no history, so nothing restricts deleting it.
    let product = shop.symbol("shop.unit.product");
    let code = vec![instr(Op::Create(product)), instr(Op::Drop(product))];
    shop.execute(&code, Focus::Whole, &[Effect::Unit(product)])
        .expect("creating and deleting the same instance is legal");
    assert_eq!(
        shop.state.objects(),
        objects + 1,
        "one line was added and no product remains"
    );

    // MUG-1 has been sold, so `line_product`'s restrict rule refuses to delete the product the ledger
    // points at. The relation's declaration, applied by the engine rather than by a caller's goodwill.
    let code = vec![
        instr(Op::Constant(Value::Ref(shop.rows.mug))),
        instr(Op::Drop(product)),
    ];
    let trap = shop
        .execute(&code, Focus::Whole, &[Effect::Unit(product)])
        .expect_err("a sold product cannot vanish");
    assert_eq!(trap.kind, Kind::ConstraintViolated);
    assert_eq!(trap.op, "MEM.DROP");
    assert!(trap.detail.contains("restrict"), "{trap}");
    assert!(
        shop.state.exists(shop.rows.mug),
        "the refusal left the product alone"
    );
}

#[test]
fn reading_across_the_unit_boundary_is_refused() {
    // The live graph is deliberately schema-free, so the unit boundary is the engine's to enforce: standing
    // on a product and asking for a customer's display name is a plan that contradicts its definition.
    let mut shop = Shop::open(Engine::Interpreter);
    let display = shop.field("customer.display");
    let trap = shop
        .execute(
            &[instr(Op::Load(display))],
            Focus::Instance(shop.rows.mug),
            &[],
        )
        .expect_err("a product holds no display name");
    assert_eq!(trap.kind, Kind::StateRefused);
    assert_eq!(trap.op, "MEM.LOAD");
    assert!(
        trap.detail.contains("shop.prop.customer.display") && trap.detail.contains("customer"),
        "{trap}"
    );
}

#[test]
fn a_read_needing_an_instance_answers_nothing_when_the_call_stands_on_the_whole_unit() {
    // The alternative is a plausible number from the wrong row, which is the worst answer a runtime can
    // give: it looks like data.
    let mut shop = Shop::open(Engine::Bytecode);
    let price = shop.field("product.price");
    let trap = shop
        .execute(&[instr(Op::Load(price))], Focus::Whole, &[])
        .expect_err("no single product's price answers a whole-unit read");
    assert_eq!(trap.kind, Kind::StateRefused);
    assert!(trap.detail.contains("the whole unit"), "{trap}");
}

#[test]
fn indexing_a_collection_answers_the_same_on_both_machines() {
    // `LOG.AT` is the one evaluation instruction no declaration in `shop.uar` reaches: nothing there indexes
    // a row set, a column or a list, so no compiled plan contains it. Bodies and control flow are what will
    // emit it, which is why the two dispatch arms — the interpreter's and the VM's — are driven by hand here
    // instead of being assumed correct until then.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let product = shop.symbol("shop.unit.product");
        let sku = shop.field("product.sku");

        let row = shop
            .execute(
                &[
                    instr(Op::Scan(product)),
                    instr(Op::Constant(Value::Int(1))),
                    instr(Op::At),
                ],
                Focus::Whole,
                &[],
            )
            .expect("a scan has a second row")
            .value
            .expect("indexing a row set answers with the instance it reached");
        assert_eq!(row, Value::Ref(shop.rows.cup), "the state's own row order");

        let cell = shop
            .execute(
                &[
                    instr(Op::Scan(product)),
                    instr(Op::Column(sku)),
                    instr(Op::Constant(Value::Int(0))),
                    instr(Op::At),
                ],
                Focus::Whole,
                &[],
            )
            .expect("a column indexes like a row set")
            .value
            .expect("the first sku is there to be read");
        assert_eq!(cell, Value::text("MUG-1"));

        // Past the end is absence rather than a failure: the caller asked about a row that is not there, and
        // a runtime that errors on that cannot write "the third line, if any" at all.
        let past = shop
            .execute(
                &[
                    instr(Op::Scan(product)),
                    instr(Op::Column(sku)),
                    instr(Op::Constant(Value::Int(9))),
                    instr(Op::At),
                ],
                Focus::Whole,
                &[],
            )
            .expect("an index past the end is a legal question")
            .value
            .expect("absence is still an answer");
        assert_eq!(past, Value::Missing);
    }

    // The two illegal positions are different kinds of wrong, and the engine says which.
    for (engine, position, kind) in [
        (Engine::Interpreter, Value::Int(-1), Kind::Arithmetic),
        (Engine::Bytecode, Value::Int(-1), Kind::Arithmetic),
        (
            Engine::Interpreter,
            Value::text("first"),
            Kind::TypeMismatch,
        ),
        (Engine::Bytecode, Value::text("first"), Kind::TypeMismatch),
    ] {
        let mut shop = Shop::open(engine);
        let product = shop.symbol("shop.unit.product");
        let sku = shop.field("product.sku");
        let trap = shop
            .execute(
                &[
                    instr(Op::Scan(product)),
                    instr(Op::Column(sku)),
                    instr(Op::Constant(position.clone())),
                    instr(Op::At),
                ],
                Focus::Whole,
                &[],
            )
            .expect_err("this index has no answer");
        assert_eq!(trap.kind, kind, "{trap}");
        assert_eq!(trap.op, "LOG.AT");
    }

    // A base that is not a collection: any answer to `5[0]` would be a guess about what the author meant.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let trap = shop
            .execute(
                &[
                    instr(Op::Constant(Value::Int(5))),
                    instr(Op::Constant(Value::Int(0))),
                    instr(Op::At),
                ],
                Focus::Whole,
                &[],
            )
            .expect_err("an integer has no elements");
        assert_eq!(trap.kind, Kind::TypeMismatch, "{trap}");
        assert_eq!(trap.op, "LOG.AT");
    }
}

#[test]
fn an_attribute_of_an_edge_that_is_not_there_is_refused() {
    // Absence and unanswerability are different facts. `added_rank` on a wish that was never made is the
    // second kind, because the graph has no such edge to ask.
    let mut shop = Shop::open(Engine::Interpreter);
    let rank = shop.symbol("shop.attr.wishlist.added_rank");
    let relation = shop.symbol("shop.rel.wishlist");
    let trap = shop
        .execute(
            &[instr(Op::Edge(rank))],
            Focus::Edge {
                relation,
                from: shop.rows.ann,
                to: shop.rows.cup,
            },
            &[],
        )
        .expect_err("Ann never wished for the cup");
    assert_eq!(trap.kind, Kind::StateRefused);
    assert_eq!(trap.op, "MEM.EDGE");
}

#[test]
fn an_argument_cannot_be_read_as_a_field() {
    // An operation's input is not a cell in the graph; a plan that asks for it as one was built against a
    // different definition, which is exactly what `ID.PIN` and this refusal exist to catch.
    let mut shop = Shop::open(Engine::Interpreter);
    // The input's identity, taken from the definition rather than spelled by hand: an argument is owned by
    // the operation, so no instance can hold it.
    let operation = shop
        .rt
        .operation("add_stock")
        .expect("shop declares add_stock");
    let quantity = shop
        .rt
        .ir
        .operation(operation)
        .expect("and it is in the definition")
        .inputs
        .iter()
        .find(|input| &*input.name == "quantity")
        .expect("add_stock takes a quantity")
        .id;
    let trap = shop
        .execute(
            &[instr(Op::Load(quantity))],
            Focus::Instance(shop.rows.mug),
            &[],
        )
        .expect_err("an argument is supplied, not stored");
    assert_eq!(trap.kind, Kind::StaleImage);
    assert_eq!(trap.op, "MEM.LOAD");
    assert!(trap.detail.contains("operation argument"), "{trap}");
    assert!(
        trap.detail.contains(shop.rt.ir.symbol_path(quantity)),
        "the refusal names the identity the plan read: {trap}"
    );
}

#[test]
fn a_pinned_concept_the_definition_no_longer_declares_is_refused_at_the_first_instruction() {
    // A rename changes a fingerprint, so a stale artifact lands here rather than executing the operand's old
    // slot against whatever now occupies it.
    let mut shop = Shop::open(Engine::Bytecode);
    let gone = uar::identity::fingerprint("shop.prop.product.colour");
    let trap = shop
        .execute(&[instr(Op::Pin(gone))], Focus::Whole, &[])
        .expect_err("shop has no colour");
    assert_eq!(trap.kind, Kind::StaleImage);
    assert_eq!(trap.op, "ID.PIN");
    assert!(trap.detail.contains("does not declare"), "{trap}");
}

#[test]
fn a_program_that_does_not_match_its_instructions_is_refused_before_it_runs() {
    // The VM addresses registers by position, so a program paired with the wrong code would read a slot that
    // belongs to a different instruction. One cheap check per call removes the whole class.
    let shop = Shop::open(Engine::Interpreter);
    let add_stock = shop
        .rt
        .operation("add_stock")
        .expect("add_stock is declared");
    let program = shop
        .rt
        .plan_program(add_stock)
        .expect("its program was built at load");
    let code = [instr(Op::Begin)];
    let request = Request {
        operation: None,
        code: &code,
        program: Some(program),
        focus: Focus::Whole,
        args: Vec::new(),
        effects: &[],
    };
    let mut state = LiveState::new();
    let trap = shop
        .rt
        .invoke(&mut state, &Caller::none(), &request)
        .expect_err("39 words cannot be one instruction");
    assert_eq!(trap.kind, Kind::StaleImage);
    assert_eq!(trap.op, "CALL");
    assert!(trap.detail.contains("the program holds 39 words"), "{trap}");
}

#[test]
fn a_transaction_frame_belongs_to_a_command_and_not_to_a_derivation() {
    // A nested read has no frame of its own: rolling one back on its own would leave the write that
    // triggered it standing on a state its own read rejected. So `TX.BEGIN` outside a plan is refused.
    let shop = Shop::open(Engine::Interpreter);
    let (mut state, rows) = seed(&shop.rt);
    let code = [
        instr(Op::Begin),
        instr(Op::Load(shop.field("product.price"))),
    ];
    let request = Request {
        operation: None,
        code: &code,
        program: None,
        focus: Focus::Instance(rows.mug),
        args: Vec::new(),
        effects: &[],
    };
    let trap = shop
        .rt
        .invoke(&mut state, &Caller::none(), &request)
        .expect_err("a derivation cannot open a transaction");
    assert_eq!(trap.kind, Kind::StaleImage);
    assert_eq!(trap.op, "TX.BEGIN");
}

#[test]
fn an_operation_named_by_a_caller_that_does_not_exist_is_refused() {
    let mut shop = Shop::open(Engine::Interpreter);
    let trap = shop
        .call("stocktake", &[], "owner")
        .expect_err("shop has no stocktake");
    assert_eq!(trap.kind, Kind::StaleImage);
    assert_eq!(trap.op, "CALL");
    assert!(trap.detail.contains("declares no operation"), "{trap}");
}

#[test]
fn loading_an_image_built_against_another_definition_is_refused() {
    // The artifact carries both halves, so a mismatch is detectable at load rather than at the instruction
    // that happened to read the wrong operand.
    let mut good = artifact();
    good.image.version.patch += 1;
    let trap = match Runtime::new(good) {
        Ok(_) => panic!("the image no longer describes the definition"),
        Err(trap) => trap,
    };
    assert_eq!(trap.kind, Kind::StaleImage);
    assert_eq!(trap.op, "LOAD");
    assert!(trap.detail.contains("0.1.1"), "{trap}");
}

// ---- helpers that should not be needed for long ----

fn instr(op: Op) -> Instr {
    Instr { op, at: Loc::Whole }
}

/// The request [`Runtime::run`] builds from an operation name, for the tests that must supply their own
/// [`Host`] — which is the point of the trait.
fn plan_request<'a>(rt: &'a Runtime, name: &str, args: &[(&str, Value)]) -> Request<'a> {
    let id = rt.operation(name).expect("shop declares the operation");
    let plan = rt.image.plan(id).expect("the plan is in the image");
    let operation = rt.ir.operation(id).expect("and in the definition");
    let mut bound = Vec::new();
    for (argument, value) in args {
        let input = operation
            .inputs
            .iter()
            .find(|input| &*input.name == *argument)
            .expect("shop declares the argument");
        bound.push((input.id, value.clone()));
    }
    Request {
        operation: Some(id),
        code: &plan.code,
        program: rt.plan_program(id),
        focus: Focus::Whole,
        args: bound,
        effects: &operation.writes,
    }
}

/// A store that fails on purpose, to prove the boundary holds for a host this milestone did not write.
#[derive(Clone)]
struct Faulty {
    inner: LiveState,
    /// The read number at which it panics.
    fail_on: usize,
    reads: Cell<usize>,
    /// Whether anything reached the graph after the panic.
    written: Cell<bool>,
    /// The graph as the caller handed it over, so `is_untouched` compares instead of guessing.
    objects: usize,
    links: usize,
}

impl Faulty {
    fn new(inner: LiveState, fail_on: usize) -> Self {
        let (objects, links) = (inner.objects(), inner.links());
        Faulty {
            inner,
            fail_on,
            reads: Cell::new(0),
            written: Cell::new(false),
            objects,
            links,
        }
    }

    fn read(&self) {
        let count = self.reads.get() + 1;
        self.reads.set(count);
        if count == self.fail_on {
            panic!("the store lost its head on read {count}");
        }
    }

    /// A failed call must leave the caller holding the graph it handed over, not a partial one.
    fn is_untouched(&self) -> bool {
        !self.written.get()
            && self.inner.objects() == self.objects
            && self.inner.links() == self.links
    }
}

impl Host for Faulty {
    fn field(&self, focus: Focus, field: SymbolId) -> Option<Value> {
        self.read();
        self.inner.field(focus, field)
    }

    fn exists(&self, obj: ObjId) -> bool {
        self.inner.exists(obj)
    }

    fn members(&self, unit: SymbolId) -> Vec<ObjId> {
        self.inner.members(unit)
    }

    fn reach(&self, from: Option<ObjId>, relation: SymbolId) -> Vec<ObjId> {
        self.inner.reach(from, relation)
    }

    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)> {
        self.inner.edges(relation)
    }

    fn create(&mut self, unit: SymbolId) -> ObjId {
        self.written.set(true);
        self.inner.create(unit)
    }

    fn write(&mut self, obj: ObjId, field: SymbolId, value: Value) {
        self.written.set(true);
        self.inner.write(obj, field, value);
    }

    fn write_edge(
        &mut self,
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
        field: SymbolId,
        value: Value,
    ) {
        self.written.set(true);
        self.inner.write_edge(relation, from, to, field, value);
    }

    fn erase(&mut self, obj: ObjId) {
        self.written.set(true);
        self.inner.erase(obj);
    }

    fn connect(&mut self, relation: SymbolId, from: ObjId, to: ObjId) {
        self.written.set(true);
        self.inner.connect(relation, from, to);
    }

    fn disconnect(&mut self, relation: SymbolId, from: ObjId, to: ObjId) {
        self.written.set(true);
        self.inner.disconnect(relation, from, to);
    }
}

// --------------------------------------------------------------------------- the runtime's diagnostic band

/// Every code the execution band reserves, fired by one call.
///
/// [`code::ALL`] says which codes exist; only a call says the engine *produces* them. A reserved code that
/// nothing reports is a promise about a failure nobody has met, and it is usually wrong about at least one
/// of the instruction, the location or the wording. The audit is a bijection: a scenario that reports the
/// code it was written for, no reserved code without a scenario, and no scenario reporting a code outside
/// the band.
#[test]
fn every_reserved_runtime_code_fires_from_a_call() {
    let mut fired: Vec<(&'static str, Trap)> = Vec::new();

    // UAR000: an image built against another definition, which only the load can notice.
    let mut stale = artifact();
    stale.image.version.patch += 1;
    fired.push((
        code::EXEC_STALE_IMAGE,
        match Runtime::new(stale) {
            Ok(_) => panic!("the image stopped disagreeing with its definition"),
            Err(trap) => trap,
        },
    ));

    let mut shop = Shop::open(Engine::Interpreter);

    // UAR012: the plan's own gate, met by a caller whose capability does not cover the operation.
    fired.push((
        code::EXEC_CAPABILITY_DENIED,
        shop.call(
            "add_stock",
            &[("sku", Value::text("MUG-1")), ("quantity", Value::Int(5))],
            "shopper",
        )
        .expect_err("a shopper cannot restock"),
    ));
    // UAR010 and UAR011: the two ways an argument can be wrong, refused before any state is read.
    fired.push((
        code::EXEC_ARGUMENT_MISSING,
        shop.call("add_stock", &[("sku", Value::text("MUG-1"))], "clerk")
            .expect_err("quantity is required"),
    ));
    fired.push((
        code::EXEC_ARGUMENT_TYPE,
        shop.call(
            "add_stock",
            &[
                ("sku", Value::text("MUG-1")),
                ("quantity", Value::text("many")),
            ],
            "clerk",
        )
        .expect_err("text is not a quantity"),
    ));
    // UAR013: the caller's own claim, false.
    fired.push((
        code::EXEC_GUARD_FAILED,
        shop.call("retire_product", &[("sku", Value::text(""))], "owner")
            .expect_err("an empty sku retires nothing"),
    ));
    // UAR018: not the caller's fault this time — the state cannot meet the application's rule.
    let overdrawn = shop.field("product.reserved");
    shop.state.write(shop.rows.mug, overdrawn, Value::Int(12));
    fired.push((
        code::EXEC_CONSTRAINT_VIOLATION,
        shop.call(
            "add_stock",
            &[("sku", Value::text("MUG-1")), ("quantity", Value::Int(1))],
            "clerk",
        )
        .expect_err("eleven cannot cover twelve"),
    ));

    // UAR017: a write outside the footprint, which is what the footprint exists to catch.
    let price = shop.field("product.price");
    fired.push((
        code::EXEC_EFFECT_DENIED,
        shop.execute(
            &[
                instr(Op::Constant(Value::decimal(999, 2))),
                instr(Op::Store(price)),
            ],
            Focus::Instance(shop.rows.mug),
            &[],
        )
        .expect_err("nothing declared a write"),
    ));
    // UAR016: the live graph cannot answer, because the field belongs to another unit than the focus.
    let display = shop.field("customer.display");
    fired.push((
        code::EXEC_STATE_REFUSED,
        shop.execute(
            &[instr(Op::Load(display))],
            Focus::Instance(shop.rows.mug),
            &[],
        )
        .expect_err("a product holds no display name"),
    ));
    // UAR014: an operator met a shape it cannot take, and UAR015: arithmetic with no answer. Neither
    // reaches a compiled plan — the checker refuses both — so both are met the way a defective artifact
    // or a later host would deliver them: as an instruction sequence.
    fired.push((
        code::EXEC_TYPE_MISMATCH,
        shop.execute(
            &[
                instr(Op::Constant(Value::text("twelve"))),
                instr(Op::Negate),
            ],
            Focus::Whole,
            &[],
        )
        .expect_err("text has no sign"),
    ));
    fired.push((
        code::EXEC_ARITHMETIC,
        shop.execute(
            &[
                instr(Op::Constant(Value::Int(1))),
                instr(Op::Constant(Value::Int(0))),
                instr(Op::Binary(BinOp::Mod)),
            ],
            Focus::Whole,
            &[],
        )
        .expect_err("nothing to take a remainder by"),
    ));

    // UAR001 to UAR003: the three budgets, each stopping the work it bounds.
    for (reserved_code, limits) in [
        (
            code::EXEC_LIMIT_STEPS,
            Limits {
                max_steps: 2,
                ..Limits::DEFAULT
            },
        ),
        (
            code::EXEC_LIMIT_DEPTH,
            Limits {
                max_depth: 0,
                ..Limits::DEFAULT
            },
        ),
        (
            code::EXEC_LIMIT_ROWS,
            Limits {
                max_rows: 1,
                ..Limits::DEFAULT
            },
        ),
    ] {
        let mut bounded = Shop::bounded(Engine::Bytecode, limits);
        fired.push((
            reserved_code,
            bounded
                .call("list_products", &[], "shopper")
                .expect_err("a budget that cannot be paid must stop the call"),
        ));
    }

    // UAR020: the last guard. A host that panics fails one call rather than the process.
    let rt = Runtime::new(artifact()).expect("shop's artifact loads");
    let (state, _) = seed(&rt);
    let mut store = Faulty::new(state, 6);
    let caller = Caller::holding(vec![rt.capability("shopper").expect("shopper is declared")]);
    fired.push((
        code::EXEC_PANIC,
        rt.invoke(
            &mut store,
            &caller,
            &plan_request(&rt, "list_products", &[]),
        )
        .expect_err("a panic inside the runtime is not an answer"),
    ));

    for (expected, trap) in &fired {
        assert_eq!(
            trap.kind.code(),
            *expected,
            "the scenario written for {expected} reported {} at {}",
            trap.kind.code(),
            trap.op
        );
    }
    // The band is the one `code.rs` documents: `EXECUTION` is every code the two dispatch machines may
    // report, listed rather than prefix-filtered because the memory engine shares the `UAR0xx` band.
    let band: Vec<&'static str> = code::EXECUTION.to_vec();
    let untriggered: Vec<&'static str> = band
        .iter()
        .copied()
        .filter(|code| !fired.iter().any(|(fired, _)| fired == code))
        .collect();
    assert!(
        untriggered.is_empty(),
        "reserved runtime codes no call ever reports: {untriggered:?}"
    );
    let foreign: Vec<&'static str> = fired
        .iter()
        .map(|(_, trap)| trap.kind.code())
        .filter(|code| !band.contains(code))
        .collect();
    assert!(
        foreign.is_empty(),
        "a call reported a code from outside the runtime band: {foreign:?}"
    );
    assert_eq!(
        fired.len(),
        band.len(),
        "one scenario per reserved code, and a scenario that fires two codes is two scenarios"
    );

    // Two of `Kind`'s members report outside this band, and that is the one thing milestone 6 changed about it:
    // a schedule problem is the dependency engine's decision reached at an instruction, so it arrives as a trap
    // under a `UAR06x` code rather than as a sixth execution code. `tests/dependency.rs` is what fires both from
    // a real call; what is provable here is that they are the only two, and that neither is a caller's fault.
    for kind in [Kind::Impact, Kind::OrderDisagrees] {
        let reported = kind.code();
        assert!(
            !band.contains(&reported),
            "{kind:?} reports {reported}, which is not an execution code"
        );
        assert!(
            code::DEPENDENCY.contains(&reported),
            "{kind:?} reports {reported}, which the dependency band does not claim"
        );
        assert!(
            code::is_runtime(reported),
            "{reported} is a runtime finding, not a definition an author wrote wrong"
        );
        assert!(
            !kind.is_caller_fault(),
            "{kind:?}: the caller asked for what its plan promised; the schedule is this build's own reasoning"
        );
    }
    // In the other direction, the two bands cannot both describe one failure: no reserved code is shared, which
    // is what lets a reader of `UAR015` stop looking at dependency and a reader of `UAR060` stop looking at
    // instruction budgets.
    let shared: Vec<&'static str> = code::DEPENDENCY
        .iter()
        .copied()
        .filter(|code| band.contains(code))
        .collect();
    assert!(
        shared.is_empty(),
        "the execution and dependency bands both claim: {shared:?}"
    );
}

// ---- the five instructions a body is made of ----
//
// These sequences were written while `plan.rs` could not emit a body, and they stay because they prove the
// instructions directly: a compiled plan can only show what one definition happened to state, whereas a
// hand-built one can put a branch next to a slot with nothing else in the program. The section after this one
// is the compiled counterpart, over `tests/fixtures/restock.uar`.
//
// What a hand-built sequence cannot do is slip past the structure check: `invoke` compiles the instructions for
// *either* engine — it needs the word count to compare against the sequence — so a branch whose arms do not
// meet in the same state is refused before its first instruction runs, on the interpreter as much as on the
// VM. That is the arrangement the tests below are written against: the refusals are the compile pass's, and
// the machines' own guard is [`flow::bounded`](uar::execution::flow::bounded), tested where it lives.

#[test]
fn a_branch_retires_the_same_number_of_words_whichever_arm_it_takes() {
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let row = fingerprint("shop.local.row");
        // `if ready then set row to "then" else set row to "else" end; read row`
        let body = |ready: bool| {
            vec![
                instr(Op::Constant(Value::Bool(ready))),
                instr(Op::Branch {
                    to_else: 4,
                    to_end: 6,
                }),
                instr(Op::Constant(Value::text("then"))),
                instr(Op::Bind(row)),
                instr(Op::Constant(Value::text("else"))),
                instr(Op::Bind(row)),
                instr(Op::Local(row)),
            ]
        };
        for (ready, answered) in [(true, "then"), (false, "else")] {
            let ran = shop
                .execute(&body(ready), Focus::Whole, &[])
                .expect("a body that only names a slot");
            assert_eq!(
                ran.value,
                Some(Value::text(answered)),
                "the arm the condition chose is the arm that ran"
            );
            assert_eq!(
                ran.steps, 5,
                "one condition, one branch, one value, one name, one read — the skipped arm costs nothing"
            );
        }
    }
}

#[test]
fn a_slot_named_inside_an_arm_holds_the_same_set_after_the_join() {
    // The shape is the point: a body finds a row set in one arm and reads it back outside the branch, and a
    // `LOG.BIND` that flattened its slot to "a value" would leave `MEM.COLUMN` with nothing to project.
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let product = shop.symbol("shop.unit.product");
        let customer = shop.symbol("shop.unit.customer");
        let row = fingerprint("shop.local.row");
        for (ready, field, names) in [
            (true, "product.sku", ["MUG-1", "CUP-2"]),
            (false, "customer.display", ["Ann", "Bo"]),
        ] {
            let field = shop.field(field);
            let ran = shop
                .execute(
                    &[
                        instr(Op::Constant(Value::Bool(ready))),
                        instr(Op::Branch {
                            to_else: 4,
                            to_end: 6,
                        }),
                        instr(Op::Scan(product)),
                        instr(Op::Bind(row)),
                        instr(Op::Scan(customer)),
                        instr(Op::Bind(row)),
                        instr(Op::Local(row)),
                        instr(Op::Column(field)),
                    ],
                    Focus::Whole,
                    &[],
                )
                .expect("both arms bind the same name to a set, so the join is sound");
            let (column, values) = ran
                .columns
                .first()
                .expect("the plan projected one declared output");
            assert_eq!(*column, field);
            assert_eq!(
                values.len(),
                names.len(),
                "the set the taken arm bound is the set the column was taken across"
            );
            for name in names {
                assert!(
                    values.contains(&Value::text(name)),
                    "'{name}' is in the {} the taken arm scanned, and the column must hold it",
                    if ready { "products" } else { "customers" }
                );
            }
            assert_eq!(
                ran.value, None,
                "a column is not a value, and neither machine invents one"
            );
        }
    }
}

#[test]
fn standing_moves_the_row_a_write_lands_on() {
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let product = shop.symbol("shop.unit.product");
        let stock = shop.field("product.stock");
        // Which row the state's own order puts first, established without standing anywhere.
        let first = shop
            .execute(
                &[
                    instr(Op::Scan(product)),
                    instr(Op::Constant(Value::Int(1))),
                    instr(Op::At),
                ],
                Focus::Whole,
                &[],
            )
            .expect("shop seeds two products")
            .value
            .expect("indexing a row set answers the instance it reached");
        let obj = match first {
            Value::Ref(obj) => obj,
            other => panic!("a scan's row is a reference, met {other:?}"),
        };
        // The call stands on the whole unit, so the write below can only reach a row because a `MEM.STAND`
        // named one — which is what a body finding a row and updating it has to be able to do.
        shop.execute(
            &[
                instr(Op::Constant(first.clone())),
                instr(Op::Stand(product)),
                instr(Op::Constant(Value::Int(42))),
                instr(Op::Store(stock)),
            ],
            Focus::Whole,
            &[Effect::Unit(product)],
        )
        .expect("a found row may be written to");
        assert_eq!(shop.holds(obj, "product.stock"), Some(Value::Int(42)));
        let other = if obj == shop.rows.mug {
            shop.rows.cup
        } else {
            shop.rows.mug
        };
        assert_eq!(
            shop.holds(other, "product.stock"),
            Some(Value::Int(if other == shop.rows.mug { 10 } else { 0 })),
            "standing moved the row it named, and no other"
        );
    }
}

#[test]
fn standing_refuses_a_stranger_and_a_row_that_is_gone() {
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let product = shop.symbol("shop.unit.product");
        // A customer is not a product: the unit the plan carried and the unit the reference holds disagree.
        let trap = shop
            .execute(
                &[
                    instr(Op::Constant(Value::Ref(shop.rows.ann))),
                    instr(Op::Stand(product)),
                ],
                Focus::Whole,
                &[Effect::Unit(product)],
            )
            .expect_err("a plan cannot write a customer onto a product");
        assert_eq!(trap.kind, Kind::StaleImage);
        assert_eq!(trap.op, "MEM.STAND");
        assert!(trap.detail.contains("which is one of"), "{trap}");

        // A row this call created and then deleted: standing on it would be a write conjuring it back, so the
        // engine refuses — and the refusal takes the create with it.
        let row = fingerprint("shop.local.row");
        let objects = shop.state.objects();
        let trap = shop
            .execute(
                &[
                    instr(Op::Create(product)),
                    instr(Op::Bind(row)),
                    instr(Op::Local(row)),
                    instr(Op::Drop(product)),
                    instr(Op::Local(row)),
                    instr(Op::Stand(product)),
                ],
                Focus::Whole,
                &[Effect::Unit(product)],
            )
            .expect_err("an erased instance is not a row to write to");
        assert_eq!(trap.kind, Kind::StateRefused);
        assert_eq!(trap.op, "MEM.STAND");
        assert!(trap.detail.contains("does not exist"), "{trap}");
        assert_eq!(
            shop.state.objects(),
            objects,
            "the call's own create was rolled back"
        );
    }
}

#[test]
fn an_authors_refusal_ends_the_call_with_their_own_words() {
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let product = shop.symbol("shop.unit.product");
        let objects = shop.state.objects();
        let trap = shop
            .execute(
                &[
                    instr(Op::Create(product)),
                    instr(Op::Refuse(Value::text("a sku may not be reused"))),
                ],
                Focus::Whole,
                &[Effect::Unit(product)],
            )
            .expect_err("the body refused the call");
        assert_eq!(trap.kind, Kind::GuardFailed);
        assert_eq!(trap.kind.code(), code::EXEC_GUARD_FAILED);
        assert_eq!(trap.op, "LOG.REFUSE");
        assert_eq!(
            trap.detail, "a sku may not be reused",
            "the reason is what the author wrote, not the engine's paraphrase of it"
        );
        assert_eq!(
            shop.state.objects(),
            objects,
            "the work before a refusal is undone like the work after one"
        );
    }
}

#[test]
fn a_branch_that_is_not_two_arms_is_refused_before_anything_runs() {
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut shop = Shop::open(engine);
        let product = shop.symbol("shop.unit.product");
        let stock = shop.field("product.stock");
        let before = shop.holds(shop.rows.mug, "product.stock");
        for (to_else, to_end, fault) in [
            (
                0,
                0,
                "a target behind the branch is a loop, which no body can state",
            ),
            (6, 4, "the join cannot precede the arm it ends"),
            (9, 9, "no instruction 9 exists in a five-word program"),
        ] {
            let trap = shop
                .execute(
                    &[
                        instr(Op::Constant(Value::Bool(true))),
                        instr(Op::Branch { to_else, to_end }),
                        instr(Op::Constant(Value::Int(1))),
                        instr(Op::Store(stock)),
                        instr(Op::Commit),
                    ],
                    Focus::Instance(shop.rows.mug),
                    &[Effect::Unit(product)],
                )
                .expect_err(fault);
            assert_eq!(trap.kind, Kind::StaleImage, "{fault}");
            assert_eq!(trap.op, "LOG.BRANCH");
            assert_eq!(
                shop.holds(shop.rows.mug, "product.stock"),
                before,
                "a program refused for its shape wrote nothing"
            );
        }
        // The other fault a body could be compiled with: an arm that leaves a value nothing can address
        // after the join, because the other arm was never handed a register for it.
        let held = vec![
            instr(Op::Constant(Value::Bool(true))),
            instr(Op::Branch {
                to_else: 3,
                to_end: 4,
            }),
            instr(Op::Constant(Value::Int(1))),
            instr(Op::Commit),
        ];
        let trap = shop
            .execute(
                &held,
                Focus::Instance(shop.rows.mug),
                &[Effect::Unit(product)],
            )
            .expect_err("the then arm ends holding a value");
        assert_eq!(trap.op, "LOG.BRANCH");
        assert!(trap.detail.contains("LOG.BIND"), "{}", trap.detail);
    }
}

// ---- a compiled body, run ----
//
// `tests/fixtures/restock.uar` is the definition `tests/image.rs` reads an instruction order out of; what only a
// run can show is that the order *means* the statements — that the row
// `MEM.FIND` named is the row `MEM.STORE` wrote, that both arms of an `if` leave the state their own statements
// say, and that a refusal stops the call before the statements after it.
//
// One property needs no test of its own, and it is worth saying which: `Runtime::new` compiles every plan, so a
// fixture that loads is a body whose branch arms met at the join. `Restock::open` is what asserts it, loudly,
// for every test below.

/// The body-bearing fixture, compiled.
fn restock() -> uar::Artifact {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/restock.uar");
    let source = std::fs::read_to_string(path).expect("the restock fixture ships with the crate");
    let (artifact, diagnostics) = uar::build_verbose(&source);
    assert!(
        !diagnostics.has_errors(),
        "restock must build: {:?}",
        diagnostics.items()
    );
    artifact.expect("an accepted definition produces an artifact")
}

/// The bins the fixture mints.
struct Bins {
    bolt: ObjId,
    washer: ObjId,
}

/// A loaded application whose commands have bodies, and the state they run against.
struct Restock {
    rt: Runtime,
    state: LiveState,
    bins: Bins,
}

impl Restock {
    fn open(engine: Engine) -> Self {
        let rt = Runtime::new(restock())
            .expect("restock's artifact loads, which is its bodies' branch structure compiling")
            .configure(engine, Limits::DEFAULT);
        let part = rt.unit("part").expect("restock declares a part unit");
        let mut state = LiveState::new();
        let bolt = state.create(part);
        let washer = state.create(part);
        put(&rt, &mut state, bolt, "part.sku", Value::text("BOLT-1"));
        put(&rt, &mut state, bolt, "part.count", Value::Int(10));
        put(&rt, &mut state, bolt, "part.note", Value::text("heavy"));
        put(&rt, &mut state, washer, "part.sku", Value::text("WASHER-2"));
        put(&rt, &mut state, washer, "part.count", Value::Int(4));
        // `washer` is seeded with no note on purpose: an absent optional field is the case both `unset` and a
        // `find` rule have to answer without failing the call.
        Restock {
            rt,
            state,
            bins: Bins { bolt, washer },
        }
    }

    /// Run one bodied plan by name, holding one capability.
    fn call(
        &mut self,
        operation: &str,
        args: &[(&str, Value)],
        capability: &str,
    ) -> Result<Outcome, Trap> {
        let caller = Caller::holding(vec![
            self.rt
                .capability(capability)
                .unwrap_or_else(|| panic!("'{capability}' is not a capability")),
        ]);
        self.rt.run(operation, args, &mut self.state, &caller)
    }

    fn holds(&self, obj: ObjId, path: &str) -> Option<Value> {
        let field = self
            .rt
            .field(path)
            .unwrap_or_else(|| panic!("'{path}' is not a field in restock.uar"));
        self.state.field(Focus::Instance(obj), field)
    }
}

/// Both machines, over two identically seeded states, one bodied call each: [`agree`]'s counterpart for a
/// definition that states bodies.
fn restock_agree<F>(build: F) -> (Outcome, Outcome)
where
    F: Fn(&mut Restock) -> Result<Outcome, Trap>,
{
    let mut first = Restock::open(Engine::Interpreter);
    let mut second = Restock::open(Engine::Bytecode);
    let left = build(&mut first).expect("the interpreter's answer");
    let right = build(&mut second).expect("the VM's answer");
    assert_eq!(
        left.steps, right.steps,
        "one instruction per word, and per stack operation"
    );
    (left, right)
}

#[test]
fn a_compiled_body_writes_the_row_it_found_and_answers_its_return() {
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut app = Restock::open(engine);
        let outcome = app
            .call(
                "top_up",
                &[("sku", Value::text("BOLT-1")), ("quantity", Value::Int(5))],
                "clerk",
            )
            .expect("the body finds the bin, adds to it and returns it");
        // The receipt is the statement's rather than the plan's: `return row.count` binds the *declared
        // output*, and that name is what puts one row on the report. One entry, because a plan with a body does
        // not also project the set it read.
        let given = app
            .rt
            .symbol("restock.field.top_up.out0.count")
            .expect("an output is interned with the operation");
        assert_eq!(outcome.columns, vec![(given, vec![Value::Int(15)])]);
        assert_eq!(
            outcome.value, None,
            "columns answer a bodied command, so no scalar is invented for it"
        );
        assert_eq!(
            app.holds(app.bins.bolt, "part.count"),
            Some(Value::Int(10 + 5))
        );
        assert_eq!(
            app.holds(app.bins.washer, "part.count"),
            Some(Value::Int(4)),
            "`MEM.STAND` named one row, and the write landed on it and nowhere else"
        );
    }
}

#[test]
fn a_bodied_plan_answers_the_same_on_both_machines() {
    // One case per way the fixture's bodies can end: a straight write, and each arm of the branch.
    for (operation, sku, quantity) in [
        ("top_up", "BOLT-1", 10),
        ("take_out", "BOLT-1", 10),
        ("take_out", "WASHER-2", 1),
    ] {
        let (left, right) = restock_agree(|app| {
            app.call(
                operation,
                &[
                    ("sku", Value::text(sku)),
                    ("quantity", Value::Int(quantity)),
                ],
                "clerk",
            )
        });
        assert_eq!(
            left, right,
            "{operation} of {quantity} from {sku} must not depend on which machine ran it"
        );
        assert_eq!(
            left.columns.len(),
            1,
            "the body returned exactly its one declared output"
        );
    }
}

#[test]
fn each_arm_of_a_compiled_branch_leaves_the_state_its_own_statements_say() {
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut app = Restock::open(engine);
        // Drawing the whole bin takes the `then` arm: the count goes to zero and the note is retired.
        app.call(
            "take_out",
            &[("sku", Value::text("BOLT-1")), ("quantity", Value::Int(10))],
            "clerk",
        )
        .expect("drawing exactly what the bin holds takes the then arm");
        assert_eq!(app.holds(app.bins.bolt, "part.count"), Some(Value::Int(0)));
        assert_eq!(
            app.holds(app.bins.bolt, "part.note"),
            Some(Value::Missing),
            "`unset` stores nothing, which is what stops the cell holding 'heavy'"
        );
        // Drawing part of the other bin takes the `else` arm, which writes two fields instead of one.
        let remainder = app
            .call(
                "take_out",
                &[
                    ("sku", Value::text("WASHER-2")),
                    ("quantity", Value::Int(1)),
                ],
                "clerk",
            )
            .expect("drawing less than the bin holds takes the else arm");
        assert_eq!(remainder.columns[0].1, vec![Value::Int(3)]);
        assert_eq!(
            app.holds(app.bins.washer, "part.count"),
            Some(Value::Int(3))
        );
        assert_eq!(
            app.holds(app.bins.washer, "part.note"),
            Some(Value::text("partly drawn")),
            "the arm that ran is the arm whose statements reached the state"
        );
    }
}

#[test]
fn a_compiled_refusal_stops_the_call_before_the_statements_after_it() {
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut app = Restock::open(engine);
        let before = app.state.objects();
        let trap = app
            .call(
                "take_out",
                &[
                    ("sku", Value::text("WASHER-2")),
                    ("quantity", Value::Int(9)),
                ],
                "clerk",
            )
            .expect_err("the bin holds four, and the body says so");
        assert_eq!(trap.kind, Kind::GuardFailed);
        assert_eq!(trap.op, "LOG.REFUSE");
        assert_eq!(
            trap.detail, "the bin does not hold that many",
            "the reason is what the author wrote, not the engine's paraphrase of it"
        );
        assert_eq!(
            app.holds(app.bins.washer, "part.count"),
            Some(Value::Int(4)),
            "the `if` after the refusal never ran"
        );
        assert_eq!(app.state.objects(), before, "a refused call mints nothing");
    }
}

#[test]
fn a_compiled_find_refuses_the_row_it_cannot_name_rather_than_guessing_one() {
    for engine in [Engine::Interpreter, Engine::Bytecode] {
        let mut app = Restock::open(engine);
        let trap = app
            .call(
                "top_up",
                &[
                    ("sku", Value::text("NO-SUCH-PART")),
                    ("quantity", Value::Int(1)),
                ],
                "clerk",
            )
            .expect_err("no bin is labelled that");
        assert_eq!(trap.kind, Kind::StateRefused);
        assert_eq!(trap.op, "MEM.FIND");
        assert!(
            trap.detail.contains("none of the 2 instances searched"),
            "{trap}"
        );
        assert_eq!(
            app.holds(app.bins.bolt, "part.count"),
            Some(Value::Int(10)),
            "a body that cannot name its row writes no row"
        );
    }
}
