//! The interpreter — the image's own program, executed as written.
//!
//! # Why this machine exists when the VM is faster
//!
//! The interpreter needs nothing that the compiler does not already produce. It walks
//! [`Instr`] directly, so a definition is executable the instant it
//! compiles: there is no second artifact to build, no allocation pass that can refuse, no encoding that can
//! go stale against its source. That is what makes a changing application debuggable, and it is why
//! [`Engine::Interpreter`](crate::execution::call::Engine::Interpreter) is the default. The bytecode
//! [VM](crate::execution::vm) is the same computation with named values, and the two are run against each
//! other over every entry and plan in the shop example (`tests/execution.rs`).
//!
//! # What the interpreter does *not* own
//!
//! Nothing semantic. Every instruction that touches state, permission or budget is delegated to
//! [`Frame`], and every pure operator goes through
//! [`kernel`]. What is left here — and all this file is responsible for — is the
//! discipline of the stack: which cell an operand takes, which one a result lands in, and which cell the
//! program's answer is.
//!
//! # The stack discipline this mirrors
//!
//! | instruction | pops | pushes |
//! |---|---|---|
//! | `MEM.ARG`, `MEM.LOAD`, `MEM.EDGE`, `MEM.CREATE`, `LOG.CONST` | — | one scalar |
//! | `MEM.SCAN`, `GR.FOLLOW` | — | one set |
//! | `MEM.COLUMN` | the nearest set, **kept** | one column |
//! | `MEM.FIND` | its key and the set beneath it, **both spent** | one scalar |
//! | `SEM.DEMAND`, `SEM.MATCH` | — | — (asserts about the top) |
//! | `LOG.NEG`, `LOG.NOT`, `MEM.STORE`, `MEM.DROP`, `TX.GUARD` | one scalar | a result for the first two |
//! | `LOG.BIN`, `GR.LINK`, `GR.UNLINK`, `LOG.AT` | two scalars | a result for the first and last |
//! | `LOG.BIND` | the top cell, of any shape | — (the name survives the value) |
//! | `LOG.LOCAL` | — | the slot's shape, as `LOG.BIND` recorded it |
//! | `MEM.STAND` | one scalar | — (what it changes is the focus) |
//! | `LOG.BRANCH` | one scalar | — (what it changes is the program counter) |
//! | `LOG.REFUSE` | — | — (ends the call with the author's reason) |
//! | `LOG.CALL f/n` | exactly `n` cells | one scalar |
//! | `ID.PIN`, `CAP.CHECK`, `TX.BEGIN`, `TX.RECOMPUTE`, `TX.VERIFY`, `TX.COMMIT`, `UI.RENDER` | — | — |
//!
//! Keeping a set for `MEM.COLUMN` rather than consuming it is what lets one `MEM.SCAN` be projected at five
//! fields, which is exactly what shop's `list_products` does. The register machine makes the same choice
//! explicit by recording the set's register in the word; here it is the nearest set on the stack.
//!
//! `MEM.FIND` consumes for the opposite reason. A body's statement searches once and hands back one row, which
//! the next statement reaches for by name out of its slot — and a set a branch arm left standing is a value the
//! other arm never left, which is exactly what the join check refuses. Same rule, both machines: the
//! [encoder](crate::execution::byte::Program::compile) takes the top cell as the set and names its register in
//! the word, so neither engine has to search the stack at run time.
//!
//! # Branching, which is what the program counter is for
//!
//! A branch does not jump to an address. [`Op::Branch`] names two
//! forward instructions — where the else arm starts and where both arms meet — so the only thing this loop
//! can reach is a point later in the same sequence, and an `if` cannot fall out of the statement it belongs
//! to. Leaving an arm is [`Regions`]' work, shared with the [VM](crate::execution::vm): the taken `then` arm
//! registers a boundary at the else arm's start, and running into that boundary moves the counter to the
//! join. A target the encoder could not have written is refused by
//! [`bounded`] before it is followed, and whether the two arms hand back the
//! same state is settled once and for all in
//! [`Program::compile`](crate::execution::byte::Program::compile).

use crate::compiler::image::{Instr, Op};
use crate::diagnostic::Loc;
use crate::execution::call::Frame;
use crate::execution::flow::{Regions, bounded, unstructured};
use crate::execution::kernel;
use crate::execution::regs::Cell;
use crate::execution::trap::{Kind, Trap};
use crate::identity::{ObjId, SymbolId};
use crate::value::Value;

/// The interpreter's operand stack, with the answer the program computed.
///
/// The answer is tracked as a property of the machine rather than read off the top at the end, because the
/// two engines have to agree on what "the value of this program" means. In the register machine the answer
/// is a numbered slot, and a slot that a later instruction moved out of is empty. [`Stack::pop`] applies
/// the identical rule here: consuming the cell that was last produced consumes the answer with it, so an
/// engine never returns a value that its own state says is gone.
#[derive(Clone, Debug, Default)]
pub struct Stack {
    cells: Vec<Cell>,
    /// The height the last pushed cell reached, and a copy of it.
    answer: Option<(usize, Cell)>,
}

impl Stack {
    pub fn new() -> Self {
        Stack::default()
    }

    pub fn len(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Produces a value. Every instruction with a destination goes through here, so the answer cannot be
    /// forgotten by one dispatch arm.
    pub fn push(&mut self, cell: Cell) {
        self.answer = Some((self.cells.len() + 1, cell.clone()));
        self.cells.push(cell);
    }

    /// Consumes the top cell, clearing the answer if that cell *was* the answer.
    pub fn pop(&mut self) -> Option<Cell> {
        let cell = self.cells.pop()?;
        if self
            .answer
            .as_ref()
            .is_some_and(|(height, _)| *height > self.cells.len())
        {
            self.answer = None;
        }
        Some(cell)
    }

    /// The top cell without consuming it, for `SEM.DEMAND` and `SEM.MATCH`, which assert about an argument
    /// the plan's body still has to use.
    pub fn top(&self) -> Option<&Cell> {
        self.cells.last()
    }

    /// The nearest set still in scope, which is what `MEM.SCAN` narrows against and `MEM.COLUMN` projects.
    ///
    /// Nearest rather than first, because the value a chain reaches last is the one it means: after
    /// `GR.FOLLOW(bought)` and `MEM.SCAN(purchase)`, a column of `purchase.total` is taken over the scan,
    /// which is the followed purchases and not every purchase in the shop.
    pub fn nearest_set(&self) -> Option<&[ObjId]> {
        self.cells.iter().rev().find_map(|cell| cell.objects())
    }

    /// The program's value, or [`Cell::Empty`] when it computed none or its result was consumed.
    pub fn answer(&self) -> Cell {
        self.answer
            .as_ref()
            .map(|(_, cell)| cell.clone())
            .unwrap_or(Cell::Empty)
    }

    /// Takes a scalar, refusing an empty or shaped operand by name.
    fn take_scalar(&mut self, at: &Loc, op: &'static str) -> Result<Value, Trap> {
        match self.pop() {
            None => Err(absent(at, op)),
            Some(Cell::Scalar(value)) => Ok(value),
            Some(other) => Err(Trap::new(
                Kind::TypeMismatch,
                at.clone(),
                op,
                format!("it needs a value and met {}", other.shape()),
            )),
        }
    }

    /// Asserts about the top scalar without consuming it.
    fn peek_scalar(&self, at: &Loc, op: &'static str) -> Result<Value, Trap> {
        match self.top() {
            None => Err(absent(at, op)),
            Some(Cell::Scalar(value)) => Ok(value.clone()),
            Some(other) => Err(Trap::new(
                Kind::TypeMismatch,
                at.clone(),
                op,
                format!("it needs a value and met {}", other.shape()),
            )),
        }
    }

    /// Takes the set at the top of the stack, which `MEM.FIND` searched and then spends.
    ///
    /// Top rather than the nearest, because the key sits directly above the collection it searches: the
    /// encoder is the only author of that order, and both machines have to retire the same cells.
    fn take_set(&mut self, at: &Loc, op: &'static str) -> Result<Vec<ObjId>, Trap> {
        match self.pop() {
            Some(Cell::Set(objects)) => Ok(objects),
            Some(other) => Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                op,
                format!(
                    "it needs the set it searches at the top of the stack and met {}",
                    other.shape()
                ),
            )),
            None => Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                op,
                "it reads a set, and no set is in scope: the read was never declared",
            )),
        }
    }
}

/// One whole program, from first instruction to the value the last one produced.
///
/// The caller has already established that this is the machine the activation is using; nothing here
/// consults [`Engine`](crate::execution::call::Engine), which is what lets the same code run inside a
/// nested derivation started by the other machine.
///
/// The counter is a `while` rather than a `for` because a branch moves it. Every other instruction lands on
/// the next one, and after each step [`Regions::resolve`] carries the counter out of any arm that ended
/// there, which is the only way out of an arm that has an else side.
pub fn run(frame: &mut Frame<'_>, code: &[Instr]) -> Result<Cell, Trap> {
    let mut stack = Stack::new();
    let mut regions = Regions::new();
    let mut pc = 0;
    while pc < code.len() {
        let instr = &code[pc];
        // Charged before the work, so an instruction that traps has still been counted: a report about a
        // call that exceeded its budget has to say how far it got.
        frame.spend(&instr.at, instr.op.mnemonic())?;
        pc = dispatch(frame, &mut stack, instr, pc, code.len(), &mut regions)?;
        pc = regions.resolve(pc);
    }
    Ok(stack.answer())
}

/// One instruction, and where the counter goes after it.
///
/// Split out so that `run` keeps the metering and the loop, and this arm-for-arm mirror of
/// [`Program::compile`](crate::execution::byte::Program::compile) stays readable next to it. Returning a
/// position instead of `()` is the whole of what a branch adds: `after` for every other instruction.
fn dispatch(
    frame: &mut Frame<'_>,
    stack: &mut Stack,
    instr: &Instr,
    pc: usize,
    limit: usize,
    regions: &mut Regions,
) -> Result<usize, Trap> {
    let at = &instr.at;
    let after = pc + 1;
    match &instr.op {
        Op::Pin(concept) => frame.pin(*concept, at)?,
        Op::Demand(field) => {
            let value = stack.peek_scalar(at, "SEM.DEMAND")?;
            frame.demand(*field, &value, at)?;
        }
        Op::Match(field) => {
            let value = stack.peek_scalar(at, "SEM.MATCH")?;
            frame.sign(*field, &value, at)?;
        }
        Op::Argument(field) => stack.push(frame.argument(*field)),
        Op::Load(field) => stack.push(frame.load(*field, at)?),
        Op::Edge(field) => stack.push(frame.edge(*field, at)?),
        Op::Scan(unit) => {
            let ambient = stack.nearest_set().map(<[ObjId]>::to_vec);
            stack.push(frame.scan(*unit, ambient.as_deref(), at)?);
        }
        Op::Members(unit) => stack.push(frame.members(*unit, at)?),
        Op::Follow(relation) => stack.push(frame.follow(*relation, at)?),
        Op::Column(field) => {
            let Some(set) = stack.nearest_set().map(<[ObjId]>::to_vec) else {
                return Err(Trap::new(
                    Kind::StaleImage,
                    at.clone(),
                    "MEM.COLUMN",
                    "a column projects a set, and no set is in scope: the read was never declared",
                ));
            };
            stack.push(frame.column(*field, &set, at)?);
        }
        Op::Find(field) => {
            // The key and the set it searched are both consumed: what survives is the one row, and the next
            // statement reaches it by name out of the slot `LOG.BIND` fills here.
            let key = field
                .map(|_| stack.take_scalar(at, "MEM.FIND"))
                .transpose()?;
            let set = stack.take_set(at, "MEM.FIND")?;
            stack.push(frame.find(*field, key.as_ref(), &set, at)?);
        }
        Op::Store(field) => {
            let value = stack.take_scalar(at, "MEM.STORE")?;
            frame.store(*field, value, at)?;
        }
        Op::Create(unit) => stack.push(frame.create(*unit, at)?),
        Op::Drop(_) => {
            let value = stack.take_scalar(at, "MEM.DROP")?;
            frame.drop_object(value, at)?;
        }
        Op::Link(relation) | Op::Unlink(relation) => {
            let mnemonic = instr.op.mnemonic();
            let to = stack.take_scalar(at, mnemonic)?;
            let from = stack.take_scalar(at, mnemonic)?;
            link(frame, *relation, from, to, mnemonic, at)?;
        }
        Op::Constant(value) => stack.push(frame.constant(value)),
        Op::Negate => {
            let value = stack.take_scalar(at, "LOG.NEG")?;
            stack.push(Cell::Scalar(frame.negate(value, at)?));
        }
        Op::Not => {
            let value = stack.take_scalar(at, "LOG.NOT")?;
            stack.push(Cell::Scalar(frame.not(value, at)?));
        }
        Op::Binary(op) => {
            let rhs = stack.take_scalar(at, "LOG.BIN")?;
            let lhs = stack.take_scalar(at, "LOG.BIN")?;
            stack.push(Cell::Scalar(frame.binary(*op, lhs, rhs, at)?));
        }
        Op::Apply { func, args } => {
            let mut args = take_args(stack, *args, at)?;
            args.reverse();
            stack.push(frame.call(*func, args, at)?);
        }
        Op::At => {
            let position = stack.take_scalar(at, "LOG.AT")?;
            let base = stack.pop().ok_or_else(|| absent(at, "LOG.AT"))?;
            stack.push(frame.index(base, position, at)?);
        }
        Op::Check(capability) => frame.check(*capability, at)?,
        Op::Begin => frame.begin(at)?,
        Op::Guard => {
            let value = stack.take_scalar(at, "TX.GUARD")?;
            frame.guard(&value, at)?;
        }
        Op::Recompute(observer) => frame.recompute(*observer, at)?,
        Op::Verify(observer) => frame.verify(*observer, at)?,
        Op::Commit => frame.commit(at)?,
        Op::Render(observer) => frame.render(*observer, at)?,
        Op::Bind(id) => {
            // The cell leaves the stack and enters the activation, where it survives both the registers this
            // arm was given and the join ahead — which is the only reason a body can use a value it found.
            let cell = stack.pop().ok_or_else(|| absent(at, "LOG.BIND"))?;
            frame.bind(*id, cell, at)?;
        }
        Op::Local(id) => stack.push(frame.local(*id, at)?),
        Op::Stand(id) => {
            let value = stack.take_scalar(at, "MEM.STAND")?;
            frame.stand(*id, value, at)?;
        }
        Op::Refuse(reason) => return Err(frame.refuse(reason, at)),
        Op::Branch { to_else, to_end } => {
            let value = stack.take_scalar(at, "LOG.BRANCH")?;
            if !bounded(*to_else, *to_end, after, limit) {
                return Err(unstructured(at, *to_else, *to_end, after, limit));
            }
            if kernel::decide(&value, at, "LOG.BRANCH")? {
                // Run the `then` arm, and remember that reaching the else arm's start means the arm ended.
                regions.enter(*to_else, *to_end);
                return Ok(after);
            }
            return Ok(*to_else as usize);
        }
    }
    Ok(after)
}

/// `GR.LINK` and `GR.UNLINK` differ only in what they do to the edge, so the operand handling is shared and
/// the two directions stay one line apart in the source that has to keep them equal.
fn link(
    frame: &mut Frame<'_>,
    relation: SymbolId,
    from: Value,
    to: Value,
    mnemonic: &'static str,
    at: &Loc,
) -> Result<(), Trap> {
    match mnemonic {
        "GR.LINK" => frame.link(relation, from, to, at),
        _ => frame.unlink(relation, from, to, at),
    }
}

/// Pops exactly `count` operands. The count comes from the instruction rather than from
/// [`Func::arity`](crate::definition::expression::Func::arity) because several functions take a variable number
/// of arguments, and a call that guessed where its operands end would be a call that ate somebody else's value.
fn take_args(stack: &mut Stack, count: u16, at: &Loc) -> Result<Vec<Cell>, Trap> {
    let mut args = Vec::with_capacity(count as usize);
    for _ in 0..count {
        args.push(stack.pop().ok_or_else(|| absent(at, "LOG.CALL"))?);
    }
    Ok(args)
}

fn absent(at: &Loc, op: &'static str) -> Trap {
    Trap::new(
        Kind::StaleImage,
        at.clone(),
        op,
        "the program needed an operand and the stack had none",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::fingerprint;

    fn scalar(i: i64) -> Cell {
        Cell::Scalar(Value::Int(i))
    }

    #[test]
    fn consuming_the_last_produced_value_consumes_the_answer() {
        // The rule the two engines share: a register that was moved out of reads back empty, and the slot
        // on the stack that was popped is gone. Without this, an interpreter could hand back a value its own
        // machine says was used up.
        let mut stack = Stack::new();
        stack.push(scalar(1));
        stack.push(scalar(2));
        assert_eq!(stack.answer(), scalar(2));
        assert_eq!(stack.pop(), Some(scalar(2)));
        assert_eq!(stack.answer(), Cell::Empty);
        // A later push re-establishes it, which is the case every real program ends on.
        stack.push(scalar(3));
        assert_eq!(stack.answer(), scalar(3));
    }

    #[test]
    fn peeking_never_consumes_and_never_answers() {
        let mut stack = Stack::new();
        assert_eq!(stack.top(), None);
        stack.push(scalar(9));
        assert_eq!(
            stack.peek_scalar(&Loc::Whole, "SEM.MATCH").ok(),
            Some(Value::Int(9))
        );
        assert_eq!(stack.len(), 1, "an assertion is not a read");
        assert_eq!(
            stack.answer(),
            scalar(9),
            "nor does it take the answer away"
        );
    }

    #[test]
    fn the_nearest_set_is_the_one_a_column_projects() {
        // Two sets in scope is the shape of `GR.FOLLOW` then `MEM.SCAN`: the followed set stays under the
        // scan's, and taking a column over the wrong one would sum rows the caller never named.
        let first = fingerprint("shop.unit.purchase");
        let second = fingerprint("shop.unit.line");
        let mut stack = Stack::new();
        stack.push(scalar(1));
        stack.push(Cell::Set(vec![ObjId::new(first, 1)]));
        stack.push(Cell::Set(vec![
            ObjId::new(second, 7),
            ObjId::new(second, 8),
        ]));
        let set = stack.nearest_set().expect("a set is in scope");
        assert_eq!(set.len(), 2);
        assert_eq!(set[0].unit, second, "the nearest one wins");
        assert_eq!(
            stack.answer(),
            Cell::Set(vec![ObjId::new(second, 7), ObjId::new(second, 8)]),
            "scanning does not consume what it read"
        );
    }

    #[test]
    fn an_empty_stack_answers_nothing_rather_than_zero() {
        let mut stack = Stack::new();
        assert!(stack.is_empty());
        assert_eq!(stack.answer(), Cell::Empty);
        assert_eq!(stack.nearest_set(), None);
        let trap = stack.take_scalar(&Loc::Whole, "LOG.BIN").unwrap_err();
        assert_eq!(trap.kind, Kind::StaleImage);
        assert_eq!(
            trap.op, "LOG.BIN",
            "the failure names the instruction that met it"
        );
    }

    #[test]
    fn a_shaped_operand_is_refused_by_name() {
        let mut stack = Stack::new();
        stack.push(Cell::Set(Vec::new()));
        let trap = stack.take_scalar(&Loc::Whole, "TX.GUARD").unwrap_err();
        assert_eq!(trap.kind, Kind::TypeMismatch);
        assert!(trap.detail.contains("set"), "{}", trap.detail);
        assert_eq!(
            stack.len(),
            0,
            "the operand was still taken: the call failed, it did not pause"
        );
    }
}
