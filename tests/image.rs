//! Milestone 2 integration: the execution image a runtime would load.
//!
//! `examples/shop.uar` is the subject again, for the same reason as `tests/dependency.rs`: a plan built
//! from a flat model proves the shape of the artifact but not its usefulness. Here the question each test
//! asks is the one a reviewer of a compiled application would ask — *does this say what will happen, in
//! the order it has to happen?*
//!
//! The properties that matter are the ones a compiler cannot fake with a plausible-looking dump:
//!
//! * **the frame order is the safe order** — authority before state, arguments before the guard that
//!   reads them, recomputation before the rules that read derived values;
//! * **the instructions were selected, not resolved** — the operand of every fetch is the identity the
//!   type checker proved, so nothing is left to decide while a user is waiting;
//! * **nothing was invented** — every mutation instruction in a plan answers one statement of the body, and a
//!   plan for an operation with no body emits none at all; `tests/fixtures/restock.uar` is the subject that
//!   proves a body's instructions are the ones its statements state, in its own order;
//! * **what was decided twice was decided once** — a literal pair the definition already answered is folded,
//!   and folding it removes operands without moving the instructions around them; `tests/fixtures/fold.uar` is
//!   the subject the pass runs over, both ways.

use uar::compiler::image::{Entry, ExecutionImage, Family, Instr, MAX_STEPS, Op, Options, Plan};
use uar::definition::expression::{BinOp, Func};
use uar::definition::ir::{ApplicationIr, Mode};
use uar::definition::statement::{Step, Stmt};
use uar::identity::SymbolId;
use uar::value::Value;

fn shop() -> (ApplicationIr, ExecutionImage) {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/shop.uar");
    let source = std::fs::read_to_string(path).expect("the shop example ships with the crate");
    let outcome = uar::pipeline(&source);
    assert!(
        !outcome.diagnostics.has_errors(),
        "shop must compile: {:?}",
        outcome.diagnostics.items()
    );
    let artifact = outcome
        .artifact
        .expect("an accepted definition produces an artifact");
    (artifact.ir, artifact.image)
}

fn symbol(ir: &ApplicationIr, path: &str) -> SymbolId {
    ir.symbols
        .lookup(path)
        .unwrap_or_else(|| panic!("'{path}' is not a concept in the definition"))
}

fn ops(code: &[Instr]) -> Vec<Op> {
    code.iter().map(|instr| instr.op.clone()).collect()
}

fn plan<'a>(ir: &ApplicationIr, image: &'a ExecutionImage, name: &str) -> &'a Plan {
    planned(ir, image, &format!("shop.op.{name}"))
}

/// One plan by the canonical path of the operation it belongs to, because the fixture named below is not
/// shop and its symbols carry its own application name.
fn planned<'a>(ir: &ApplicationIr, image: &'a ExecutionImage, path: &str) -> &'a Plan {
    let id = symbol(ir, path);
    image
        .plan(id)
        .unwrap_or_else(|| panic!("'{path}' has no plan"))
}

/// The milestone 8 subject: the bodies whose instruction order is asserted instruction for instruction, plus one
/// command that states none and therefore emits no mutation.
fn restock() -> (ApplicationIr, ExecutionImage) {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/restock.uar");
    let source = std::fs::read_to_string(path).expect("the restock fixture ships with the crate");
    let outcome = uar::pipeline(&source);
    assert!(
        !outcome.diagnostics.has_errors(),
        "restock must compile: {:?}",
        outcome.diagnostics.items()
    );
    let artifact = outcome
        .artifact
        .expect("an accepted definition produces an artifact");
    (artifact.ir, artifact.image)
}

fn entry<'a>(ir: &ApplicationIr, image: &'a ExecutionImage, path: &str) -> &'a Entry {
    let observer = uar::dependency::Observer::Derived(symbol(ir, path));
    image
        .entry(observer)
        .unwrap_or_else(|| panic!("'{path}' has no compiled entry"))
}

#[test]
fn an_image_is_a_set_of_entries_and_plans_over_the_same_graph() {
    let (ir, image) = shop();
    assert_eq!(image.app, ir.app.id);
    assert_eq!(image.version.to_string(), "0.1.0");
    // Four derived fields, five constraints, five bindings — every declaration that recomputes, compiled
    // once and shared by all six plans. `available` is not re-emitted per operation that touches a product.
    assert_eq!(image.entries.len(), 14);
    assert_eq!(image.plans.len(), ir.operations.len());
    assert_eq!(
        image.steps(),
        image.plans.iter().map(|p| p.steps()).sum::<usize>()
            + image.entries.iter().map(|e| e.code.len()).sum::<usize>()
    );
    let observers: Vec<_> = image.entries.iter().map(|entry| entry.observer).collect();
    assert_eq!(
        observers,
        image.graph.order().to_vec(),
        "the entries are in recompute order"
    );
    // Nothing in the artifact is beyond a person's ability to read, which is the whole argument for a
    // limit: a plan nobody can audit is a plan nobody can trust during an incident.
    assert!(
        image.plans.iter().all(|plan| plan.steps() <= MAX_STEPS)
            && image
                .entries
                .iter()
                .all(|entry| entry.code.len() <= MAX_STEPS),
        "every compiled unit is within the instruction budget"
    );
}

#[test]
fn a_derivation_becomes_the_expression_it_declares_and_nothing_else() {
    let (ir, image) = shop();
    // `stock - reserved`: two scalar reads off the instance the derivation stands on, then the operator.
    assert_eq!(
        ops(&entry(&ir, &image, "shop.prop.product.available").code),
        vec![
            Op::Load(symbol(&ir, "shop.prop.product.stock")),
            Op::Load(symbol(&ir, "shop.prop.product.reserved")),
            Op::Binary(BinOp::Sub),
        ]
    );
    // `sum(bought.total)`: the traversal comes first because the column is taken across the set it
    // produces. The instruction order *is* the dataflow, which is the only reason nothing about a path
    // has to be worked out again at run time.
    assert_eq!(
        ops(&entry(&ir, &image, "shop.prop.customer.spent").code),
        vec![
            Op::Follow(symbol(&ir, "shop.rel.bought")),
            Op::Scan(symbol(&ir, "shop.unit.purchase")),
            Op::Column(symbol(&ir, "shop.prop.purchase.total")),
            Op::Apply {
                func: Func::Sum,
                args: 1,
            },
        ]
    );
    // A rule over an edge attribute reads the edge, not either end.
    let rank = symbol(&ir, "shop.attr.wishlist.added_rank");
    let observer = uar::dependency::Observer::Constraint(symbol(
        &ir,
        "shop.constraint.wish_rank_is_within_ten",
    ));
    let rule = image.entry(observer).expect("the rule is compiled");
    assert_eq!(
        ops(&rule.code),
        vec![
            Op::Edge(rank),
            Op::Constant(Value::Int(10)),
            Op::Binary(BinOp::Le)
        ]
    );
}

#[test]
fn a_plan_gates_authority_before_it_names_any_state() {
    let (ir, image) = shop();
    for plan in &image.plans {
        let code = ops(&plan.code);
        // A plan that cannot say which call it belongs to cannot be loaded in any order, so identity
        // comes first and comes always.
        assert!(matches!(code.first(), Some(Op::Pin(_))), "{code:?}");
        let gate = code
            .iter()
            .position(|op| matches!(op, Op::Check(_)))
            .expect("every shop operation declares a capability");
        let first_state = code
            .iter()
            .position(|op| matches!(op.family(), Family::Memory | Family::Graph))
            .expect("every shop operation reads something");
        assert!(
            gate < first_state,
            "'{}' touches state at {first_state} but only checks authority at {gate}",
            ir.symbol_path(plan.operation)
        );
        // Arguments are bound, demanded and type-asserted before the guard can read them.
        if let Some(guard) = code.iter().position(|op| *op == Op::Guard) {
            let args = code
                .iter()
                .position(|op| matches!(op, Op::Argument(_)))
                .expect("a guarded precondition reads its arguments");
            assert!(
                args < guard,
                "'{}' guards before binding an argument",
                ir.symbol_path(plan.operation)
            );
        }
    }
}

#[test]
fn only_a_command_opens_and_closes_a_transaction() {
    let (ir, image) = shop();
    for plan in &image.plans {
        let code = ops(&plan.code);
        let command = ir.operation(plan.operation).unwrap().mode == Mode::Command;
        // A query never enters the transaction engine, so it must not carry a frame the runtime would
        // have to unwind; and a command that never commits is a call that silently did nothing.
        assert_eq!(
            code.contains(&Op::Begin),
            command,
            "'{}' opens a transaction it may not need",
            ir.symbol_path(plan.operation)
        );
        assert_eq!(
            code.contains(&Op::Commit),
            command,
            "'{}' does not end the way its mode promises",
            ir.symbol_path(plan.operation)
        );
        if command {
            assert_eq!(code.last(), Some(&Op::Commit));
        } else {
            // A query's whole contract is its reads and its columns: nothing to recompute, because
            // nothing it does can make a derived value stale.
            assert!(plan.impact.is_empty(), "{:?}", plan.impact);
            assert!(
                !code.iter().any(|op| matches!(
                    op,
                    Op::Recompute(_) | Op::Verify(_) | Op::Render(_) | Op::Guard
                )),
                "a read-only plan has no effect to follow up",
            );
        }
    }
}

#[test]
fn a_precondition_is_compiled_but_never_ordered() {
    let (ir, image) = shop();
    let add_stock = plan(&ir, &image, "add_stock");
    let quantity = symbol(&ir, "shop.field.add_stock.in1.quantity");
    // The guard is real code, selected from the access the checker recorded under the operation's guard
    // reader — and the four instructions arrive in the order the values become available.
    let code = ops(&add_stock.code);
    assert!(
        code.windows(4).any(|window| matches!(
            window,
            [Op::Argument(a), Op::Constant(Value::Int(1)), Op::Binary(BinOp::Ge), Op::Guard] if *a == quantity
        )),
        "{code:?}"
    );
    // And it earns no graph edge. A precondition is re-evaluated inside the call that supplied the
    // values, so it cannot be stale; giving it an edge would claim it can be, and would make a supplied
    // argument look like a piece of authoritative state somebody else might change.
    assert!(
        !image
            .graph
            .sources()
            .iter()
            .any(|source| source.symbol() == quantity),
        "an operation argument is not a source of change"
    );
}

#[test]
fn a_query_plan_reads_what_was_granted_and_projects_the_declared_columns() {
    let (ir, image) = shop();
    let list = plan(&ir, &image, "list_products");
    assert_eq!(
        ops(&list.code),
        vec![
            Op::Pin(symbol(&ir, "shop.op.list_products")),
            Op::Check(symbol(&ir, "shop.cap.shopper")),
            Op::Scan(symbol(&ir, "shop.unit.product")),
            Op::Column(symbol(&ir, "shop.prop.product.sku")),
            Op::Column(symbol(&ir, "shop.prop.product.name")),
            Op::Column(symbol(&ir, "shop.prop.product.price")),
            Op::Column(symbol(&ir, "shop.prop.product.available")),
        ],
        "each output names the one property of the granted unit that carries that label"
    );
}

#[test]
fn an_ambiguous_output_is_left_to_the_body_rather_than_guessed() {
    let (ir, image) = shop();
    // `record_purchase` returns `total`, and both `purchase` and `line` declare one. The declaration does
    // not say which table the receipt's figure came from, and a compiler that picked one would put a
    // number from the wrong side of the model on the customer's receipt.
    let record = plan(&ir, &image, "record_purchase");
    let code = ops(&record.code);
    let columns: Vec<SymbolId> = code
        .iter()
        .filter_map(|op| match op {
            Op::Column(id) => Some(*id),
            _ => None,
        })
        .collect();
    assert!(
        !columns.contains(&symbol(&ir, "shop.prop.purchase.total")),
        "{columns:?} — an ambiguous output must not be attributed"
    );
    assert!(columns.is_empty(), "{columns:?}");
}

/// How many statements of a body write, counting each arm of a branch as the separate statements they are and
/// never counting the branch itself, which decides instead of writing.
///
/// [`Stmt::mutates`] cannot be used as the predicate here: it answers *can* this statement write, which is true
/// of an `if` whose arms write, and a body that branches would then be counted three times over.
fn authored(steps: &[Step<'_>]) -> usize {
    steps
        .iter()
        .map(|step| match step.statement {
            Stmt::Create { .. }
            | Stmt::Set { .. }
            | Stmt::Unset { .. }
            | Stmt::Erase { .. }
            | Stmt::Link { .. }
            | Stmt::Unlink { .. } => 1,
            Stmt::If { .. } => authored(&step.then) + authored(&step.otherwise),
            _ => 0,
        })
        .sum()
}

#[test]
fn nothing_a_declaration_cannot_authorise_is_emitted() {
    let (ir, image) = shop();
    let forbidden = |op: &Op| {
        matches!(
            op,
            Op::Store(_) | Op::Create(_) | Op::Drop(_) | Op::Link(_) | Op::Unlink(_)
        )
    };
    // Shop states bodies as of milestone 8A, so this is no longer an absence but a count: one mutation
    // instruction per mutating statement, and none for the two operations that only read. A `MEM.STORE` the
    // author never wrote would be the compiler writing application logic, which is the boundary milestone 3
    // set, stated in code.
    for plan in &image.plans {
        let written = plan
            .code
            .iter()
            .filter(|instr| forbidden(&instr.op))
            .count();
        assert_eq!(
            written,
            ir.operation(plan.operation)
                .map(|operation| authored(&operation.body.steps()))
                .unwrap_or_default(),
            "'{}' does not emit one mutation instruction per mutating statement",
            ir.symbol_path(plan.operation)
        );
    }
    for entry in &image.entries {
        assert!(!entry.code.iter().any(|instr| forbidden(&instr.op)));
    }
    // The other half of the same rule is a count on a second subject: the fixture that states bodies is where
    // writes appear, and every one of them is a statement the author wrote.
    let (restock_ir, with_bodies) = restock();
    let writes = |name: &str| {
        planned(&restock_ir, &with_bodies, &format!("restock.op.{name}"))
            .code
            .iter()
            .filter(|instr| forbidden(&instr.op))
            .count()
    };
    // One `set` for the straight body; an emptying arm that stores a count and erases a note, and a drawing
    // arm that stores the remainder and a note, for the branching one.
    assert_eq!((writes("top_up"), writes("take_out")), (1, 4));
    assert!(
        with_bodies
            .entries
            .iter()
            .all(|entry| !entry.code.iter().any(|instr| forbidden(&instr.op))),
        "a body belongs to a call: no derivation, constraint or binding mutates"
    );
}

#[test]
fn a_body_lands_between_the_declared_reads_and_the_impact_tail() {
    let (ir, image) = restock();
    // Gate, arguments, the guard that reads them, the read the signature granted, then the three statements
    // in the order they were written, then the commit the coordinator owns. The body changes nothing around
    // itself: it is inserted, not substituted.
    let sku = symbol(&ir, "restock.field.top_up.in0.sku");
    let quantity = symbol(&ir, "restock.field.top_up.in1.quantity");
    let part = symbol(&ir, "restock.unit.part");
    let sku_field = symbol(&ir, "restock.prop.part.sku");
    let count = symbol(&ir, "restock.prop.part.count");
    let row = symbol(&ir, "restock.local.top_up.row");
    assert_eq!(
        ops(&planned(&ir, &image, "restock.op.top_up").code),
        vec![
            Op::Pin(symbol(&ir, "restock.op.top_up")),
            Op::Begin,
            Op::Check(symbol(&ir, "restock.cap.clerk")),
            Op::Argument(sku),
            Op::Demand(sku),
            Op::Match(sku),
            Op::Argument(quantity),
            Op::Demand(quantity),
            Op::Match(quantity),
            // The precondition, lowered against the guard's own record.
            Op::Argument(quantity),
            Op::Constant(Value::Int(1)),
            Op::Binary(BinOp::Ge),
            Op::Guard,
            // `reads: ["unit:part"]` survives the body, because the footprint is the declaration's promise.
            Op::Scan(part),
            // `find part as row where part.sku == sku`: the set, the key above it, one row named. The set is the
            // whole membership rather than a narrowing of the read above: the statement names a table, not a
            // chain.
            Op::Members(part),
            Op::Argument(sku),
            Op::Find(Some(sku_field)),
            Op::Bind(row),
            // `set row.count to row.count + quantity`: the value, then the row it lands on.
            Op::Local(row),
            Op::Stand(part),
            Op::Load(count),
            Op::Argument(quantity),
            Op::Binary(BinOp::Add),
            Op::Local(row),
            Op::Stand(part),
            Op::Store(count),
            // `return row.count` — a declared output named, which is what puts it on the receipt.
            Op::Local(row),
            Op::Stand(part),
            Op::Load(count),
            Op::Bind(symbol(&ir, "restock.field.top_up.out0.count")),
            Op::Commit,
        ]
    );
    // Nothing projected a column: with a body, the statements say which value answers which output, and a
    // `MEM.COLUMN` across the granted set as well would put two entries on one receipt.
    assert!(
        !ops(&planned(&ir, &image, "restock.op.top_up").code)
            .iter()
            .any(|op| matches!(op, Op::Column(_))),
        "a body's outputs are bound by its `return`"
    );
}

#[test]
fn a_branch_states_where_the_arms_meet_rather_than_where_one_of_them_goes() {
    let (ir, image) = restock();
    // The offsets are the interesting part of this assertion, and they are only checkable against a whole
    // sequence: `refuse` points both of its targets past itself, because the refusal cannot fall through and
    // the false path only has to step over it, while `if` states the first instruction of its else arm and the
    // one after both arms. Every target is forward, which is what makes a body's branching structured.
    let part = symbol(&ir, "restock.unit.part");
    let sku = symbol(&ir, "restock.field.take_out.in0.sku");
    let quantity = symbol(&ir, "restock.field.take_out.in1.quantity");
    let sku_field = symbol(&ir, "restock.prop.part.sku");
    let count = symbol(&ir, "restock.prop.part.count");
    let note = symbol(&ir, "restock.prop.part.note");
    let row = symbol(&ir, "restock.local.take_out.row");
    let code = ops(&planned(&ir, &image, "restock.op.take_out").code);
    let branches: Vec<(usize, u16, u16)> = code
        .iter()
        .enumerate()
        .filter_map(|(at, op)| match op {
            Op::Branch { to_else, to_end } => Some((at, *to_else, *to_end)),
            _ => None,
        })
        .collect();
    assert_eq!(
        code,
        vec![
            Op::Pin(symbol(&ir, "restock.op.take_out")),
            Op::Begin,
            Op::Check(symbol(&ir, "restock.cap.clerk")),
            Op::Argument(sku),
            Op::Demand(sku),
            Op::Match(sku),
            Op::Argument(quantity),
            Op::Demand(quantity),
            Op::Match(quantity),
            Op::Scan(part),
            // `find part as row where row.sku == sku` — spelled through the row, and the same column.
            Op::Members(part),
            Op::Argument(sku),
            Op::Find(Some(sku_field)),
            Op::Bind(row),
            // `refuse row.count < quantity`
            Op::Local(row),
            Op::Stand(part),
            Op::Load(count),
            Op::Argument(quantity),
            Op::Binary(BinOp::Lt),
            Op::Branch {
                to_else: 21,
                to_end: 21,
            },
            Op::Refuse(Value::text("the bin does not hold that many")),
            // `if row.count == quantity`
            Op::Local(row),
            Op::Stand(part),
            Op::Load(count),
            Op::Argument(quantity),
            Op::Binary(BinOp::Eq),
            Op::Branch {
                to_else: 35,
                to_end: 47,
            },
            // then: empty the bin and retire a note nobody needs
            Op::Constant(Value::Int(0)),
            Op::Local(row),
            Op::Stand(part),
            Op::Store(count),
            Op::Constant(Value::Missing),
            Op::Local(row),
            Op::Stand(part),
            Op::Store(note),
            // else: draw the remainder and say so
            Op::Local(row),
            Op::Stand(part),
            Op::Load(count),
            Op::Argument(quantity),
            Op::Binary(BinOp::Sub),
            Op::Local(row),
            Op::Stand(part),
            Op::Store(count),
            Op::Constant(Value::text("partly drawn")),
            Op::Local(row),
            Op::Stand(part),
            Op::Store(note),
            Op::Local(row),
            Op::Stand(part),
            Op::Load(count),
            Op::Bind(symbol(&ir, "restock.field.take_out.out0.count")),
            Op::Commit,
        ]
    );
    // Read back rather than restated: the two branch words are the only ones that decide where the plan goes,
    // and both of their targets are inside the program and ahead of themselves.
    assert_eq!(
        branches,
        vec![(19, 21, 21), (26, 35, 47)],
        "the refusal runs its own word and the if names both arm boundaries"
    );
    assert!(branches.iter().all(|(at, to_else, to_end)| {
        to_else >= &(*at as u16) && to_else <= to_end && (*to_end as usize) <= code.len()
    }));
}

/// Whether `needle` runs, instruction for instruction, somewhere inside `haystack`.
fn holds(haystack: &[Op], needle: &[Op]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// The §8B subject: the one definition in this repository that states arithmetic the runtime could have
/// answered while compiling, built with the pass on or off.
fn fold(options: Options) -> (ApplicationIr, ExecutionImage) {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fold.uar");
    let source = std::fs::read_to_string(path).expect("the fold fixture ships with the crate");
    let outcome = uar::pipeline_with(&source, &options);
    assert!(
        !outcome.diagnostics.has_errors(),
        "fold must compile: {:?}",
        outcome.diagnostics.items()
    );
    let artifact = outcome
        .artifact
        .expect("an accepted definition produces an artifact");
    (artifact.ir, artifact.image)
}

#[test]
fn a_literal_pair_is_folded_once_per_stage_that_lowers_an_expression() {
    let (ir, plain) = fold(Options { optimize: false });
    let (again, built) = fold(Options::default());
    let count = symbol(&ir, "fold.prop.bin.count");
    // The shared recomputation entry first, because it is the clearest case: `count * (12 - 2)` is five
    // instructions to an unoptimized build and three to one that answered its own arithmetic.
    assert_eq!(
        ops(&entry(&ir, &plain, "fold.prop.bin.bundle").code),
        vec![
            Op::Load(count),
            Op::Constant(Value::Int(12)),
            Op::Constant(Value::Int(2)),
            Op::Binary(BinOp::Sub),
            Op::Binary(BinOp::Mul),
        ]
    );
    assert_eq!(
        ops(&entry(&again, &built, "fold.prop.bin.bundle").code),
        vec![
            Op::Load(count),
            Op::Constant(Value::Int(10)),
            Op::Binary(BinOp::Mul)
        ],
        "the survivor is one constant, not the pair with an answer written beside it"
    );

    // The plan holds the same fold twice more — the guard's `12 - 2` and the write's `6 * 7` — and reports it.
    let plain_plan = ops(&planned(&ir, &plain, "fold.op.top_up").code);
    let built_plan = ops(&planned(&again, &built, "fold.op.top_up").code);
    assert!(
        holds(
            &plain_plan,
            &[
                Op::Constant(Value::Int(12)),
                Op::Constant(Value::Int(2)),
                Op::Binary(BinOp::Sub),
                Op::Binary(BinOp::Ge),
            ]
        ),
        "an unoptimized plan computes the ten itself: {plain_plan:?}"
    );
    assert!(
        holds(
            &plain_plan,
            &[
                Op::Constant(Value::Int(6)),
                Op::Constant(Value::Int(7)),
                Op::Binary(BinOp::Mul),
                Op::Binary(BinOp::Add),
            ]
        ),
        "{plain_plan:?}"
    );
    assert!(
        holds(
            &built_plan,
            &[Op::Constant(Value::Int(10)), Op::Binary(BinOp::Ge)]
        ),
        "{built_plan:?}"
    );
    assert!(
        holds(
            &built_plan,
            &[Op::Constant(Value::Int(42)), Op::Binary(BinOp::Add)]
        ),
        "{built_plan:?}"
    );
    assert_eq!(
        plain_plan.len() - built_plan.len(),
        4,
        "two pairs, two instructions each"
    );
    assert_eq!(
        built.optimized.removed, 8,
        "including the entry's pair and the other command's"
    );
    assert!(!plain.optimized.ran && plain.optimized.removed == 0);
}

#[test]
fn folding_retires_operands_and_moves_nothing_else() {
    // The property the pass is built on, stated on the artifact rather than in a unit test: with the literals
    // set aside, the two plans are the same sequence. Nothing was reordered, nothing was added, and the
    // instructions that remain keep the positions the compiler put them in.
    let (ir, plain) = fold(Options { optimize: false });
    let (again, built) = fold(Options::default());
    let literal = |op: &Op| matches!(op, Op::Constant(_) | Op::Binary(_));
    let spine = |ops: &[Op]| -> Vec<Op> { ops.iter().filter(|op| !literal(op)).cloned().collect() };

    for (what, plain_code, built_code) in [
        (
            "entry",
            entry(&ir, &plain, "fold.prop.bin.bundle").code.clone(),
            entry(&again, &built, "fold.prop.bin.bundle").code.clone(),
        ),
        (
            "plan",
            planned(&ir, &plain, "fold.op.top_up").code.clone(),
            built
                .plan(symbol(&again, "fold.op.top_up"))
                .expect("fold declares top_up")
                .code
                .clone(),
        ),
    ] {
        let plain_ops = ops(&plain_code);
        let built_ops = ops(&built_code);
        assert_eq!(
            spine(&plain_ops),
            spine(&built_ops),
            "{what}: only literal arithmetic went"
        );
        // Stated twice over, because both halves of it can fail alone: the sequence begins and ends where it
        // began, and no `LOG.BIND` was dropped on the way — rule 2 has nothing to retire in a document whose
        // every binding is read.
        assert_eq!(
            built_ops.first(),
            plain_ops.first(),
            "{what}: the gate still comes first"
        );
        assert_eq!(
            built_ops.last(),
            plain_ops.last(),
            "{what}: the commit still comes last"
        );
        assert_eq!(
            built_ops
                .iter()
                .filter(|op| matches!(op, Op::Bind(_)))
                .count(),
            plain_ops
                .iter()
                .filter(|op| matches!(op, Op::Bind(_)))
                .count(),
            "{what}: nothing the body named was retired"
        );
    }
}

#[test]
fn no_foldable_pair_survives_the_pass_anywhere_in_the_artifact() {
    // The other half of the same claim, over the whole artifact: no pair of adjacent literals followed by an
    // operator survives the pass, because a pair the kernel answers is a pair the pass answers. `fold.uar`
    // states only pairs the kernel answers, so this checks the fixpoint rather than one case of it.
    let (_, built) = fold(Options::default());
    let (_, plain) = fold(Options { optimize: false });
    // A function rather than a closure: the sequences borrowed outlive the call that collected them, which
    // is a lifetime a closure cannot state in return position.
    fn sequences(image: &ExecutionImage) -> Vec<&Vec<Instr>> {
        image
            .plans
            .iter()
            .map(|plan| &plan.code)
            .chain(image.entries.iter().map(|entry| &entry.code))
            .collect()
    }
    assert!(
        sequences(&plain).iter().any(|code| holds(
            &ops(code),
            &[
                Op::Constant(Value::Int(6)),
                Op::Constant(Value::Int(7)),
                Op::Binary(BinOp::Mul),
            ]
        )),
        "the unoptimized artifact is the one that still runs the arithmetic"
    );
    for code in sequences(&built) {
        let code = ops(code);
        for at in 0..code.len().saturating_sub(2) {
            assert!(
                !(matches!(code[at], Op::Constant(_))
                    && matches!(code[at + 1], Op::Constant(_))
                    && matches!(code[at + 2], Op::Binary(_))),
                "a foldable pair survived at {at}: {:?}",
                &code[at..]
            );
        }
    }
}

#[test]
fn every_operand_names_a_concept_the_definition_declares() {
    let (ir, image) = shop();
    let mut named = 0;
    let mut check = |code: &[Instr], what: &str| {
        for instr in code {
            if let Some(id) = instr.op.target() {
                let path = ir.symbol_path(id);
                assert_ne!(
                    path, "<uninterned symbol>",
                    "{what}: an operand with no declaration"
                );
                assert!(!path.is_empty(), "{what}: an empty canonical path");
                named += 1;
            }
            // Every instruction traces back to text, which is what makes the artifact auditable rather
            // than merely executable.
            assert!(
                !instr.at.to_string().is_empty(),
                "{what}: {} carries no location",
                instr.op.mnemonic()
            );
        }
    };
    for plan in &image.plans {
        check(&plan.code, ir.symbol_path(plan.operation));
        let names = plan.identity(&ir);
        // Sorted by canonical path rather than by fingerprint: the closure is read by a person deciding
        // whether to activate an application, and `shop.prop.product.sku` before `shop.unit.product` is
        // information whereas two hash orderings are noise.
        let mut sorted = names.clone();
        sorted.sort_by_key(|id| ir.symbol_path(*id).to_string());
        assert_eq!(names, sorted, "the identity closure is in path order");
        assert!(
            names.contains(&plan.operation),
            "a plan must name its own call"
        );
    }
    for entry in &image.entries {
        check(&entry.code, entry.observer.role());
    }
    assert!(named > 100, "only {named} operands were checked");
}

#[test]
fn two_compilations_of_one_definition_produce_byte_identical_images() {
    // The dump is a format and a person reads it before deciding whether to activate an application, so
    // it must not depend on hash order, declaration order or the run that produced it.
    let (ir, image) = shop();
    let (_, again) = shop();
    assert_eq!(image.dump(&ir), again.dump(&ir));
    assert!(
        image
            .dump(&ir)
            .starts_with("uar-image/1 application app.shop version 0.1.0 (identity scheme 1)"),
        "{}",
        image.dump(&ir).lines().next().unwrap_or_default()
    );
    assert!(
        image
            .dump(&ir)
            .contains("# recomputation, in the order the runtime performs it")
    );
}

#[test]
fn a_definition_the_checker_refused_produces_no_image_at_all() {
    // Not a convenience: an image is loaded and executed, and one built on an inference the checker
    // never proved is a crash scheduled against live state instead of a compile error.
    let doc = r#"{"format":"uar/1","app":{"name":"bad","version":"0.1.0"},
        "units":[{"name":"thing","properties":[
            {"name":"count","type":"int","required":true},
            {"name":"plus","type":"int","derived":"minus + 1"},
            {"name":"minus","type":"int","derived":"plus - 1"}]}]}"#;
    let outcome = uar::pipeline(doc);
    assert!(outcome.diagnostics.has_errors());
    assert!(
        outcome.artifact.is_none(),
        "a cyclic definition must not yield an executable form"
    );
    assert!(
        uar::build(doc).is_err(),
        "`build` is the activation gate, so it must refuse"
    );
    // The IR still survives, because `uar dump` is how an author sees what the compiler thought they
    // wrote. Refusing to execute is not the same as refusing to explain.
    assert!(outcome.ir.is_some());
}
