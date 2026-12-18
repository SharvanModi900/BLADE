//! The bytecode VM — the same program, with every value named.
//!
//! # What changes when operands become registers
//!
//! Nothing semantic. `LOG.BIN -` subtracts the same two values and reaches the same
//! [`Frame`] method as it does in the [interpreter](crate::execution::interp);
//! what differs is *how the value is addressed*. A stack slot is found by counting pops, so reading it
//! correctly depends on the path taken to it. A register is found by number, and that number was fixed when
//! [`Program::compile`](crate::execution::byte::Program::compile) simulated the stack — so a wrong
//! instruction in one place cannot silently consume a value that belongs somewhere else. It reads back
//! [`Cell::Empty`] and the call fails.
//!
//! # Two fetches, not one
//!
//! A word is twelve fixed bytes, so advancing the program counter is an addition and the operand pool is
//! indexed rather than decoded. That is the whole performance story this milestone can honestly claim: no
//! per-instruction match over an `Op` enum carrying an operand, and no stack shuffling to find an operand.
//! Measuring the difference belongs to the profiling milestone, not here.
//!
//! # Where the shape knowledge lives
//!
//! `MEM.COLUMN`'s set and `MEM.SCAN`'s narrowing are recorded in the word's source registers at compile
//! time, so this loop never searches for them. The interpreter searches its stack for the nearest set; here
//! the number is already in `word.a`. One rule, looked up two ways — and the
//! [differential test](crate::execution) is what proves the two lookups agree.
//!
//! # Why a branch costs no extra bytes
//!
//! A word is twelve bytes with two source slots and a destination, and `LOG.BRANCH` computes no value, so it
//! spends the destination and one source slot on the two instructions that bound its arms. The registers
//! those slots would have held are `Reg::NONE`, which no register file has — so a word that meant to produce
//! a value cannot be mistaken for a branch, and the decoder's rule that a producing word needs a destination
//! still holds because [`Opcode::produces`] says a branch does not.
//!
//! What this buys is that both machines agree on what a program counter *is*. Compile appends one word per
//! image instruction in source order, so `to_else` and `to_end` mean the same position in
//! [`interp`](crate::execution::interp) as here, and the two engines take the same path through a body —
//! which is what their agreement about *cost* rests on, since each step is charged before it runs.

use crate::dependency::Observer;
use crate::diagnostic::Loc;
use crate::execution::byte::{Opcode, Operand, Program, Word};
use crate::execution::call::Frame;
use crate::execution::flow::{Regions, bounded, unstructured};
use crate::execution::kernel;
use crate::execution::regs::{Cell, Reg, Registers};
use crate::execution::trap::{Kind, Trap};
use crate::identity::{ObjId, SymbolId};
use crate::value::Value;

/// Runs one compiled program, returning the value it computed.
///
/// The caller supplies the program for the machine it chose; `frame.engine()` is deliberately not consulted
/// here, which is what allows a plan compiled for the VM to nest into a derivation and back.
pub fn run(frame: &mut Frame<'_>, program: &Program) -> Result<Cell, Trap> {
    let mut regs = Registers::new(program.registers());
    let mut regions = Regions::new();
    let limit = program.words().len();
    let mut pc = 0;
    // A `while` rather than an iterator because a branch moves the counter, and the words it steps over are
    // ones the program still allocates registers for.
    while pc < limit {
        let word = program.words()[pc];
        // The same budget, charged the same way as the interpreter charges it: one unit per instruction,
        // before the instruction runs. Agreement about *cost* is part of agreement about semantics.
        frame.spend(program.location(pc), word.op.mnemonic())?;
        pc = exec(frame, program, &mut regs, word, pc, &mut regions)?;
        pc = regions.resolve(pc);
    }
    // The answer is the register the last producing word was given. Taking it rather than reading it keeps
    // the invariant of the register file — a value is owned by exactly one reader — and a program whose
    // result was already consumed by a later instruction yields `Empty`, exactly as the interpreter's stack
    // does when its last push was popped.
    Ok(match program.result() {
        Some(result) => regs.take(result),
        None => Cell::Empty,
    })
}

/// One word, and where the counter goes after it.
///
/// The arms mirror [`Program::compile`](crate::execution::byte::Program::compile) instruction for
/// instruction, which is the pairing a reader needs in order to check that the registers a word names are
/// the ones the allocation handed out. Every arm but `LOG.BRANCH` answers `after`.
fn exec(
    frame: &mut Frame<'_>,
    program: &Program,
    regs: &mut Registers,
    word: Word,
    pc: usize,
    regions: &mut Regions,
) -> Result<usize, Trap> {
    let at = program.location(pc);
    let after = pc + 1;
    let op = word.op;
    let mnemonic = op.mnemonic();
    match op {
        Opcode::Pin => frame.pin(symbol(program, word, at)?, at)?,
        Opcode::Demand => {
            let field = symbol(program, word, at)?;
            let value = peek(regs, word.a, at, mnemonic)?;
            frame.demand(field, value, at)?;
        }
        Opcode::Match => {
            let field = symbol(program, word, at)?;
            let value = peek(regs, word.a, at, mnemonic)?;
            frame.sign(field, value, at)?;
        }
        Opcode::Arg => {
            let field = symbol(program, word, at)?;
            regs.set(word.dst, frame.argument(field));
        }
        Opcode::Load => {
            let field = symbol(program, word, at)?;
            regs.set(word.dst, frame.load(field, at)?);
        }
        Opcode::Edge => {
            let field = symbol(program, word, at)?;
            regs.set(word.dst, frame.edge(field, at)?);
        }
        Opcode::Scan => {
            let unit = symbol(program, word, at)?;
            // The narrowing set was named by the allocator. Absent one, the scan is the whole unit.
            let ambient = owned_set(regs, word.a);
            regs.set(word.dst, frame.scan(unit, ambient.as_deref(), at)?);
        }
        Opcode::Members => {
            let unit = symbol(program, word, at)?;
            // Word `a` is deliberately unread: the whole membership is the answer, which is the only
            // difference between this word and `Opcode::Scan`.
            regs.set(word.dst, frame.members(unit, at)?);
        }
        Opcode::Follow => {
            let relation = symbol(program, word, at)?;
            regs.set(word.dst, frame.follow(relation, at)?);
        }
        Opcode::Column => {
            let field = symbol(program, word, at)?;
            let set = need_set(regs, word.a, at, mnemonic)?;
            regs.set(word.dst, frame.column(field, &set, at)?);
        }
        Opcode::Find => {
            // The one word that names a concept and may name nothing: a find stating no rule searches the set
            // alone, and its pool slot holds the empty operand rather than an absent index.
            let field = match program.operand(word.operand) {
                Some(Operand::None) => None,
                Some(Operand::Symbol(id)) => Some(*id),
                _ => return Err(missing(word, "a concept", at)),
            };
            let key = field
                .map(|_| regs.read_scalar(word.b, at, mnemonic))
                .transpose()?;
            // Read without consuming, exactly as the interpreter peeks the nearest set: the chain continues
            // past this word, and a column may still be taken across the set it narrowed.
            let Some(set) = owned_set(regs, word.a) else {
                return Err(Trap::new(
                    Kind::StaleImage,
                    at.clone(),
                    mnemonic,
                    format!("r{} does not hold the set it was told to narrow", word.a.0),
                ));
            };
            regs.set(word.dst, frame.find(field, key.as_ref(), &set, at)?);
        }
        Opcode::Store => {
            let field = symbol(program, word, at)?;
            let value = regs.read_scalar(word.a, at, mnemonic)?;
            frame.store(field, value, at)?;
        }
        Opcode::Create => {
            let unit = symbol(program, word, at)?;
            regs.set(word.dst, frame.create(unit, at)?);
        }
        Opcode::Drop => {
            // The operand names the unit the plan expected; the value being deleted decides which instance
            // goes, because a reference carries its own unit — see [`ObjId`].
            let _unit = symbol(program, word, at)?;
            let value = regs.read_scalar(word.a, at, mnemonic)?;
            frame.drop_object(value, at)?;
        }
        Opcode::Link | Opcode::Unlink => {
            let relation = symbol(program, word, at)?;
            let from = regs.read_scalar(word.a, at, mnemonic)?;
            let to = regs.read_scalar(word.b, at, mnemonic)?;
            if op == Opcode::Link {
                frame.link(relation, from, to, at)?;
            } else {
                frame.unlink(relation, from, to, at)?;
            }
        }
        Opcode::Const => {
            let value = constant(program, word, at)?;
            regs.set(word.dst, frame.constant(&value));
        }
        Opcode::Neg => {
            let value = regs.read_scalar(word.a, at, mnemonic)?;
            regs.set(word.dst, Cell::Scalar(frame.negate(value, at)?));
        }
        Opcode::Not => {
            let value = regs.read_scalar(word.a, at, mnemonic)?;
            regs.set(word.dst, Cell::Scalar(frame.not(value, at)?));
        }
        Opcode::Bin => {
            let bin = match program.operand(word.operand) {
                Some(Operand::Binary(bin)) => *bin,
                _ => return Err(missing(word, "an operator", at)),
            };
            let lhs = regs.read_scalar(word.a, at, mnemonic)?;
            let rhs = regs.read_scalar(word.b, at, mnemonic)?;
            regs.set(word.dst, Cell::Scalar(frame.binary(bin, lhs, rhs, at)?));
        }
        Opcode::Call => {
            let (func, sources) = match program.operand(word.operand) {
                Some(Operand::Call { func, sources }) => (*func, sources.clone()),
                _ => return Err(missing(word, "a function and its arguments", at)),
            };
            let mut args = Vec::with_capacity(sources.len());
            for source in sources {
                args.push(regs.take(source));
            }
            // The kernel checks arity again, so a program whose recorded source list disagrees with the
            // function's declared arity fails the call rather than producing a short answer.
            regs.set(word.dst, frame.call(func, args, at)?);
        }
        Opcode::At => {
            let base = regs.take(word.a);
            if base.is_empty() {
                return Err(consumed(word, word.a, at));
            }
            let position = regs.read_scalar(word.b, at, mnemonic)?;
            regs.set(word.dst, frame.index(base, position, at)?);
        }
        Opcode::Check => {
            let capability = symbol(program, word, at)?;
            frame.check(capability, at)?;
        }
        Opcode::Begin => frame.begin(at)?,
        Opcode::Guard => {
            let value = regs.read_scalar(word.a, at, mnemonic)?;
            frame.guard(&value, at)?;
        }
        Opcode::Recompute => frame.recompute(watch(program, word, at)?, at)?,
        Opcode::Verify => frame.verify(watch(program, word, at)?, at)?,
        Opcode::Commit => frame.commit(at)?,
        Opcode::Render => frame.render(watch(program, word, at)?, at)?,
        Opcode::Bind => {
            // Taken rather than read: a slot owning a value is what lets the register be reused by the next
            // instruction in the arm, exactly as popping it hands it over in the interpreter.
            let local = symbol(program, word, at)?;
            let cell = regs.take(word.a);
            if cell.is_empty() {
                return Err(consumed(word, word.a, at));
            }
            frame.bind(local, cell, at)?;
        }
        Opcode::Local => {
            let local = symbol(program, word, at)?;
            // Copied inside `Frame::local`, so a body may read the same slot twice.
            regs.set(word.dst, frame.local(local, at)?);
        }
        Opcode::Stand => {
            let unit = symbol(program, word, at)?;
            let value = regs.read_scalar(word.a, at, mnemonic)?;
            frame.stand(unit, value, at)?;
        }
        Opcode::Refuse => {
            let reason = constant(program, word, at)?;
            return Err(frame.refuse(&reason, at));
        }
        Opcode::Branch => {
            let (to_else, to_end) = (word.dst.0, word.b.0);
            let value = regs.read_scalar(word.a, at, mnemonic)?;
            if !bounded(to_else, to_end, after, program.words().len()) {
                return Err(unstructured(
                    at,
                    to_else,
                    to_end,
                    after,
                    program.words().len(),
                ));
            }
            if kernel::decide(&value, at, mnemonic)? {
                regions.enter(to_else, to_end);
                return Ok(after);
            }
            return Ok(to_else as usize);
        }
    }
    Ok(after)
}

// ---- operand fetch ----

/// A word whose operand slot was never filled is a word this encoder did not write.
fn symbol(program: &Program, word: Word, at: &Loc) -> Result<SymbolId, Trap> {
    match program.operand(word.operand) {
        Some(Operand::Symbol(id)) => Ok(*id),
        _ => Err(missing(word, "a concept", at)),
    }
}

fn constant(program: &Program, word: Word, at: &Loc) -> Result<Value, Trap> {
    match program.operand(word.operand) {
        Some(Operand::Constant(value)) => Ok(value.clone()),
        _ => Err(missing(word, "a literal", at)),
    }
}

fn watch(program: &Program, word: Word, at: &Loc) -> Result<Observer, Trap> {
    match program.operand(word.operand) {
        Some(Operand::Watch(observer)) => Ok(*observer),
        _ => Err(missing(word, "a watched declaration", at)),
    }
}

fn missing(word: Word, wanted: &str, at: &Loc) -> Trap {
    Trap::new(
        Kind::StaleImage,
        at.clone(),
        word.op.mnemonic(),
        format!("the word's operand is not {wanted}"),
    )
}

// ---- register reads that must not consume ----

/// The set a word was told to project or narrow against, cloned because the read leaves it in place: one
/// scan may be projected at several columns, and the chain continues past this word.
fn owned_set(regs: &Registers, at: Reg) -> Option<Vec<ObjId>> {
    if at.is_none() {
        return None;
    }
    regs.get(at).objects().map(<[ObjId]>::to_vec)
}

fn need_set(regs: &Registers, at: Reg, where_: &Loc, op: &'static str) -> Result<Vec<ObjId>, Trap> {
    owned_set(regs, at).ok_or_else(|| {
        Trap::new(
            Kind::StaleImage,
            where_.clone(),
            op,
            format!("r{} does not hold the set it was told to project", at.0),
        )
    })
}

fn peek<'a>(
    regs: &'a Registers,
    at: Reg,
    where_: &Loc,
    op: &'static str,
) -> Result<&'a Value, Trap> {
    match regs.get(at) {
        Cell::Scalar(value) => Ok(value),
        Cell::Empty => Err(consumed_word(at, where_, op)),
        other => Err(Trap::new(
            Kind::TypeMismatch,
            where_.clone(),
            op,
            format!(
                "r{} holds {} where a value was expected",
                at.0,
                other.shape()
            ),
        )),
    }
}

fn consumed(word: Word, at: Reg, where_: &Loc) -> Trap {
    consumed_word(at, where_, word.op.mnemonic())
}

fn consumed_word(at: Reg, where_: &Loc, op: &'static str) -> Trap {
    Trap::new(
        Kind::TypeMismatch,
        where_.clone(),
        op,
        format!("r{} was already consumed", at.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::ObjId;

    fn word(op: Opcode) -> Word {
        Word {
            op,
            dst: Reg::new(0),
            a: Reg::new(1),
            b: Reg::new(2),
            operand: 0,
        }
    }

    fn file(cells: Vec<Cell>) -> Registers {
        let count = cells.len();
        let mut regs = Registers::new(count);
        for (index, cell) in cells.into_iter().enumerate() {
            regs.set(Reg::new(index as u16), cell);
        }
        regs
    }

    #[test]
    fn a_peeked_register_still_answers_the_next_word() {
        // `SEM.MATCH` and `SEM.DEMAND` look at a value without taking it, because the value it checks is the
        // one the plan goes on to use. Consuming it here would make the next word report a register the
        // allocator had never freed.
        let mut regs = file(vec![Cell::Scalar(Value::Int(5))]);
        let at = Loc::Whole;
        assert_eq!(
            peek(&regs, Reg::new(0), &at, "SEM.MATCH").unwrap(),
            &Value::Int(5)
        );
        assert_eq!(
            peek(&regs, Reg::new(0), &at, "SEM.DEMAND").unwrap(),
            &Value::Int(5),
            "the same slot answers twice"
        );
        let taken = regs.take(Reg::new(0));
        assert_eq!(taken, Cell::Scalar(Value::Int(5)));
        let trap = peek(&regs, Reg::new(0), &at, "SEM.MATCH").unwrap_err();
        assert_eq!(trap.kind, Kind::TypeMismatch);
        assert_eq!(trap.op, "SEM.MATCH");
        assert_eq!(trap.detail, "r0 was already consumed");
    }

    #[test]
    fn a_peek_refuses_a_collection_instead_of_flattening_it() {
        // Summing a set of instances is not a business answer, so the shape has to survive to the instruction
        // that would have misused it.
        let unit = SymbolId(0x0000_0000_0000_00aa);
        let regs = file(vec![Cell::Set(vec![ObjId::new(unit, 1)])]);
        let trap = peek(&regs, Reg::new(0), &Loc::Whole, "SEM.MATCH").unwrap_err();
        assert!(
            trap.detail.contains("holds set where a value was expected"),
            "{}",
            trap.detail
        );
    }

    #[test]
    fn a_column_refuses_the_register_it_was_told_to_project() {
        // `MEM.COLUMN` reads without consuming, so a wrong register number cannot be detected by the state:
        // it is detected here, and the message names the slot so the dump can be lined up with it.
        let regs = file(vec![Cell::Scalar(Value::Int(1)), Cell::Set(Vec::new())]);
        let trap = need_set(&regs, Reg::new(0), &Loc::Whole, "MEM.COLUMN").unwrap_err();
        assert_eq!(trap.kind, Kind::StaleImage);
        assert_eq!(
            trap.detail,
            "r0 does not hold the set it was told to project"
        );
        // The reserved slot is impossible to read, so a word that names nothing fails here rather than
        // projecting an empty set into a plan that looked like it had run.
        let trap = need_set(&regs, Reg::NONE, &Loc::Whole, "MEM.COLUMN").unwrap_err();
        assert!(trap.detail.contains("does not hold the set"), "{trap}");
    }

    #[test]
    fn a_scan_that_names_no_register_reads_the_whole_unit() {
        // The other half of the pair above: for `MEM.SCAN` an unnamed source means "no chain to narrow", not
        // "narrow to nothing". A scalar register is treated the same way, because the shape guarantee belongs
        // to the allocator and answering zero rows would turn a mistake into a plausible empty result.
        let unit = SymbolId(0x0000_0000_0000_00aa);
        let regs = file(vec![
            Cell::Set(vec![ObjId::new(unit, 1)]),
            Cell::Scalar(Value::Int(1)),
        ]);
        assert_eq!(owned_set(&regs, Reg::NONE), None);
        assert_eq!(owned_set(&regs, Reg::new(0)).unwrap().len(), 1);
        assert_eq!(owned_set(&regs, Reg::new(1)), None);
    }

    #[test]
    fn a_word_with_the_wrong_operand_blames_itself() {
        // An operand index inside the pool but of the wrong kind: the fetch refuses, and the trap carries the
        // mnemonic of the word that asked, which is what makes a VM failure readable at all.
        let trap = missing(word(Opcode::Call), "a concept", &Loc::Whole);
        assert_eq!(trap.kind, Kind::StaleImage);
        assert_eq!(trap.op, "LOG.CALL");
        assert_eq!(trap.detail, "the word's operand is not a concept");
        let trap = missing(word(Opcode::Store), "a literal", &Loc::Whole);
        assert_eq!(trap.op, "MEM.STORE");
        assert!(trap.detail.contains("a literal"), "{trap}");
    }
}
