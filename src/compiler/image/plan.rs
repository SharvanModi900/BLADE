//! Assembling a plan: what one call does, in the order the runtime must do it.
//!
//! # The order is the contract
//!
//! Gate, then arguments, then the guard, then the declared reads, then the recomputation the writes
//! oblige, then verification, then the bindings to repaint, then commit. Every step exists because a
//! later one depends on it: authority before any state is touched, arguments before a guard that reads
//! them, recomputation before the rules that read derived values. Reordering them is not a style
//! change but a hole — a guard evaluated before the capability check tells an unauthorised caller why
//! it refused them.
//!
//! # Why the footprint is checked here and not at run time
//!
//! `reads` and `writes` are a promise about reachability. Recomputing `customer.spent` after a purchase
//! means reading the `bought` links; if the operation never declared `rel:bought`, the runtime would
//! have to read state behind the declaration's back to keep the value correct — and a value kept stale
//! on purpose is worse than one refused at compile time. So the image computes what the impact needs,
//! compares it against what was granted, and rejects the difference as `UAR900`.
//!
//! # Where a body belongs in the sequence
//!
//! A command's statements go between its declared reads and its impact tail, in the order the author wrote
//! them. Nothing around them changes: the footprint is still what the signature promised, the recomputation is
//! still obliged by the *declared* writes, and the bracket is still the coordinator's — a body stages records
//! inside whichever transaction was opened and stops there. A statement that reaches past the declaration is
//! refused by [`check`](crate::compiler::check), so what is emitted here is a sequence the signature already
//! authorised, which is the same rule that kept a `MEM.STORE` out of the image while the only claim a body had
//! was an invented one.
//!
//! What a body does retire is output attribution. Without one, a declared output is answered by a `MEM.COLUMN`
//! across the whole granted set, which is the only reading a declaration alone can justify. With one, `return`
//! says which value answers which output — and projecting the set as well would put two entries on a receipt
//! for one declared fact.

use super::code::{emit, lower, read, searched, stood_on};
use super::isa::{Instr, Op};
use super::optimize;
use super::{Entry, MAX_STEPS, Options, Plan, is_command, operation_location};
use crate::compiler::check::{Analysis, Reader};
use crate::definition::expression::{Expr, Path};
use crate::definition::ir::{ApplicationIr, Effect, ElementIr, FieldIr, OperationIr};
use crate::definition::statement::{Step, Stmt};
use crate::dependency::{DependencyGraph, Footprint, Observer, Source, graph::describe};
use crate::diagnostic::{Diagnostics, Key, Loc, code};
use crate::identity::SymbolId;
use crate::value::Value;

/// Compile every declaration that recomputes, in the graph's order.
///
/// Order matters more than here than it looks: an entry may only read values its predecessors already
/// produced, which is exactly what the dependency analysis proved. Compiling in any other sequence would
/// still run, and would quietly read a value one step stale.
pub(super) fn entries(
    ir: &ApplicationIr,
    analysis: &Analysis,
    graph: &DependencyGraph,
    options: &Options,
    removed: &mut usize,
    diagnostics: &mut Diagnostics,
) -> Vec<Entry> {
    let mut built = Vec::new();
    for &observer in graph.order() {
        let Some((expr, reader)) = expression(ir, observer) else {
            continue;
        };
        let location = graph
            .location(observer)
            .cloned()
            .unwrap_or(Loc::field(["application"]));
        let mut out = Vec::new();
        lower(
            ir,
            analysis,
            reader,
            &expr,
            &location,
            diagnostics,
            &mut out,
        );
        steps(ir, observer, out.len(), &location, diagnostics);
        // Charged against what the author asked for, and optimized only afterwards: a derivation that fits the
        // limit solely because it folded is a derivation whose limit was never tested.
        if options.optimize {
            optimize::pass(ir, &mut out, removed);
        }
        built.push(Entry {
            observer,
            depth: graph.depth(observer).unwrap_or(0),
            reads: graph.reads(observer).to_vec(),
            code: out,
            location,
        });
    }
    built
}

/// The expression one observer evaluates, and the reader its recorded reads belong to.
fn expression(ir: &ApplicationIr, observer: Observer) -> Option<(Expr, Reader)> {
    match observer {
        Observer::Derived(field) => {
            let property = ir.field(field)?;
            let expr = property.derived.clone()?;
            Some((expr, Reader::State(observer)))
        }
        Observer::Constraint(id) => {
            let constraint = ir.constraint(id)?;
            Some((constraint.expr.clone(), Reader::State(observer)))
        }
        Observer::Element(id) => {
            let element = element(ir, id)?;
            let expr = element.bind.clone()?;
            Some((expr, Reader::State(observer)))
        }
    }
}

fn element(ir: &ApplicationIr, id: SymbolId) -> Option<&ElementIr> {
    ir.views
        .iter()
        .find_map(|view| view.elements.iter().find(|element| element.id == id))
}

/// One operation, compiled.
pub(super) fn plans(
    ir: &ApplicationIr,
    analysis: &Analysis,
    graph: &DependencyGraph,
    options: &Options,
    removed: &mut usize,
    diagnostics: &mut Diagnostics,
) -> Vec<Plan> {
    let mut built = Vec::new();
    for operation in &ir.operations {
        let location = operation_location(operation);
        let command = is_command(operation.mode);
        let mut out: Vec<Instr> = Vec::new();
        // Every plan names its own operation first: an image is a set of plans, and a plan that cannot
        // say which call it belongs to cannot be loaded in any order.
        push(&mut out, &location, Op::Pin(operation.id));
        if command {
            push(&mut out, &location, Op::Begin);
        }
        if let Some(capability) = operation.requires {
            push(&mut out, &location, Op::Check(capability));
        }
        for input in &operation.inputs {
            let at = location
                .push(Key::name("inputs"))
                .push(Key::name(&*input.name));
            push(&mut out, &at, Op::Argument(input.id));
            if input.required {
                push(&mut out, &at, Op::Demand(input.id));
            }
            push(&mut out, &at, Op::Match(input.id));
        }
        if let Some(precondition) = &operation.precondition {
            lower(
                ir,
                analysis,
                Reader::Guard(operation.id),
                precondition,
                &location,
                diagnostics,
                &mut out,
            );
            push(&mut out, &location, Op::Guard);
        }
        // The access plan: what the author said this call may look at, in declaration order. A query is
        // nothing else — its whole contract is the set of reads and the columns it returns.
        for effect in &operation.reads {
            push(&mut out, &location, scan(*effect));
        }
        if operation.body.is_empty() {
            for output in &operation.outputs {
                if let Some(field) = output_field(ir, operation, output) {
                    push(&mut out, &location, Op::Column(field));
                }
            }
        } else {
            body(ir, analysis, operation, diagnostics, &mut out);
        }

        let impact = graph.impact(&changed(ir, &operation.writes));
        for observer in &impact.recompute {
            push(&mut out, &location, Op::Recompute(*observer));
        }
        for observer in &impact.verify {
            push(&mut out, &location, Op::Verify(*observer));
        }
        for observer in &impact.render {
            push(&mut out, &location, Op::Render(*observer));
        }
        if command {
            push(&mut out, &location, Op::Commit);
        }

        let footprint = Footprint::new(
            operation
                .reads
                .iter()
                .chain(operation.writes.iter())
                .copied(),
        );
        for gap in footprint.gaps(ir, &impact.needs) {
            diagnostics.error(
                code::IMAGE_UNDECLARED_READ,
                location.clone(),
                format!(
                    "'{}' must follow {} to keep the state it writes correct, but never declared it \
                     in `reads`",
                    operation.name,
                    describe(ir, gap)
                ),
            );
        }
        if out.len() > MAX_STEPS {
            diagnostics.error(
                code::IMAGE_STEP_LIMIT,
                location.clone(),
                format!(
                    "the plan for '{}' needs {} instructions, over the limit of {MAX_STEPS}",
                    operation.name,
                    out.len()
                ),
            );
        }
        // As above: the limit is tested against the sequence the definition spelled out, and only then shortened.
        if options.optimize {
            optimize::pass(ir, &mut out, removed);
        }
        built.push(Plan {
            operation: operation.id,
            mode: operation.mode,
            capability: operation.requires,
            footprint,
            impact,
            code: out,
            location,
        });
    }
    built
}

// ---- bodies ----

/// Lower one operation's body, in the order the machine meets it.
///
/// Every statement is stack-neutral, and that is not a style rule but the condition
/// [`Program::arms`](crate::execution::byte::Program::compile) requires of the two sides of an `if`: a value one
/// arm left behind and the other did not is a register the join cannot name. Each verb therefore spends what it
/// reaches for — `MEM.FIND` its set and its key, `MEM.STORE` its value, `GR.LINK` both endpoints, `LOG.BIND`
/// whatever it names — and what survives the statement is kept in a slot rather than on the stack.
fn body(
    ir: &ApplicationIr,
    analysis: &Analysis,
    operation: &OperationIr,
    diagnostics: &mut Diagnostics,
    out: &mut Vec<Instr>,
) {
    let at = operation_location(operation).push(Key::name("body"));
    arm(
        ir,
        analysis,
        operation,
        &operation.body.steps(),
        &at,
        diagnostics,
        out,
    );
}

/// One list of statements at the same nesting level, in the order written.
///
/// The location mirrors the one [`check`](crate::compiler::check) recorded each resolution against — the level's
/// location, the position within it, and the arm's key — so an instruction and the diagnostic that permitted it
/// name the same statement. The numbering itself comes from
/// [`Body::steps`](crate::definition::statement::Body::steps), which is the one walk both passes share: two
/// passes counting a body their own way would compile an access the checker never granted.
fn arm(
    ir: &ApplicationIr,
    analysis: &Analysis,
    operation: &OperationIr,
    steps: &[Step<'_>],
    at: &Loc,
    diagnostics: &mut Diagnostics,
    out: &mut Vec<Instr>,
) {
    for (index, step) in steps.iter().enumerate() {
        statement(
            ir,
            analysis,
            operation,
            step,
            &at.push(Key::Index(index)),
            diagnostics,
            out,
        );
    }
}

/// One statement, and the instructions that run it.
fn statement(
    ir: &ApplicationIr,
    analysis: &Analysis,
    operation: &OperationIr,
    step: &Step<'_>,
    at: &Loc,
    diagnostics: &mut Diagnostics,
    out: &mut Vec<Instr>,
) {
    // A statement is its own reader, because a body's scope changes line to line: the access asked for under
    // this number is the one this statement's names resolved to, which is what lets an operand be *read off*
    // the checker's record instead of resolved a second time here.
    let reader = Reader::Body {
        operation: operation.id,
        statement: step.at,
    };
    match step.statement {
        Stmt::Find {
            from,
            binding,
            r#where,
        } => {
            // The set is scanned and the key computed above it, which is the order `MEM.FIND` spends them in.
            push(out, at, root(from.effect));
            if r#where.is_none() {
                // No rule stated: the instruction is a cardinality claim, and the engine answers it only when
                // the set holds exactly one instance.
                push(out, at, Op::Find(None));
                push(out, at, Op::Bind(binding.id));
                return;
            }
            // Which side of `==` names the column is the grammar's answer rather than this pass's: see
            // [`Stmt::find_rule`]. A rule it cannot split is one `UAR513` already refused, so no image is
            // built from the definition and stopping here costs nothing.
            let Some((field_side, value_side)) = step.statement.find_rule() else {
                return;
            };
            // Only the field's *identity* is taken from the recorded read. The row this statement is about to
            // name does not exist yet, so emitting either side as a value would ask `LOG.LOCAL` for a slot no
            // `LOG.BIND` has filled — which is the one mistake a `find` cannot survive.
            let Some(field) = searched(analysis, reader, field_side, at, diagnostics) else {
                return;
            };
            lower(ir, analysis, reader, value_side, at, diagnostics, out);
            push(out, at, Op::Find(Some(field)));
            push(out, at, Op::Bind(binding.id));
        }
        Stmt::Create { unit, binding } => {
            // A new instance is a value the statement has to keep past the instruction that made it, so the
            // pair is `MEM.CREATE` then `LOG.BIND` and the statement nets nothing.
            push(out, at, Op::Create(unit.symbol()));
            push(out, at, Op::Bind(binding.id));
        }
        Stmt::Set { target, value } => {
            // The value is computed first and the row named above it: `MEM.STORE` writes whatever the stack
            // holds, and `MEM.STAND` spends the reference without disturbing it. The focus is left standing on
            // the row, which is what makes a following statement about the same row cost two instructions.
            lower(ir, analysis, reader, value, at, diagnostics, out);
            let Some(field) = write_target(analysis, reader, target, at, diagnostics, out) else {
                return;
            };
            push(out, at, Op::Store(field));
        }
        Stmt::Unset { target } => {
            // Absence is a value the instruction set already carries, which is why there is no `MEM.UNSET`:
            // storing `MISSING` is what stops a cell holding one. `MEM.STORE` still refuses it on a required
            // property, because a declaration outrules a body.
            push(out, at, Op::Constant(Value::Missing));
            let Some(field) = write_target(analysis, reader, target, at, diagnostics, out) else {
                return;
            };
            push(out, at, Op::Store(field));
        }
        Stmt::Erase { target } => {
            // The reference is what the engine spends and the unit is what the word carries for its own
            // checking; which edges the deletion obliges is the relation's `on_delete` saying, so the statement
            // names one instance and the graph decides the rest.
            let Some(unit) = instance(ir, analysis, reader, target, at, diagnostics, out) else {
                return;
            };
            push(out, at, Op::Drop(unit));
        }
        Stmt::Link { relation, from, to } | Stmt::Unlink { relation, from, to } => {
            // Both endpoints, in the order the instruction pops them: an edge is brought into existence by two
            // instances and never by one, which is why this verb states both sides.
            for name in [from, to] {
                if instance(ir, analysis, reader, name, at, diagnostics, out).is_none() {
                    return;
                }
            }
            let linked = matches!(step.statement, Stmt::Link { .. });
            let relation = relation.symbol();
            push(
                out,
                at,
                if linked {
                    Op::Link(relation)
                } else {
                    Op::Unlink(relation)
                },
            );
        }
        Stmt::If { cond, .. } => {
            lower(ir, analysis, reader, cond, at, diagnostics, out);
            // The targets are patched once both arms have been emitted, because a branch states where the arms
            // meet rather than where one of them goes: `to_else` is the first instruction of the else arm and
            // `to_end` the one after both. That is what lets the encoder *check* the join instead of inferring
            // it, and there is no backward target in this grammar for a loop to exist.
            let branch = out.len();
            push(
                out,
                at,
                Op::Branch {
                    to_else: 0,
                    to_end: 0,
                },
            );
            arm(
                ir,
                analysis,
                operation,
                &step.then,
                &at.push(Key::name("then")),
                diagnostics,
                out,
            );
            let to_else = out.len() as u16;
            arm(
                ir,
                analysis,
                operation,
                &step.otherwise,
                &at.push(Key::name("else")),
                diagnostics,
                out,
            );
            out[branch].op = Op::Branch {
                to_else,
                to_end: out.len() as u16,
            };
        }
        Stmt::Refuse { when, message } => {
            lower(ir, analysis, reader, when, at, diagnostics, out);
            // Both targets point past the refusal, which is what makes the statement structured rather than a
            // conditional jump: the true path runs the instruction, which ends the call and so cannot fall out
            // of the statement, and the false path steps over it.
            let branch = out.len();
            push(
                out,
                at,
                Op::Branch {
                    to_else: 0,
                    to_end: 0,
                },
            );
            push(out, at, Op::Refuse(Value::text(message.clone())));
            let after = out.len() as u16;
            out[branch].op = Op::Branch {
                to_else: after,
                to_end: after,
            };
        }
        Stmt::Return { values } => {
            // Position, not name, is what an output means — the declaration settled the type and the order, and
            // `UAR510` refused a list of any other length. Naming a *declared output* is what writes the receipt:
            // at depth 0 the frame recognises the name and puts the value on the report, so `return` needs no
            // instruction of its own.
            for (index, name) in values.iter().enumerate() {
                let Some(output) = operation.outputs.get(index) else {
                    return;
                };
                let Some(access) = read(analysis, reader, name, at, diagnostics) else {
                    return;
                };
                emit(ir, access, out);
                push(out, at, Op::Bind(output.id));
            }
        }
    }
}

/// The field a `set`/`unset` writes, with the row it writes onto put on the stack and stood on.
///
/// A write target is the one path in a body that is not read: the image needs the instance and the field's
/// identity, because reading the field would write the row's old value back to itself.
fn write_target(
    analysis: &Analysis,
    reader: Reader,
    path: &Path,
    at: &Loc,
    diagnostics: &mut Diagnostics,
    out: &mut Vec<Instr>,
) -> Option<SymbolId> {
    let joined = path.joined();
    let access = read(analysis, reader, &joined, at, diagnostics)?;
    let field = stood_on(access, out);
    if field.is_none() {
        // `write_target` in the checker records the path with the slot it resolved through and one stored
        // property beside it, so a target reaching here without that shape resolved through something this pass
        // cannot name. Refusing is the whole behaviour: `MEM.STORE` is focus-bound, and standing on a guess is
        // how one row's cell ends up written onto another.
        diagnostics.error_once(
            code::IMAGE_UNRESOLVED_REFERENCE,
            at.clone(),
            format!("'{joined}' was never resolved as a write through one of the body's own names"),
        );
    }
    field
}

/// The instance one of the body's names holds, put on the stack, and the unit it belongs to.
fn instance(
    ir: &ApplicationIr,
    analysis: &Analysis,
    reader: Reader,
    name: &str,
    at: &Loc,
    diagnostics: &mut Diagnostics,
    out: &mut Vec<Instr>,
) -> Option<SymbolId> {
    let access = read(analysis, reader, name, at, diagnostics)?;
    emit(ir, access, out);
    let unit = access.slot.map(|slot| slot.unit);
    if unit.is_none() {
        diagnostics.error_once(
            code::IMAGE_UNRESOLVED_REFERENCE,
            at.clone(),
            format!("'{name}' was never resolved as a row the body itself introduced"),
        );
    }
    unit
}

/// The instruction budget for one compiled declaration.
fn steps(
    ir: &ApplicationIr,
    observer: Observer,
    used: usize,
    location: &Loc,
    diagnostics: &mut Diagnostics,
) {
    if used <= MAX_STEPS {
        return;
    }
    diagnostics.error(
        code::IMAGE_STEP_LIMIT,
        location.clone(),
        format!(
            "{} '{}' needs {used} instructions, over the limit of {MAX_STEPS}",
            observer.role(),
            ir.symbol_path(observer.symbol())
        ),
    );
}

/// The sources a set of declared writes changes.
///
/// Writing a unit changes its membership *and* any field it owns: the declaration promises reach, and
/// the image assumes nothing narrower, because an operation may write any instance of what it named.
fn changed(ir: &ApplicationIr, writes: &[Effect]) -> Vec<Source> {
    let mut sources = Vec::new();
    for effect in writes {
        match *effect {
            Effect::Unit(unit) => {
                sources.push(Source::Members(unit));
                if let Some(item) = ir.unit(unit) {
                    sources.extend(
                        item.properties
                            .iter()
                            .map(|property| Source::Field(property.id)),
                    );
                }
            }
            Effect::Relation(relation) => {
                sources.push(Source::Links(relation));
                if let Some(item) = ir.relation(relation) {
                    sources.extend(item.attributes.iter().map(|a| Source::Field(a.id)));
                }
            }
        }
    }
    sources.sort_unstable();
    sources.dedup();
    sources
}

/// The instruction that opens one declared read.
fn scan(effect: Effect) -> Op {
    match effect {
        Effect::Unit(unit) => Op::Scan(unit),
        Effect::Relation(relation) => Op::Follow(relation),
    }
}

/// The instruction that opens a statement's own search.
///
/// A declared read is a *chain*: the plan lists what a reference depends on in dependency order, so a scan
/// there means the instances the chain arrived at. A body's `find product as row` states no chain — it names
/// the product table — and narrowing it against whatever set the reads happened to leave in scope would
/// search the rows some other path reached, which is a refusal no author wrote. A relation root keeps
/// `GR.FOLLOW`, whose answer is already the focus's own.
fn root(effect: Effect) -> Op {
    match effect {
        Effect::Unit(unit) => Op::Members(unit),
        Effect::Relation(relation) => Op::Follow(relation),
    }
}

/// Where a returned value comes from, when the declaration says.
///
/// Only a name that exactly one granted unit declares is attributable. Two read units with a property
/// of the same name mean the operation has to say which one it returns, and guessing would put a value
/// from the wrong table on the caller's receipt. Everything else is the body's business.
fn output_field(ir: &ApplicationIr, operation: &OperationIr, output: &FieldIr) -> Option<SymbolId> {
    let mut found = operation
        .reads
        .iter()
        .filter_map(|effect| match *effect {
            Effect::Unit(unit) => Some(unit),
            Effect::Relation(_) => None,
        })
        .filter_map(|unit| ir.unit(unit)?.property(&output.name))
        .map(|property| property.id);
    let first = found.next()?;
    // A second granted unit with the same property name means the declaration does not say which
    // table the value came from, and the image does not answer questions the author did not ask.
    if found.next().is_some() {
        return None;
    }
    Some(first)
}

fn push(out: &mut Vec<Instr>, at: &Loc, op: Op) {
    out.push(Instr { op, at: at.clone() });
}
