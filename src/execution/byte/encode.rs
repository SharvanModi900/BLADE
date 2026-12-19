//! Program construction: the compile pass that names registers and proves branches.
//!
//! The encoding's public types live in the parent module; this child holds the algorithm that walks an
//! image's instruction sequence, allocates a register per value, resolves operands into the pool, and
//! refuses anything the encoder could not have produced before a single instruction runs.

use crate::compiler::image::{Instr, Op};
use crate::definition::statement::MAX_DEPTH;
use crate::execution::regs::Reg;
use crate::execution::trap::Trap;
use crate::identity::SymbolId;

use super::{Flow, NO_OPERAND, Opcode, Operand, Program, Shape, Standing, Word, bad};

impl Program {
    /// Assign a register to every value, resolve every operand, and prove every branch is structured.
    ///
    /// The image's instruction sequence is already a dataflow chain, so the allocation is a simulation of
    /// the stack: a push takes the next free register, a pop takes the one the matching push was given.
    /// Registers are never reused, which makes each one's producer unique and lets a read that finds
    /// [`Cell::Empty`](crate::execution::Cell::Empty) mean a real mistake rather than a coincidence.
    ///
    /// A branch is the one construct a stack simulation cannot take on faith, because its two arms reach the
    /// same instruction by different paths. So each arm is walked separately from the state the branch began
    /// with, and the program is refused unless both arms hand that state back unchanged. Without that rule a
    /// value produced in one arm would be addressed after the join by a register number the other arm never
    /// allocated — the one mistake a register machine cannot detect for itself at run time.
    ///
    /// Both arms are still allocated registers, so an arm that never runs leaves numbers behind and a register
    /// file larger than the taken path needs. That is the price of never reusing a register, and it is paid
    /// once per plan rather than per call: a smaller file would mean reconciling two allocations at the join.
    pub fn compile(code: &[Instr]) -> Result<Program, Trap> {
        let mut built = Program {
            code: Vec::with_capacity(code.len()),
            // Slot zero is always `Operand::None`, so a word that names nothing still refers to a real pool
            // entry: an index outside the program becomes impossible rather than merely unused.
            operands: vec![Operand::None],
            registers: 0,
            result: None,
            answer: Shape::Any,
            columns: Vec::new(),
            locations: Vec::with_capacity(code.len()),
        };
        let mut flow = Flow::default();
        built.line(code, (0, code.len()), 0, &mut flow)?;
        Ok(built)
    }

    /// Walk one straight-line range of a program, `[region.0, region.1)`.
    ///
    /// Every word appended is appended in the order its instruction appears, because a branch's targets are
    /// positions in *this* program and both engines move their counters by them. That alignment is the
    /// invariant the whole of [`Opcode::Branch`] rests on, and it is why the arms are walked here rather than
    /// checked somewhere else: the walk is what appends.
    fn line(
        &mut self,
        code: &[Instr],
        region: (usize, usize),
        nest: usize,
        flow: &mut Flow,
    ) -> Result<(), Trap> {
        let (from, to) = region;
        let mut pc = from;
        while pc < to {
            let instr = &code[pc];
            let op = Opcode::of(&instr.op);
            let mut word = Word {
                op,
                dst: Reg::NONE,
                a: Reg::NONE,
                b: Reg::NONE,
                operand: NO_OPERAND,
            };
            // Read off the instruction rather than the opcode: `Op::produces` is the same claim about the
            // program the compiler wrote, and asking the image keeps the encoder's answer and the pass's
            // answer to one question rather than two that could drift.
            let gives = instr.op.produces();
            let mut jump = None;
            match &instr.op {
                Op::Pin(id) => word.operand = self.record(Operand::Symbol(*id)),
                Op::Match(id) | Op::Demand(id) => {
                    word.operand = self.record(Operand::Symbol(*id));
                    word.a = self.peek(flow, Shape::Any, instr)?;
                }
                Op::Argument(id) => {
                    word.operand = self.record(Operand::Symbol(*id));
                    word.dst = self.push(flow, Shape::Scalar);
                }
                Op::Load(id) | Op::Edge(id) => {
                    // Both read the instance the plan stands on, so both are refused where the focus is not
                    // settled: the answer would depend on which arm of a branch ran.
                    self.stood(flow, instr)?;
                    word.operand = self.record(Operand::Symbol(*id));
                    word.dst = self.push(flow, Shape::Scalar);
                }
                Op::Scan(id) => {
                    // A scan that runs inside a read chain is *narrowed* to the set already in scope, so the
                    // register holding that set has to be named here: `rel:purchase_line`, `unit:line`,
                    // `line.total` means the lines this purchase reaches, and the compiler's dependency order
                    // is only that claim if the machine can see the chain. Absent a set, the scan is the whole
                    // unit — see [`Frame::scan`](crate::execution::call::Frame::scan).
                    word.a = self.peek_set_opt(flow);
                    word.operand = self.record(Operand::Symbol(*id));
                    word.dst = self.push(flow, Shape::Set);
                }
                Op::Members(id) => {
                    // A statement's own root: no register is named in `a`, which is the whole difference
                    // between this word and `Opcode::Scan`. The unit's membership is the set, so a body that
                    // finds a row searches the table the author named rather than the set the plan's declared
                    // reads happened to leave in scope — see [`Op::Members`](crate::compiler::image::Op::Members).
                    word.operand = self.record(Operand::Symbol(*id));
                    word.dst = self.push(flow, Shape::Set);
                }
                Op::Follow(id) => {
                    self.stood(flow, instr)?;
                    word.operand = self.record(Operand::Symbol(*id));
                    word.dst = self.push(flow, Shape::Set);
                }
                Op::Find(field) => {
                    // Both operands are consumed, and that is what makes a body's `find` a statement rather
                    // than a read: the set it searched has answered, and a set left behind would be both the
                    // ambient set the next `MEM.SCAN` narrows against and a value the other arm of an `if`
                    // never left — which [`Program::arms`] refuses, correctly. Without a rule the instruction
                    // is a cardinality claim — the set holds one instance, and which one is the caller's to
                    // know.
                    if let Some(id) = field {
                        word.b = self.pop(flow, Shape::Scalar, instr)?;
                        word.operand = self.record(Operand::Symbol(*id));
                    }
                    word.a = self.take_set(flow, instr)?;
                    word.dst = self.push(flow, Shape::Scalar);
                }
                Op::Column(id) => {
                    // The set is left in place: one scan may be projected at several fields, which is what
                    // a plan's output list is. Resolving it *here* is why the VM never has to guess at run
                    // time which of its registers holds instances.
                    word.a = self.peek_set(flow, instr)?;
                    word.operand = self.record(Operand::Symbol(*id));
                    let dst = self.push(flow, Shape::Column);
                    word.dst = dst;
                    self.columns.push((*id, dst));
                }
                Op::Store(id) => {
                    self.stood(flow, instr)?;
                    word.operand = self.record(Operand::Symbol(*id));
                    word.a = self.pop(flow, Shape::Scalar, instr)?;
                }
                Op::Create(id) => {
                    word.operand = self.record(Operand::Symbol(*id));
                    word.dst = self.push(flow, Shape::Scalar);
                }
                Op::Drop(id) | Op::Check(id) => {
                    word.operand = self.record(Operand::Symbol(*id));
                    if op == Opcode::Drop {
                        word.a = self.pop(flow, Shape::Scalar, instr)?;
                    }
                }
                Op::Link(id) | Op::Unlink(id) => {
                    word.operand = self.record(Operand::Symbol(*id));
                    word.b = self.pop(flow, Shape::Scalar, instr)?;
                    word.a = self.pop(flow, Shape::Scalar, instr)?;
                }
                Op::Stand(id) => {
                    // The instance is consumed: what changes is not a value but what the *next* write stands
                    // on, which is the only reason this pass has to know about the focus at all.
                    word.operand = self.record(Operand::Symbol(*id));
                    word.a = self.pop(flow, Shape::Scalar, instr)?;
                    flow.standing = Standing::At(*id);
                }
                Op::Bind(id) => {
                    // Any shape may be named, and the shape is recorded rather than flattened to "a value":
                    // what a body carries across a join is often the set a `MEM.SCAN` found, and `LOG.LOCAL`
                    // has to hand back the same shape for a later `MEM.COLUMN` to project it.
                    word.operand = self.record(Operand::Symbol(*id));
                    let Some((reg, shape)) = flow.stack.pop() else {
                        return Err(bad(
                            instr,
                            "LOG.BIND needed a value to name and the program has none",
                        ));
                    };
                    word.a = reg;
                    match flow.slots.iter_mut().find(|(name, _)| name == id) {
                        Some(held) => held.1 = shape,
                        None => flow.slots.push((*id, shape)),
                    }
                }
                Op::Local(id) => {
                    let Some((_, shape)) = flow.slots.iter().find(|(name, _)| name == id).copied()
                    else {
                        return Err(bad(
                            instr,
                            "LOG.LOCAL reads a slot no LOG.BIND has named in this range",
                        ));
                    };
                    word.operand = self.record(Operand::Symbol(*id));
                    word.dst = self.push(flow, shape);
                }
                Op::Branch { to_else, to_end } => {
                    // The condition is consumed exactly as `TX.GUARD` consumes a verdict. The two targets are
                    // settled by [`Program::arms`] below, which is where a target the encoder could not have
                    // produced is refused — before a single word of either arm runs.
                    word.a = self.pop(flow, Shape::Scalar, instr)?;
                    word.dst = Reg(*to_else);
                    word.b = Reg(*to_end);
                    jump = Some((*to_else, *to_end));
                }
                Op::Refuse(reason) => {
                    // No operand on the stack: the reason is the author's text, carried in the pool like any
                    // other literal, and the instruction cannot fall through.
                    word.operand = self.record(Operand::Constant(reason.clone()));
                }
                Op::Constant(value) => {
                    word.operand = self.record(Operand::Constant(value.clone()));
                    word.dst = self.push(flow, Shape::Scalar);
                }
                Op::Negate | Op::Not => {
                    word.a = self.pop(flow, Shape::Scalar, instr)?;
                    word.dst = self.push(flow, Shape::Scalar);
                }
                Op::Binary(bin) => {
                    word.operand = self.record(Operand::Binary(*bin));
                    word.b = self.pop(flow, Shape::Scalar, instr)?;
                    word.a = self.pop(flow, Shape::Scalar, instr)?;
                    word.dst = self.push(flow, Shape::Scalar);
                }
                Op::Apply { func, args } => {
                    let count = *args;
                    let (least, most) = func.arity();
                    if (count as usize) < least || most.is_some_and(|max| count as usize > max) {
                        return Err(bad(
                            instr,
                            format!(
                                "'{}' was compiled for {count} arguments, which its declared arity forbids",
                                func.name()
                            ),
                        ));
                    }
                    // Sources are recorded in written order, so the stack is popped last-first and reversed.
                    let mut sources = Vec::with_capacity(count as usize);
                    for _ in 0..count {
                        sources.push(self.pop(flow, Shape::Any, instr)?);
                    }
                    sources.reverse();
                    word.operand = self.record(Operand::Call {
                        func: *func,
                        sources,
                    });
                    word.dst = self.push(flow, Shape::Scalar);
                }
                Op::At => {
                    word.b = self.pop(flow, Shape::Scalar, instr)?;
                    word.a = self.pop(flow, Shape::Any, instr)?;
                    word.dst = self.push(flow, Shape::Scalar);
                }
                Op::Begin | Op::Commit => {}
                Op::Guard => word.a = self.pop(flow, Shape::Scalar, instr)?,
                Op::Recompute(observer) | Op::Verify(observer) | Op::Render(observer) => {
                    word.operand = self.record(Operand::Watch(*observer));
                }
            }
            if gives {
                self.result = Some(word.dst);
                // Every producing branch has just pushed, so the top of the simulated stack *is* the answer.
                self.answer = flow
                    .stack
                    .last()
                    .map(|(_, shape)| *shape)
                    .unwrap_or(Shape::Any);
            }
            // A register number is a `u16` in the word layout, so a program needing more slots than the
            // layout can name is refused here rather than truncating a register silently.
            if self.registers == u16::MAX {
                return Err(bad(
                    instr,
                    format!(
                        "this program needs more than {} live values, which the word layout cannot name",
                        u16::MAX
                    ),
                ));
            }
            self.code.push(word);
            self.locations.push(instr.at.clone());
            pc += 1;
            if let Some(targets) = jump {
                self.arms(code, (pc, to), nest, targets, flow, instr)?;
                // Control resumes at the join, which is where the enclosing range carries on.
                pc = targets.1 as usize;
            }
        }
        Ok(())
    }

    /// Walk a branch's two arms and refuse the program unless they meet in the same state.
    ///
    /// Four things have to agree, each for its own reason:
    ///
    /// | check | what it stops |
    /// |---|---|
    /// | targets forward, nested and in range | a jump out of an arm, and any loop at all — the statement language has no backward target to write |
    /// | equal stack | an instruction after the join naming a register only one arm allocated |
    /// | a slot both arms bound, to one shape | a `LOG.LOCAL` answering a value of one shape down one path and another shape down the other |
    /// | a focus both arms agree on, or none | a `MEM.STORE` after the join writing an instance whose unit only one path settled |
    ///
    /// The last two are *narrowed* rather than compared: a name one arm bound and the other did not is not a
    /// fault, it is a name that stops existing at the join, and the `LOG.LOCAL` that later asks for it is the
    /// instruction at fault. Refusing the binding instead would make an `if` that conditionally creates a row
    /// uncompilable, and the refusal would arrive as `Kind::StaleImage` — a stale artifact — for a body an
    /// author wrote correctly.
    ///
    /// The stack comparison is against the state *at the branch* rather than between the arms, which is
    /// stronger than "the two arms match" and is what lets the walk carry on with one stack instead of
    /// reconciling two sets of register numbers. A value an arm computes and keeps is what `LOG.BIND` is for.
    fn arms(
        &mut self,
        code: &[Instr],
        region: (usize, usize),
        nest: usize,
        targets: (u16, u16),
        flow: &mut Flow,
        at: &Instr,
    ) -> Result<(), Trap> {
        let (start, enclosing) = region;
        let (to_else, to_end) = targets;
        if nest >= MAX_DEPTH {
            return Err(bad(
                at,
                format!(
                    "branches nest {} deep, past the {} levels a body can state",
                    nest + 1,
                    MAX_DEPTH
                ),
            ));
        }
        // A word's target is a `u16`, so a range it must name has to be one the word can address. An empty
        // `then` arm is legal at this level (`to_else == start`) because a body may state a branch whose taken
        // path does nothing; whether the surface syntax allows writing one is the checker's question.
        if (to_else as usize) < start
            || to_end < to_else
            || to_end as usize > enclosing
            || enclosing > u16::MAX as usize
        {
            return Err(bad(
                at,
                format!(
                    "a branch at {start} names else arm {to_else} and join {to_end}, which is not two arms \
                     inside the {} instructions it belongs to",
                    enclosing - start
                ),
            ));
        }
        let join = to_end as usize;
        let entry = flow.clone();
        let mut then = entry.clone();
        self.line(code, (start, to_else as usize), nest + 1, &mut then)?;
        let mut otherwise = entry.clone();
        self.line(code, (to_else as usize, join), nest + 1, &mut otherwise)?;
        // The stack is reconciled against the branch's own starting state rather than arm against arm.
        // Two arms may leave the same *number* of values in different registers, and a register is what every
        // later word names — so anything other than "exactly what was there before" would need a merge of two
        // allocations, which is the thing this pass exists to avoid.
        for (arm, left) in [("then", &then), ("else", &otherwise)] {
            if left.stack != entry.stack {
                return Err(bad(
                    at,
                    format!(
                        "its {arm} arm ends with {} value(s) on the stack where the branch began with {}, \
                         and a value made inside an arm cannot outlive the registers the other arm was \
                         given: name it with LOG.BIND to carry it past the join",
                        left.stack.len(),
                        entry.stack.len()
                    ),
                ));
            }
        }
        // A slot is named rather than numbered precisely so that two arms may bind the same name to the same
        // shape from different values. What survives the join is the names **both** arms gave a value to, in the
        // shape they agree on: a name only one arm bound has no meaning on the other path, and `LOG.LOCAL` is
        // where that is caught — the same guard the straight-line walk already applies.
        let mut joined: Vec<(SymbolId, Shape)> = Vec::new();
        for (name, one) in &then.slots {
            match otherwise.slots.iter().find(|(other, _)| other == name) {
                Some((_, two)) if two == one => joined.push((*name, *one)),
                Some((_, two)) => {
                    return Err(bad(
                        at,
                        format!(
                            "slot {name} holds {} in one arm and {} in the other, so a LOG.LOCAL after the \
                             branch would read a shape the other path never gave",
                            one.name(),
                            two.name()
                        ),
                    ));
                }
                None => {}
            }
        }
        // The focus either survives the join or is honestly withdrawn. `Standing::Split` is not a refusal: it is
        // the walk recording that it no longer knows, which is what makes the next `MEM.STORE` a refusal
        // instead of a write to whichever row the counter happened to travel past.
        let standing = if then.standing == otherwise.standing {
            then.standing
        } else {
            Standing::Split
        };
        // What the walk carries on with: the branch's own stack, the names both arms bound, and a focus that
        // either both arms settled on or the walk has withdrawn.
        flow.stack = entry.stack;
        flow.slots = joined;
        flow.standing = standing;
        Ok(())
    }

    /// Refuse a focus-bound instruction whose focus a branch left unsettled.
    fn stood(&self, flow: &Flow, at: &Instr) -> Result<(), Trap> {
        if flow.standing == Standing::Split {
            return Err(bad(
                at,
                format!(
                    "{} reads the instance the plan stands on, and the branch above it left that on a \
                     different row in each arm, so the answer would depend on which one ran",
                    at.op.mnemonic()
                ),
            ));
        }
        Ok(())
    }

    // ---- allocation helpers ----

    /// Records an operand and returns its pool index, which is what keeps a word one fixed size no matter
    /// how large the thing it refers to.
    fn record(&mut self, value: Operand) -> u32 {
        self.operands.push(value);
        self.operands.len() as u32 - 1
    }

    fn push(&mut self, flow: &mut Flow, shape: Shape) -> Reg {
        let reg = Reg(self.registers);
        self.registers += 1;
        flow.stack.push((reg, shape));
        reg
    }

    fn pop(&mut self, flow: &mut Flow, want: Shape, at: &Instr) -> Result<Reg, Trap> {
        let Some((reg, shape)) = flow.stack.pop() else {
            return Err(bad(
                at,
                format!(
                    "{} needed a value and the program has none to give",
                    at.op.mnemonic()
                ),
            ));
        };
        if want != Shape::Any && shape != want {
            // Put it back: refusing must not also corrupt the simulation.
            flow.stack.push((reg, shape));
            return Err(bad(
                at,
                format!(
                    "{} expected {} and the program handed it {}",
                    at.op.mnemonic(),
                    want.name(),
                    shape.name()
                ),
            ));
        }
        Ok(reg)
    }

    /// The most recently produced set still in play, or [`Reg::NONE`] when there is none. Used by
    /// `MEM.SCAN`, which works either as a whole-unit read or as the narrowing step of a chain.
    fn peek_set_opt(&self, flow: &Flow) -> Reg {
        flow.stack
            .iter()
            .rev()
            .find(|(_, shape)| *shape == Shape::Set)
            .map(|(reg, _)| *reg)
            .unwrap_or(Reg::NONE)
    }

    /// The set at the top of the stack, **consumed** — the operand of `MEM.FIND`.
    ///
    /// Top rather than nearest, so that the two machines take the same cell: the encoder is the only author of
    /// a find's sequence, and it puts the key directly above the collection it searches. A program that
    /// interposes anything else is one the encoder did not write, and is refused as the artifact fault it is.
    fn take_set(&mut self, flow: &mut Flow, at: &Instr) -> Result<Reg, Trap> {
        let Some((reg, shape)) = flow.stack.pop() else {
            return Err(bad(
                at,
                format!(
                    "{} reads a set, and no set is in scope: the read was never declared",
                    at.op.mnemonic()
                ),
            ));
        };
        if shape != Shape::Set {
            flow.stack.push((reg, shape));
            return Err(bad(
                at,
                format!(
                    "{} needs the set it searches at the top of the stack and met {}",
                    at.op.mnemonic(),
                    shape.name()
                ),
            ));
        }
        Ok(reg)
    }

    /// The most recently produced set still in play. `MEM.COLUMN` reads a set without consuming it, so
    /// several columns of one scan share it — and the nearest one is the only that can be meant.
    fn peek_set(&self, flow: &Flow, at: &Instr) -> Result<Reg, Trap> {
        flow.stack
            .iter()
            .rev()
            .find(|(_, shape)| *shape == Shape::Set)
            .map(|(reg, _)| *reg)
            .ok_or_else(|| {
                bad(
                    at,
                    format!(
                        "{} reads a set, and no set is in scope: the read was never declared",
                        at.op.mnemonic()
                    ),
                )
            })
    }

    /// The top of the stack, without consuming it.
    fn peek(&self, flow: &Flow, want: Shape, at: &Instr) -> Result<Reg, Trap> {
        flow.stack
            .last()
            .map(|(reg, shape)| {
                if want != Shape::Any && *shape != want {
                    Err(bad(
                        at,
                        format!("{} expected {}", at.op.mnemonic(), want.name()),
                    ))
                } else {
                    Ok(*reg)
                }
            })
            .unwrap_or_else(|| {
                Err(bad(
                    at,
                    format!(
                        "{} needed a value and the program has none",
                        at.op.mnemonic()
                    ),
                ))
            })
    }
}
