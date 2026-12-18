//! Optimization: retiring the instructions a definition has already made pointless.
//!
//! # Why the stage exists
//!
//! §3.B's pipeline names Optimization between Dependency Analysis and the Execution Image. Nothing could
//! build it before milestone 8A, because a plan made only of declarations held no redundancy: every
//! instruction answered something a caller reads — a granted footprint, a declared output, a rule to re-verify.
//! A body changed that, and an expression changed it more. `quantity * (12 - 2)` computes, at run time, a
//! number the author settled while typing, and a statement whose value nothing consumes is now expressible at
//! all. This pass retires those, and counts what it retired so that [`dump`](super::dump) can report the effect
//! rather than leaving a reader to diff two builds.
//!
//! # What it may not do
//!
//! Two prohibitions, and they are the reason the pass is this small:
//!
//! | prohibition | because |
//! |---|---|
//! | **never reorder** | The order within a plan is not a layout choice. `CAP.CHECK` precedes every read so an unauthorised caller learns nothing about why it refused, and `TX.RECOMPUTE` follows the sequence [the dependency engine](crate::dependency::DependencyGraph::schedule) chose so each derivation sees finished inputs. A shortened sequence keeps every instruction in the position the compiler put it. |
//! | **never re-evaluate** | A folded value comes from [`crate::execution::kernel`] — the functions the interpreter itself runs — so `10` is what `12 - 2` would have produced, cell for cell. An optimizer carrying its own arithmetic is a second evaluator, and two evaluators are one too many: they drift, and the drift is a plausible business total rather than a crash. |
//!
//! The second prohibition is why this file reaches *down* into `execution`, against the direction the rest of
//! the pipeline flows: `execution` already reads `compiler::image` in order to run what this module builds.
//! Either the pass calls the runtime's arithmetic or it duplicates it, and duplicating it is the failure this
//! milestone's whole approach to the two engines exists to prevent.
//!
//! # Why a refusal is the better test
//!
//! Retiring an instruction that **would have failed** changes a call's verdict even when nobody reads its
//! value: the run stops answering [`EXEC_ARITHMETIC`](crate::diagnostic::code::EXEC_ARITHMETIC) and starts
//! answering. So every rule here is gated on a trial evaluation that *succeeded*. That is why `1 / 0` and
//! `7 % 0` stay in a plan — rule 1 cannot fold what the kernel refuses to compute — and why a dead statement
//! whose value came from a slot stays as well: whether the `+` above `LOG.LOCAL` overflows is a fact about the
//! row the call found. The tests below assert each refusal, because a pass that removes too much is exactly as
//! wrong as one that removes nothing.
//!
//! # The rules, in the order they are tried
//!
//! 1. **Fold** `LOG.CONST, LOG.CONST, LOG.BIN` into one `LOG.CONST`, when the kernel answers the pair. The
//!    survivor keeps the *first* operand's location, so a later report still resolves to text an author wrote.
//! 2. **Retire a dead local**: a `LOG.BIND` whose name nothing reads, together with the contiguous run of pure
//!    instructions that produced its value. This is also the honest form of "`LOG.CONST` whose value is
//!    immediately discarded", since a constant is discarded precisely by feeding a name nobody reads.
//! 3. **Collapse a duplicate `ID.PIN`**: the identity closure is a set, and pinning one concept twice asserts
//!    it twice.
//!
//! Nothing outside those three is touched. Within rule 2, a `LOG.BIND` naming a *declared* concept is `return`
//! writing the receipt and is never a local, and a bind fed by `MEM.FIND` or `MEM.CREATE` goes with a read or a
//! write that [the design](super) forbids retiring — which means no statement the surface language can state
//! today produces a retirement under rule 2. It is written for the statement that is coming, tested against the
//! sequences below, and honest about being unreachable from a document until then.
//!
//! # Branch targets move with the instructions they pointed past
//!
//! A retirement shortens a sequence, and `LOG.BRANCH` carries absolute indices. Every target is therefore
//! treated as a *boundary* and mapped as one: the new position of a boundary is the number of surviving
//! instructions before it. Both arms stay inside their branch, `to_else` stays at or after the instruction
//! following the word, and `to_end` stays at or before the enclosing end — which is what
//! [`Program::arms`](crate::execution::byte::Program::compile) and
//! [`flow::bounded`](crate::execution::flow::bounded) check, and why no target has to be re-derived from the
//! statement tree afterwards.
//!
//! # Why a retirement cannot disturb anything else
//!
//! Every group this pass removes is contiguous and **net-zero on the stack**: the pure instructions push the
//! value, the `LOG.BIND` spends it. So each surviving instruction meets exactly the stack it would have met —
//! the same nearest set for a `MEM.SCAN` to narrow against, the same top for a `SEM.MATCH` to peek at — and the
//! program's final answer is protected by the one rule that is not about the stack at all: a retirement may not
//! reach the last value a plan produces, because that register is what both engines hand back as the call's
//! answer.

use std::collections::BTreeSet;

use super::isa::{Instr, Op};
use crate::definition::ir::ApplicationIr;
use crate::execution::{Cell, kernel};
use crate::identity::SymbolId;
use crate::value::Value;

/// What the pass did to one image.
///
/// Carried on the artifact rather than only printed, because the two zeroes are different claims: a sequence the
/// pass never looked at and a sequence it looked at and found honest both retire nothing, and a reader comparing
/// two builds — `uar image`, or the equivalence test over `--no-optimize` — has to know which happened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Optimized {
    /// Whether the pass ran over this image at all.
    pub ran: bool,
    /// Instructions retired across every plan and every entry.
    pub removed: usize,
}

impl Optimized {
    /// The stage's one line in the dump header, in the same voice as the counts above it.
    pub fn describe(&self) -> String {
        if !self.ran {
            return "skipped".to_string();
        }
        match self.removed {
            0 => "ran, nothing retired".to_string(),
            1 => "ran, 1 instruction retired".to_string(),
            n => format!("ran, {n} instructions retired"),
        }
    }
}

/// Optimize one instruction sequence, counting what it retires into `removed`.
///
/// Run over each plan and each entry once its sequence is complete, so the pass sees the whole the engines will
/// run. [`MAX_STEPS`](super::MAX_STEPS) stays charged against what the author asked for rather than against what
/// this file leaves behind: a definition whose plan only fits the limit after folding is a definition whose
/// limit was never tested.
pub(super) fn pass(ir: &ApplicationIr, code: &mut Vec<Instr>, removed: &mut usize) {
    // Rounds rather than one sweep, because a fold uncovers the next fold (`6 * 7 * 2` folds twice) and retiring
    // a `LOG.BIND` uncovers that the slot read below it was that fill's only use. No iteration cap is needed: a
    // round that decides anything makes the sequence shorter, and a sequence cannot shrink forever.
    while let Some(edits) = round(ir, code) {
        edits.apply(code, removed);
    }
}

/// One sweep of the three rules, or `None` when the sequence is already all it can be.
fn round(ir: &ApplicationIr, code: &[Instr]) -> Option<Edits> {
    let mut edits = Edits::new(code.len());
    fold(code, &mut edits);
    dead_locals(ir, code, &mut edits);
    duplicate_pins(code, &mut edits);
    (!edits.is_empty()).then_some(edits)
}

/// What one round decided, as claims about the instructions it started from.
///
/// Held apart from the rewrite so that two rules cannot both answer for one instruction. Whoever claims an index
/// first owns it, and a later rule that reaches the same index leaves the instruction alone — overlapping claims
/// would count a removal that never happened.
struct Edits {
    /// Retire this instruction.
    cut: Vec<bool>,
    /// Keep this instruction and give it this operand: the survivor of a fold.
    over: Vec<Option<Op>>,
}

impl Edits {
    fn new(len: usize) -> Edits {
        Edits {
            cut: vec![false; len],
            over: vec![None; len],
        }
    }

    /// Whether no rule has answered for this instruction yet.
    fn free(&self, at: usize) -> bool {
        !self.cut[at] && self.over[at].is_none()
    }

    fn cut(&mut self, at: usize) {
        self.cut[at] = true;
    }

    fn rewrite(&mut self, at: usize, op: Op) {
        self.over[at] = Some(op);
    }

    fn is_empty(&self) -> bool {
        // A rewrite never travels without the retirements that made it necessary, so the cuts are the whole of
        // what the round will have removed.
        !self.cut.iter().any(|cut| *cut)
    }

    /// Apply the round, patching every branch target the retirements moved.
    fn apply(mut self, code: &mut Vec<Instr>, removed: &mut usize) {
        let source = std::mem::take(code);
        let len = source.len();
        // `before[at]` is how many instructions survive at positions below `at` — which is both where the
        // instruction at `at` ends up and where the boundary in front of it ends up. A branch target is a
        // boundary, so one table answers both, and a target naming the end of the sequence still names its end.
        let mut before = vec![0usize; len + 1];
        let mut kept = 0;
        for (at, boundary) in before.iter_mut().enumerate().take(len) {
            *boundary = kept;
            if !self.cut[at] {
                kept += 1;
            }
        }
        before[len] = kept;

        let mut built = Vec::with_capacity(kept);
        for (at, mut instr) in source.into_iter().enumerate() {
            if self.cut[at] {
                *removed += 1;
                continue;
            }
            match self.over[at].take() {
                Some(op) => instr.op = op,
                None => {
                    if let Op::Branch { to_else, to_end } = instr.op {
                        instr.op = Op::Branch {
                            to_else: before[to_else as usize] as u16,
                            to_end: before[to_end as usize] as u16,
                        };
                    }
                }
            }
            built.push(instr);
        }
        *code = built;
    }
}

// ---- rule 1: fold ----

/// Replace every `LOG.CONST, LOG.CONST, LOG.BIN` the kernel can answer with the answer.
///
/// Three adjacent instructions and no farther, because adjacency is the proof that the pair being consumed was
/// pushed by this expression rather than by something whose register the plan still needs. Deciding otherwise
/// would mean simulating the stack, which is
/// [`Program::compile`](crate::execution::byte::Program::compile)'s job and not this one.
fn fold(code: &[Instr], edits: &mut Edits) {
    for at in 0..code.len().saturating_sub(2) {
        let (Op::Constant(one), Op::Constant(two), Op::Binary(op)) =
            (&code[at].op, &code[at + 1].op, &code[at + 2].op)
        else {
            continue;
        };
        if !(edits.free(at) && edits.free(at + 1) && edits.free(at + 2)) {
            continue;
        }
        // A failed trial leaves all three where they are, and that is the entire correctness argument: `/`
        // always refuses (the rounding is the definition's to state), a modulo by zero refuses, and a decimal
        // whose scale does not fit refuses — so the call still traps, at the same instruction, under the same
        // code, and `UAR015` keeps firing where it fired before this file existed.
        let Ok(value) = kernel::binary(*op, one.clone(), two.clone(), &code[at].at) else {
            continue;
        };
        edits.rewrite(at, Op::Constant(value));
        edits.cut(at + 1);
        edits.cut(at + 2);
    }
}

// ---- rule 2: dead locals ----

/// Retire a `LOG.BIND` nothing reads, along with the pure instructions that filled it.
fn dead_locals(ir: &ApplicationIr, code: &[Instr], edits: &mut Edits) {
    let read = read_names(code);
    for (at, instr) in code.iter().enumerate() {
        let Op::Bind(name) = &instr.op else { continue };
        // A declared name in a bind is not a local at all: it is `return` answering an output, and
        // [`Frame::bind`](crate::execution::call::Frame::bind) puts that cell on the report. The two
        // vocabularies are disjoint by construction — a body's bindings are interned and never declared, which
        // is what lets two operations each bind `row` without either claiming a fact about the application.
        if ir.symbols.is_declared(*name) {
            continue;
        }
        // Conservative by design: a name counts as read if *any* instruction reads it, including one above this
        // bind. Re-filling a slot the body had already used is rare enough to leave alone rather than to reason
        // about positionally.
        if read.contains(name) {
            continue;
        }
        // The last value a plan produces *is* the answer it holds — both engines read the call's value from
        // there — so retiring a spine that reaches it would change what the caller is told rather than how long
        // the call took.
        if !code[at + 1..].iter().any(|later| later.op.produces()) {
            continue;
        }
        if let Some(spine) = spine(code, edits, at) {
            for producer in spine {
                edits.cut(producer);
            }
            edits.cut(at);
        }
    }
}

/// Every name an instruction reaches for, as the ISA reports it.
///
/// Each operand is counted rather than only `LOG.LOCAL`'s, because the safe direction of a mistake here is
/// keeping an instruction: an opcode added later that reaches a slot through some other field would otherwise
/// have its fill retired from underneath it.
fn read_names(code: &[Instr]) -> BTreeSet<SymbolId> {
    code.iter()
        .filter(|instr| !matches!(instr.op, Op::Bind(_)))
        .filter_map(|instr| instr.op.target())
        .collect()
}

/// The pure instructions feeding the dead bind at `bind`, oldest first, when all of them may go.
///
/// Two conditions, each failing closed:
///
/// * **the stack has to balance.** A `LOG.BIND` spends one value, so whatever built that value goes with it,
///   and a `LOG.CALL` of three arguments owes three more on the way back. The walk therefore carries a count of
///   values still owed and stops the moment none are. Reaching the start of the sequence still owing something,
///   or meeting an instruction this file has no stack effect for, retires nothing at all. That is why a
///   `find … as row` whose row goes unread keeps every instruction it cost: `MEM.FIND` is not pure, and a
///   declared read is what the footprint promise and the `columns … answered nothing` report line are built on.
/// * **the chain has to be literals.** A `LOG.LOCAL` stops the walk even though the instruction cannot fail,
///   because the value it pushes — and so whether the arithmetic above it traps — belongs to the call rather
///   than to the definition.
fn spine(code: &[Instr], edits: &Edits, bind: usize) -> Option<Vec<usize>> {
    let mut taken = Vec::new();
    let mut owed = 1usize;
    let mut at = bind;
    while owed > 0 {
        if at == 0 {
            return None;
        }
        at -= 1;
        if !edits.free(at) {
            return None;
        }
        owed = match &code[at].op {
            // Each of these spends `owed` values and pushes one back, so the difference is what the walk still
            // owes the instruction above it.
            Op::Constant(_) => owed - 1,
            Op::Negate | Op::Not => owed,
            Op::Binary(_) | Op::At => owed + 1,
            Op::Apply { args, .. } => {
                let args = *args as usize;
                if args == 0 {
                    return None;
                }
                owed + args - 1
            }
            _ => return None,
        };
        taken.push(at);
    }
    taken.reverse();
    trial(code, &taken).map(|()| taken)
}

/// Run the spine the way an engine would, and allow the retirement only if it answers.
///
/// Not a second evaluator: every operation is the kernel's own, called with the location the instruction
/// carries. What this adds is only the stack, which is how a push-then-apply program is read.
fn trial(code: &[Instr], spine: &[usize]) -> Option<()> {
    let mut stack: Vec<Value> = Vec::new();
    for &at in spine {
        let instr = &code[at];
        match &instr.op {
            Op::Constant(value) => stack.push(value.clone()),
            Op::Negate => {
                let value = stack.pop()?;
                stack.push(kernel::negate(value, &instr.at, "LOG.NEG").ok()?);
            }
            Op::Not => {
                let value = stack.pop()?;
                stack.push(kernel::logical_not(value, &instr.at, "LOG.NOT").ok()?);
            }
            Op::Binary(op) => {
                let rhs = stack.pop()?;
                let lhs = stack.pop()?;
                stack.push(kernel::binary(*op, lhs, rhs, &instr.at).ok()?);
            }
            Op::At => {
                let position = stack.pop()?;
                let base = stack.pop()?;
                stack.push(kernel::index(Cell::Scalar(base), position, &instr.at, "LOG.AT").ok()?);
            }
            Op::Apply { func, args } => {
                let given = stack.len().checked_sub(*args as usize)?;
                // Sources reach the kernel in written order, which is the order they were pushed.
                let given: Vec<Cell> = stack.drain(given..).map(Cell::Scalar).collect();
                match kernel::apply(*func, given, &instr.at).ok()? {
                    // Only a scalar may feed back into a spine of pure instructions. A set or a column means
                    // this chain reaches further than a literal sequence can.
                    Cell::Scalar(value) => stack.push(value),
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    Some(())
}

// ---- rule 3: duplicate pins ----

/// Keep the first `ID.PIN` of each concept and retire the rest.
///
/// The closure the runtime validates against `UAR000` is a set, and
/// [`Frame::pin`](crate::execution::call::Frame::pin) answers the same question every time it is asked, so a
/// second pinning of one concept asserts nothing the first did not. Today's compiler emits exactly one pin per
/// plan — which is why this rule is tested against a hand-built sequence rather than a document: it is the rule
/// that stays true if a later phase ever emits the same pin twice.
fn duplicate_pins(code: &[Instr], edits: &mut Edits) {
    let mut pinned: BTreeSet<SymbolId> = BTreeSet::new();
    for (at, instr) in code.iter().enumerate() {
        let Op::Pin(concept) = &instr.op else {
            continue;
        };
        if !pinned.insert(*concept) && edits.free(at) {
            edits.cut(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::definition::expression::BinOp;
    use crate::definition::statement::Stmt;
    use crate::diagnostic::Loc;

    /// A definition with one unit and one bodied command.
    ///
    /// The identities every case needs come from a lowered document rather than from `SymbolId(n)` literals,
    /// because declared-versus-interned is a property of the symbol table: inventing an identity would test my
    /// memory of that distinction instead of the distinction.
    fn ir() -> ApplicationIr {
        let source = r#"{"format":"uar/1","app":{"name":"t","version":"0.1.0"},
            "units":[{"name":"thing","properties":[
                {"name":"count","type":"int","required":true,"default":0},
                {"name":"note","type":"text(20)"}]}],
            "operations":[{"name":"spare","mode":"command","reads":["unit:thing"],"writes":["unit:thing"],
                "inputs":[{"name":"sku","type":"text(8)","required":true}],
                "outputs":[{"name":"count","type":"int"}],
                "body":[{"find":"thing","as":"row","where":"thing.count == 12 - 2"},
                        {"set":"row.count","to":"row.count + 6 * 7"},
                        {"return":["row.count"]}]}]}"#;
        let mut diagnostics = crate::diagnostic::Diagnostics::new();
        crate::compiler::lower::build(source, &mut diagnostics).expect("the fixture must lower")
    }

    /// The name the fixture's `find` introduced — the one identity the definition references without declaring,
    /// which is exactly what a slot is.
    fn slot(ir: &ApplicationIr) -> SymbolId {
        let step = ir.operations[0].body.steps().remove(0);
        match step.statement {
            Stmt::Find { binding, .. } => {
                assert!(
                    !ir.symbols.is_declared(binding.id),
                    "'{}' must be interned and not declared",
                    binding.name
                );
                binding.id
            }
            other => panic!("the fixture's first statement is a find, met {other:?}"),
        }
    }

    fn at(op: Op) -> Instr {
        Instr { op, at: Loc::Whole }
    }

    fn ops(code: &[Instr]) -> Vec<Op> {
        code.iter().map(|instr| instr.op.clone()).collect()
    }

    /// Run the pass over a sequence built against the fixture, and report what it retired.
    fn pass(code: &mut Vec<Instr>) -> usize {
        let mut removed = 0;
        super::pass(&ir(), code, &mut removed);
        removed
    }

    #[test]
    fn a_pair_the_kernel_answers_becomes_one_constant() {
        let mut code = vec![
            at(Op::Constant(Value::Int(6))),
            at(Op::Constant(Value::Int(7))),
            at(Op::Binary(BinOp::Mul)),
        ];
        assert_eq!(pass(&mut code), 2);
        assert_eq!(ops(&code), vec![Op::Constant(Value::Int(42))]);
    }

    #[test]
    fn folding_cascades_and_the_survivor_keeps_the_first_operand() {
        // `6 * 7 * 2` is two folds, the second only available because the first left a pair behind. The location
        // is checked rather than assumed: a folded value that later fails would otherwise be reported at text
        // nobody wrote.
        let here = Loc::field(["operations", "spare", "body"]);
        let mul = Op::Binary(BinOp::Mul);
        let mut code = vec![
            Instr {
                op: Op::Constant(Value::Int(6)),
                at: here.clone(),
            },
            Instr {
                op: Op::Constant(Value::Int(7)),
                at: Loc::field(["somewhere", "else"]),
            },
            at(mul.clone()),
            at(Op::Constant(Value::Int(2))),
            at(mul),
        ];
        assert_eq!(pass(&mut code), 4);
        assert_eq!(ops(&code), vec![Op::Constant(Value::Int(84))]);
        assert_eq!(code[0].at, here, "the first operand's location survives");
    }

    #[test]
    fn a_pair_the_kernel_refuses_is_left_running() {
        // The interesting half of rule 1: the trial is the runtime's own arithmetic, so a pair the runtime would
        // fail on stays in the plan and the call traps exactly where it would have. Folding these would be an
        // optimizer turning a refusal into an answer.
        for (op, one, two) in [
            (BinOp::Div, Value::Int(1), Value::Int(0)),
            (BinOp::Div, Value::Int(9), Value::Int(3)),
            (BinOp::Mod, Value::Int(7), Value::Int(0)),
        ] {
            let mut code = vec![
                at(Op::Constant(one.clone())),
                at(Op::Constant(two.clone())),
                at(Op::Binary(op)),
            ];
            assert_eq!(pass(&mut code), 0, "{one} {op:?} {two} may not fold");
            assert_eq!(code.len(), 3);
        }
    }

    #[test]
    fn an_operand_that_is_not_a_literal_is_not_part_of_a_fold() {
        // Adjacency alone would be enough to be wrong here: the left value came from state, and a set or a
        // reference the plan still needs cannot be replaced by an arithmetic answer.
        let count = ir().units[0].property("count").unwrap().id;
        let mut code = vec![
            at(Op::Load(count)),
            at(Op::Constant(Value::Int(1))),
            at(Op::Binary(BinOp::Add)),
        ];
        assert_eq!(pass(&mut code), 0);
        assert_eq!(code.len(), 3);
    }

    #[test]
    fn a_dead_literal_statement_goes_with_its_binding() {
        // The shape rule 2 exists for: nothing reads the slot, the value was built from literals, and a later
        // instruction still produces the plan's answer.
        let thing = ir().units[0].id;
        let count = ir().units[0].property("count").unwrap().id;
        let mut code = vec![
            at(Op::Constant(Value::Int(6))),
            at(Op::Constant(Value::Int(7))),
            at(Op::Binary(BinOp::Mul)),
            at(Op::Bind(SymbolId(0x0000_1111_0000_0001))),
            at(Op::Scan(thing)),
            at(Op::Column(count)),
        ];
        assert_eq!(pass(&mut code), 4);
        // Two for the fold, then the single constant it left and the bind that spent it.
        assert_eq!(ops(&code), vec![Op::Scan(thing), Op::Column(count)]);
    }

    #[test]
    fn a_binding_the_body_reads_stays() {
        let spare = SymbolId(0x0000_1111_0000_0002);
        let mut code = vec![
            at(Op::Constant(Value::Int(6))),
            at(Op::Constant(Value::Int(7))),
            at(Op::Binary(BinOp::Mul)),
            at(Op::Bind(spare)),
            at(Op::Local(spare)),
            at(Op::Scan(ir().units[0].id)),
        ];
        assert_eq!(pass(&mut code), 2, "only the fold");
        assert!(
            ops(&code).contains(&Op::Bind(spare)),
            "a slot that is read must keep its fill: {:?}",
            ops(&code)
        );
    }

    #[test]
    fn naming_a_declared_output_is_a_receipt_and_never_a_dead_local() {
        // `return` is the one instruction that answers a caller, and it compiles to a bind that looks exactly
        // like a dead one until the name is looked up. This is the test that keeps rule 2 from answering a call
        // with nothing.
        let ir = ir();
        let output = ir.operations[0].outputs[0].id;
        assert!(
            ir.symbols.is_declared(output),
            "a declared output is what this case is about"
        );
        let mut code = vec![
            at(Op::Argument(ir.operations[0].inputs[0].id)),
            at(Op::Bind(output)),
            at(Op::Scan(ir.units[0].id)),
        ];
        assert_eq!(pass(&mut code), 0);
        assert_eq!(code.len(), 3);
    }

    #[test]
    fn a_dead_binding_fed_by_state_is_left_entirely_alone() {
        // The row is unread, and still nothing goes: `MEM.FIND` answers a declared read, and retiring the bind
        // alone would leave the reference it spent sitting on the stack.
        let ir = ir();
        let thing = ir.units[0].id;
        let count = ir.units[0].property("count").unwrap().id;
        let mut code = vec![
            at(Op::Members(thing)),
            at(Op::Constant(Value::Int(3))),
            at(Op::Find(Some(count))),
            at(Op::Bind(slot(&ir))),
            at(Op::Scan(thing)),
            at(Op::Column(count)),
        ];
        assert_eq!(pass(&mut code), 0);
        assert_eq!(code.len(), 6);
    }

    #[test]
    fn a_dead_binding_whose_value_came_from_a_slot_is_left_running() {
        // `LOG.LOCAL` cannot fail, and that is the trap in this case: whether the `+` above it overflows is a
        // fact about the row the call found, so the pair's failure cannot be decided here and a retirement would
        // be a guess about live state.
        let row = slot(&ir());
        let doubled = SymbolId(0x0000_1111_0000_0003);
        let mut code = vec![
            at(Op::Bind(row)),
            at(Op::Local(row)),
            at(Op::Constant(Value::Int(1))),
            at(Op::Binary(BinOp::Add)),
            at(Op::Bind(doubled)),
            at(Op::Scan(ir().units[0].id)),
        ];
        assert_eq!(pass(&mut code), 0);
        assert_eq!(code.len(), 6);
    }

    #[test]
    fn the_last_value_a_plan_produces_is_not_dead_weight() {
        // Nothing is retired beyond the fold, because the bind's spine holds the program's final producer and
        // both engines read the call's answer from there.
        let app = ir().app.id;
        let spare = SymbolId(0x0000_1111_0000_0004);
        let mut code = vec![
            at(Op::Pin(app)),
            at(Op::Constant(Value::Int(6))),
            at(Op::Constant(Value::Int(7))),
            at(Op::Binary(BinOp::Mul)),
            at(Op::Bind(spare)),
        ];
        assert_eq!(
            pass(&mut code),
            2,
            "the fold stands, the retirement does not"
        );
        assert_eq!(
            ops(&code),
            vec![
                Op::Pin(app),
                Op::Constant(Value::Int(42)),
                Op::Bind(spare)
            ],
            "the bind keeps its place even though nothing reads it: the folded constant below it is the last
             thing the plan produces"
        );
    }

    #[test]
    fn a_branch_targets_the_same_place_after_the_instructions_it_skipped_move() {
        // `else` and `join` are absolute indices, so a retirement inside a branch has to be counted by the word
        // above it. Built in the shape `plan.rs` emits: a condition, an `if` whose then arm holds one live
        // statement and one dead one, an empty else arm, and the return after the join.
        let ir = ir();
        let output = ir.operations[0].outputs[0].id;
        let kept = slot(&ir);
        let spare = SymbolId(0x0000_1111_0000_0005);
        let mut code = vec![
            at(Op::Constant(Value::Bool(true))),
            at(Op::Branch {
                to_else: 8,
                to_end: 8,
            }),
            // then arm: a fill the body reads …
            at(Op::Constant(Value::Int(3))),
            at(Op::Bind(kept)),
            // … and one it does not, whose spine is a fold.
            at(Op::Constant(Value::Int(6))),
            at(Op::Constant(Value::Int(7))),
            at(Op::Binary(BinOp::Mul)),
            at(Op::Bind(spare)),
            // else arm: empty, so both boundaries are 8. After the join, the return.
            at(Op::Local(kept)),
            at(Op::Bind(output)),
        ];
        assert_eq!(pass(&mut code), 4);
        let Op::Branch { to_else, to_end } = code[1].op else {
            panic!("the branch word survives: {:?}", ops(&code))
        };
        assert_eq!(
            ops(&code),
            vec![
                Op::Constant(Value::Bool(true)),
                Op::Branch { to_else, to_end },
                Op::Constant(Value::Int(3)),
                Op::Bind(kept),
                Op::Local(kept),
                Op::Bind(output),
            ]
        );
        // The rewritten word still states a branch the checking pass can accept: two forward boundaries, the
        // then arm beginning at the instruction after the word, and the join inside the range it belongs to.
        assert!(
            crate::execution::flow::bounded(to_else, to_end, 2, code.len()),
            "else {to_else}, join {to_end}, of {} instructions",
            code.len()
        );
    }

    #[test]
    fn pinning_one_concept_twice_asserts_it_once() {
        let ir = ir();
        let app = ir.app.id;
        let mut code = vec![
            at(Op::Pin(app)),
            at(Op::Pin(app)),
            at(Op::Pin(ir.units[0].id)),
        ];
        assert_eq!(pass(&mut code), 1);
        assert_eq!(
            ops(&code),
            vec![Op::Pin(app), Op::Pin(ir.units[0].id)],
            "the first pin of each concept is the one that runs"
        );
    }

    #[test]
    fn a_plan_with_nothing_to_retire_is_handed_back_unchanged() {
        // The shape every shipped definition has: engine instructions and declared reads, no literal pair, no
        // unread slot. An empty answer is the honest one, and the pass must not disturb a plan it has no claim
        // on.
        let ir = ir();
        let thing = ir.units[0].id;
        let count = ir.units[0].property("count").unwrap().id;
        let mut code = vec![
            at(Op::Pin(ir.operations[0].id)),
            at(Op::Begin),
            at(Op::Members(thing)),
            at(Op::Column(count)),
            at(Op::Recompute(crate::dependency::Observer::Derived(count))),
            at(Op::Commit),
        ];
        let before = ops(&code);
        assert_eq!(pass(&mut code), 0);
        assert_eq!(ops(&code), before);
    }
}
