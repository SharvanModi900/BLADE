//! Typed bytecode — the image's stack program, addressed by register.
//!
//! # What this encoding buys, and what it deliberately does not
//!
//! The image is a stack program because that is what an expression looks like when written down. This is
//! the same program with every value **named**: `stock - reserved` stops being "the second thing on the
//! stack minus the first" and becomes `LOG.BIN - r5, r3, r4`. A VM read then depends on nothing except
//! the program, so a wrong instruction cannot silently address somebody else's slot.
//!
//! Naming every value needs one decision the image never had to make: which register. That decision is
//! made here, once, when a program is built — which is also where the *shape* of each value is settled,
//! because `MEM.COLUMN` has to say which set it projects. So building a program is a checking pass, not
//! a formatting pass: a sequence the compiler could not have produced is refused with
//! [`StaleImage`](crate::execution::Kind::StaleImage) before a single instruction runs. That is what
//! makes the artifact safe to execute rather than merely likely to.
//!
//! # Why nothing here is persisted
//!
//! A program is **derived data**: fully determined by one IR, by nothing else. The architecture says
//! derived artifacts are rebuildable rather than trusted from disk, so the runtime rebuilds a program when
//! it loads a definition and refuses an image whose app identity or version does not match. What *is*
//! defined here is a canonical fixed-size word — [`Word::to_bytes`] — because a program counter that
//! advances by a constant stride is what lets the VM fetch without a decoder, and because a byte-for-byte
//! encoding is the cheapest proof that a word means exactly what its fields say.
//!
//! # Layout
//!
//! ```text
//! byte  0        opcode tag
//! byte  1        reserved, always zero — a nonzero value is refused, so a future field cannot be
//!                mistaken for an old one
//! bytes 2..4     destination register
//! bytes 4..6     first source register
//! bytes 6..8     second source register
//! bytes 8..12    operand-pool index
//! ```
//! Little-endian throughout, so an encoded program is identical on every host, for the same reason
//! [`ObjId::to_bytes`](crate::identity::ObjId) is.
//!
//! One instruction reuses two of these fields as something other than registers: `LOG.BRANCH` computes no
//! value, so the slot its destination would occupy carries the start of its else arm and one source slot
//! carries the join after both arms. That is why a branch needed no new bytes — and why
//! [`Program::compile`] has to prove the targets are forward and nested, since nothing in the layout says
//! they are.

use crate::compiler::image::{Instr, Op};
use crate::definition::expression::{BinOp, Func};
use crate::definition::statement::MAX_DEPTH;
use crate::dependency::Observer;
use crate::diagnostic::Loc;
use crate::execution::regs::Reg;
use crate::execution::trap::{Kind, Trap};
use crate::identity::SymbolId;
use crate::value::Value;

/// One bytecode operation: an image instruction with its operand kind fixed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Opcode {
    Pin = 1,
    Match = 2,
    Demand = 3,
    Arg = 4,
    Load = 5,
    Edge = 6,
    Column = 7,
    Scan = 8,
    Store = 9,
    Create = 10,
    Drop = 11,
    Follow = 12,
    Link = 13,
    Unlink = 14,
    Const = 15,
    Neg = 16,
    Not = 17,
    Bin = 18,
    Call = 19,
    At = 20,
    Check = 21,
    Begin = 22,
    Guard = 23,
    Recompute = 24,
    Verify = 25,
    Commit = 26,
    Render = 27,
    Bind = 28,
    Local = 29,
    Stand = 30,
    Branch = 31,
    Refuse = 32,
    Find = 33,
    Members = 34,
}

impl Opcode {
    /// The opcode one image instruction compiles to.
    ///
    /// Total, because [`Op`] and this enum are the same closed set: an instruction the ISA declares and
    /// this function cannot name would be an instruction the VM could never reach.
    pub fn of(op: &Op) -> Opcode {
        match op {
            Op::Pin(_) => Opcode::Pin,
            Op::Match(_) => Opcode::Match,
            Op::Demand(_) => Opcode::Demand,
            Op::Argument(_) => Opcode::Arg,
            Op::Load(_) => Opcode::Load,
            Op::Edge(_) => Opcode::Edge,
            Op::Column(_) => Opcode::Column,
            Op::Scan(_) => Opcode::Scan,
            Op::Store(_) => Opcode::Store,
            Op::Create(_) => Opcode::Create,
            Op::Drop(_) => Opcode::Drop,
            Op::Follow(_) => Opcode::Follow,
            Op::Link(_) => Opcode::Link,
            Op::Unlink(_) => Opcode::Unlink,
            Op::Constant(_) => Opcode::Const,
            Op::Negate => Opcode::Neg,
            Op::Not => Opcode::Not,
            Op::Binary(_) => Opcode::Bin,
            Op::Apply { .. } => Opcode::Call,
            Op::At => Opcode::At,
            Op::Check(_) => Opcode::Check,
            Op::Begin => Opcode::Begin,
            Op::Guard => Opcode::Guard,
            Op::Recompute(_) => Opcode::Recompute,
            Op::Verify(_) => Opcode::Verify,
            Op::Commit => Opcode::Commit,
            Op::Render(_) => Opcode::Render,
            Op::Bind(_) => Opcode::Bind,
            Op::Local(_) => Opcode::Local,
            Op::Stand(_) => Opcode::Stand,
            Op::Branch { .. } => Opcode::Branch,
            Op::Refuse(_) => Opcode::Refuse,
            Op::Find(_) => Opcode::Find,
            Op::Members(_) => Opcode::Members,
        }
    }

    pub fn tag(self) -> u8 {
        self as u8
    }

    /// The strict inverse of [`Opcode::tag`]: an unknown tag is an error, never a fall-through.
    pub fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            1 => Opcode::Pin,
            2 => Opcode::Match,
            3 => Opcode::Demand,
            4 => Opcode::Arg,
            5 => Opcode::Load,
            6 => Opcode::Edge,
            7 => Opcode::Column,
            8 => Opcode::Scan,
            9 => Opcode::Store,
            10 => Opcode::Create,
            11 => Opcode::Drop,
            12 => Opcode::Follow,
            13 => Opcode::Link,
            14 => Opcode::Unlink,
            15 => Opcode::Const,
            16 => Opcode::Neg,
            17 => Opcode::Not,
            18 => Opcode::Bin,
            19 => Opcode::Call,
            20 => Opcode::At,
            21 => Opcode::Check,
            22 => Opcode::Begin,
            23 => Opcode::Guard,
            24 => Opcode::Recompute,
            25 => Opcode::Verify,
            26 => Opcode::Commit,
            27 => Opcode::Render,
            28 => Opcode::Bind,
            29 => Opcode::Local,
            30 => Opcode::Stand,
            31 => Opcode::Branch,
            32 => Opcode::Refuse,
            33 => Opcode::Find,
            34 => Opcode::Members,
            _ => return None,
        })
    }

    /// The mnemonic this word prints as, so a VM trap names the instruction the same way a dump does.
    pub fn mnemonic(self) -> &'static str {
        match self {
            Opcode::Pin => "ID.PIN",
            Opcode::Match => "SEM.MATCH",
            Opcode::Demand => "SEM.DEMAND",
            Opcode::Arg => "MEM.ARG",
            Opcode::Load => "MEM.LOAD",
            Opcode::Edge => "MEM.EDGE",
            Opcode::Column => "MEM.COLUMN",
            Opcode::Scan => "MEM.SCAN",
            Opcode::Store => "MEM.STORE",
            Opcode::Create => "MEM.CREATE",
            Opcode::Drop => "MEM.DROP",
            Opcode::Follow => "GR.FOLLOW",
            Opcode::Link => "GR.LINK",
            Opcode::Unlink => "GR.UNLINK",
            Opcode::Const => "LOG.CONST",
            Opcode::Neg => "LOG.NEG",
            Opcode::Not => "LOG.NOT",
            Opcode::Bin => "LOG.BIN",
            Opcode::Call => "LOG.CALL",
            Opcode::At => "LOG.AT",
            Opcode::Check => "CAP.CHECK",
            Opcode::Begin => "TX.BEGIN",
            Opcode::Guard => "TX.GUARD",
            Opcode::Recompute => "TX.RECOMPUTE",
            Opcode::Verify => "TX.VERIFY",
            Opcode::Commit => "TX.COMMIT",
            Opcode::Render => "UI.RENDER",
            Opcode::Bind => "LOG.BIND",
            Opcode::Local => "LOG.LOCAL",
            Opcode::Stand => "MEM.STAND",
            Opcode::Branch => "LOG.BRANCH",
            Opcode::Refuse => "LOG.REFUSE",
            Opcode::Find => "MEM.FIND",
            Opcode::Members => "MEM.MEMBERS",
        }
    }

    /// Whether this word leaves a value behind in its destination register.
    ///
    /// Declared once rather than scattered through two dispatch loops, because a word that computes
    /// nothing has no destination, and a program whose destination is unknown is a program whose
    /// registers cannot be allocated.
    ///
    /// Of the instructions a body adds, `LOG.LOCAL`, `MEM.FIND` and `MEM.MEMBERS` are in this list. `LOG.BIND`
    /// names a value and keeps nothing, `MEM.STAND` moves the focus rather than producing an answer,
    /// `LOG.BRANCH` writes two targets into the slots a value would use, and `LOG.REFUSE` ends the call.
    pub fn produces(self) -> bool {
        matches!(
            self,
            Opcode::Arg
                | Opcode::Load
                | Opcode::Edge
                | Opcode::Column
                | Opcode::Scan
                | Opcode::Create
                | Opcode::Const
                | Opcode::Neg
                | Opcode::Not
                | Opcode::Bin
                | Opcode::Call
                | Opcode::At
                | Opcode::Follow
                | Opcode::Local
                | Opcode::Find
                | Opcode::Members
        )
    }
}

/// The typed operand a word refers to, held in a pool so that a word stays one fixed size.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Operand {
    /// No operand: the word's meaning is entirely in its opcode and registers.
    None,
    /// The concept an instruction names.
    Symbol(SymbolId),
    /// Which arithmetic or comparison operator.
    Binary(BinOp),
    /// Which function, and **every** register its arguments were allocated.
    ///
    /// The sources live in the operand rather than in the word's two source slots because a variadic call
    /// needs more of them than a fixed 12-byte word can name, and because a call site that records its
    /// whole argument list can be re-checked against
    /// [`Func::arity`](crate::definition::expression::Func::arity) without consulting the allocation
    /// again. `LOG.CALL` is the only instruction the image emits whose source count is not fixed by its
    /// opcode, which is why the count travelled with the instruction in the first place.
    Call { func: Func, sources: Vec<Reg> },
    /// A literal written in the definition.
    Constant(Value),
    /// Which derivation, constraint or binding an engine instruction drives.
    Watch(Observer),
}

/// One encoded instruction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Word {
    pub op: Opcode,
    /// Where the result goes, [`Reg::NONE`] for a word that computes nothing, or — for `LOG.BRANCH` alone —
    /// the first instruction of the else arm.
    pub dst: Reg,
    /// The first source, or the set a column projects.
    pub a: Reg,
    /// The second source, for a binary operator, an index or a link; for `LOG.BRANCH`, the instruction both
    /// arms meet at.
    pub b: Reg,
    /// Index into [`Program::operands`].
    pub operand: u32,
}

impl Word {
    pub const SIZE: usize = 12;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0] = self.op.tag();
        // out[1] stays zero: the reserved byte.
        out[2..4].copy_from_slice(&self.dst.0.to_le_bytes());
        out[4..6].copy_from_slice(&self.a.0.to_le_bytes());
        out[6..8].copy_from_slice(&self.b.0.to_le_bytes());
        out[8..12].copy_from_slice(&self.operand.to_le_bytes());
        out
    }

    /// Decodes one word, refusing anything the encoder could not have written.
    ///
    /// This is the "safe" half of versioned, typed, safe: a corrupt or mismatched program fails at the
    /// word that is wrong rather than executing a plausible-looking instruction with garbage registers.
    pub fn from_bytes(bytes: &[u8]) -> Option<Word> {
        let raw: &[u8; Self::SIZE] = bytes.try_into().ok()?;
        if raw[1] != 0 {
            return None;
        }
        let op = Opcode::from_tag(raw[0])?;
        let word = Word {
            op,
            dst: Reg(u16::from_le_bytes(raw[2..4].try_into().ok()?)),
            a: Reg(u16::from_le_bytes(raw[4..6].try_into().ok()?)),
            b: Reg(u16::from_le_bytes(raw[6..8].try_into().ok()?)),
            operand: u32::from_le_bytes(raw[8..12].try_into().ok()?),
        };
        // A word that computes nothing writes to the reserved slot, and no register file has that slot.
        if word.dst == Reg::NONE && op.produces() {
            return None;
        }
        Some(word)
    }
}

/// One expression or plan, compiled for the register machine.
#[derive(Clone, Debug)]
pub struct Program {
    code: Vec<Word>,
    operands: Vec<Operand>,
    /// The size of the register file one activation needs. Known before anything runs, which is why
    /// register pressure is never a limit enforced mid-call.
    registers: u16,
    /// The value the program computes: the last one its instructions produced.
    result: Option<Reg>,
    /// What that register holds. Known before anything runs, which is what lets a repaint tell a table
    /// binding from a field binding without executing either — see
    /// [`Frame::render`](crate::execution::call::Frame::render).
    answer: Shape,
    /// Each `MEM.COLUMN` it projected, by the field it read — a plan's declared outputs.
    columns: Vec<(SymbolId, Reg)>,
    /// Where each word was declared, so a VM trap points at source text like an interpreter's does.
    locations: Vec<Loc>,
}

/// The walk's state at one program counter.
///
/// Three things and not one, because a branch has to reconcile all three and they fail for different
/// reasons. Cloning them per arm is what makes that possible: a branch's arms are each walked from the
/// state the branch began with, so neither can corrupt the other's check.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
struct Flow {
    /// The simulated stack: each entry's register and what shape lives there.
    stack: Vec<(Reg, Shape)>,
    /// What each slot a `LOG.BIND` named holds, in the order the names were first bound. Slot *numbers*
    /// would not survive a join; names do, because a slot belongs to the activation rather than to a path.
    slots: Vec<(SymbolId, Shape)>,
    /// The unit the plan stands on, once a `MEM.STAND` said so.
    ///
    /// Three states and not two, because a branch's arms may each stand somewhere and the join has to say
    /// honestly that it no longer knows. [`Split`](Standing::Split) is therefore the state in which a
    /// focus-bound instruction is refused: the *only* mistake a program counter can make that a register
    /// machine cannot see for itself is writing the row one path settled and the other did not.
    standing: Standing,
}

/// What the walk knows about the instance a plan stands on.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Standing {
    /// No `MEM.STAND` has run, so the focus is the one the caller handed the activation.
    #[default]
    Given,
    /// A `MEM.STAND` named this unit, and nothing has moved since.
    At(SymbolId),
    /// The arms of a branch ended on different rows. Writing here would mean whichever one ran.
    Split,
}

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

    /// The word at one program counter, or `None` past the end.
    pub fn word_at(&self, pc: usize) -> Option<Word> {
        self.code.get(pc).copied()
    }

    pub fn words(&self) -> &[Word] {
        &self.code
    }

    pub fn operand(&self, index: u32) -> Option<&Operand> {
        self.operands.get(index as usize)
    }

    pub fn operands(&self) -> &[Operand] {
        &self.operands
    }

    /// The declaration a program counter stood inside. A VM trap is only actionable if it can be traced to
    /// text, and the program is the only thing the VM holds.
    pub fn location(&self, pc: usize) -> &Loc {
        self.locations.get(pc).unwrap_or(&NO_LOC)
    }

    /// How many registers one activation needs.
    pub fn registers(&self) -> usize {
        self.registers as usize
    }

    /// The register holding the computed value, when the program computes one.
    pub fn result(&self) -> Option<Reg> {
        self.result
    }

    /// Whether the program's answer is a set of instances rather than one value.
    ///
    /// A table bound to a unit compiles to a bare `MEM.SCAN` and answers the set; a field bound element
    /// answers a value. The difference decides how the binding repaints, and the program already knows it.
    pub fn answers_set(&self) -> bool {
        self.answer == Shape::Set
    }

    /// Every projected column, by the field that was read. For a plan these are its declared outputs.
    pub fn columns(&self) -> &[(SymbolId, Reg)] {
        &self.columns
    }

    pub fn steps(&self) -> usize {
        self.code.len()
    }

    /// The canonical byte encoding of the code, twelve bytes per instruction.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.code.len() * Word::SIZE);
        for word in &self.code {
            out.extend_from_slice(&word.to_bytes());
        }
        out
    }

    /// Decode an encoding produced by [`Program::bytes`], refusing a bad word at the offset that holds it.
    ///
    /// The operand pool is deliberately not part of the encoding: it carries typed values, including
    /// [`Value`], and a program is rebuilt from the IR rather than loaded. This function exists so the
    /// word layout is a tested contract rather than a comment.
    pub fn decode(bytes: &[u8]) -> Result<Vec<Word>, Trap> {
        if bytes.len() % Word::SIZE != 0 {
            return Err(Trap::new(
                Kind::StaleImage,
                Loc::Whole,
                "PROGRAM",
                format!(
                    "{} bytes is not a whole number of {}-byte instructions",
                    bytes.len(),
                    Word::SIZE
                ),
            ));
        }
        bytes
            .chunks(Word::SIZE)
            .enumerate()
            .map(|(index, chunk)| {
                Word::from_bytes(chunk).ok_or_else(|| {
                    Trap::new(
                        Kind::StaleImage,
                        Loc::Whole,
                        "PROGRAM",
                        format!("instruction {index} is not a word this runtime can execute"),
                    )
                })
            })
            .collect()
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

/// The location of a program counter past the end of every recorded range.
///
/// A `static` rather than `Loc::Whole` at the call site because `location` hands back a reference and a
/// temporary made inside the body would not outlive it.
static NO_LOC: Loc = Loc::Whole;

/// The pool index every word that names nothing carries. Slot zero, established by [`Program::compile`].
const NO_OPERAND: u32 = 0;

/// What a register holds, as known while the program is being built.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shape {
    /// Anything: used where the image guarantees the shape by construction.
    Any,
    Scalar,
    Set,
    Column,
}

impl Shape {
    fn name(self) -> &'static str {
        match self {
            Shape::Any => "a value",
            Shape::Scalar => "a value",
            Shape::Set => "a set",
            Shape::Column => "a column",
        }
    }
}

fn bad(at: &Instr, detail: impl Into<String>) -> Trap {
    Trap::new(
        Kind::StaleImage,
        at.at.clone(),
        at.op.mnemonic(),
        detail.into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::definition::expression::BinOp;
    use crate::identity::{ObjId, fingerprint};

    fn instr(op: Op) -> Instr {
        Instr { op, at: Loc::Whole }
    }

    fn sym(path: &str) -> SymbolId {
        fingerprint(path)
    }

    /// `stock - reserved`, the shape every arithmetic program has: two pushes and one operator.
    fn arithmetic() -> Vec<Instr> {
        vec![
            instr(Op::Load(sym("shop.prop.product.stock"))),
            instr(Op::Load(sym("shop.prop.product.reserved"))),
            instr(Op::Binary(BinOp::Sub)),
        ]
    }

    #[test]
    fn a_word_survives_its_own_encoding() {
        // The layout is a contract only if the decoder is the encoder's inverse. Twelve bytes, no padding,
        // little-endian: the same program encodes identically on every host.
        let program = Program::compile(&arithmetic()).expect("a valid chain compiles");
        let bytes = program.bytes();
        assert_eq!(bytes.len(), program.steps() * Word::SIZE);
        assert_eq!(Program::decode(&bytes).unwrap(), program.words());
    }

    #[test]
    fn a_corrupt_program_is_refused_at_the_word_that_is_wrong() {
        let program = Program::compile(&arithmetic()).unwrap();
        let mut bytes = program.bytes();
        // A partial word: the stride is fixed, so a truncated buffer cannot be a program at all.
        bytes.truncate(Word::SIZE * 2 + 5);
        assert_eq!(
            Program::decode(&bytes).unwrap_err().detail,
            "29 bytes is not a whole number of 12-byte instructions"
        );
        let mut bytes = program.bytes();
        // An opcode the ISA does not name.
        bytes[0] = 99;
        assert_eq!(
            Program::decode(&bytes).unwrap_err().detail,
            "instruction 0 is not a word this runtime can execute"
        );
        let mut bytes = program.bytes();
        // The reserved byte must be zero, so a future field is never mistaken for an old one.
        bytes[1] = 1;
        assert!(Program::decode(&bytes).is_err());
    }

    #[test]
    fn a_producing_word_cannot_address_the_reserved_register() {
        let word = Word {
            op: Opcode::Load,
            dst: Reg::NONE,
            a: Reg::NONE,
            b: Reg::NONE,
            operand: 0,
        };
        assert_eq!(word.to_bytes()[0], Opcode::Load.tag());
        assert_eq!(
            Word::from_bytes(&word.to_bytes()),
            None,
            "a load with nowhere to put its value"
        );
        // The same word without the destination constraint decodes, so it was the register that was refused.
        let written = Word {
            dst: Reg::new(3),
            ..word
        };
        assert_eq!(Word::from_bytes(&written.to_bytes()), Some(written));
    }

    #[test]
    fn every_opcode_is_named_by_tag_and_by_mnemonic() {
        // The tag range is the encoder's, so a new opcode that `from_tag` does not know is caught here rather
        // than by a stored program that fails to load.
        for tag in Opcode::Pin.tag()..=Opcode::Members.tag() {
            let op = Opcode::from_tag(tag)
                .unwrap_or_else(|| panic!("tag {tag} is one this runtime emits"));
            assert_eq!(op.tag(), tag);
            assert!(op.mnemonic().contains('.'), "{}", op.mnemonic());
        }
        assert_eq!(Opcode::from_tag(0), None, "zero is not an opcode");
        assert_eq!(
            Opcode::from_tag(Opcode::Members.tag() + 1),
            None,
            "the set is closed: nothing beyond the last opcode is decodable"
        );
        // Only a value-producing word needs a destination, which is what the decoder asserts above.
        assert!(!Opcode::Guard.produces() && !Opcode::Commit.produces());
        assert!(Opcode::Follow.produces() && Opcode::Column.produces());
        // Six instructions exist because a body can state them. Four compute nothing, and the two that do are
        // the reads a body lives on: what a slot holds, and the row a rule named.
        assert!(
            !(Opcode::Bind.produces()
                || Opcode::Stand.produces()
                || Opcode::Branch.produces()
                || Opcode::Refuse.produces())
                && Opcode::Local.produces()
                && Opcode::Find.produces(),
            "a branch's targets live in the slots a value would use"
        );
    }

    #[test]
    fn registers_are_numbered_once_and_the_result_is_the_last_value() {
        let program = Program::compile(&arithmetic()).unwrap();
        assert_eq!(
            program.registers(),
            3,
            "nothing is reused, so every producer is unique"
        );
        assert_eq!(program.words()[2].dst, Reg::new(2));
        assert_eq!(program.words()[2].a, Reg::new(0));
        assert_eq!(program.words()[2].b, Reg::new(1));
        assert_eq!(program.result(), Some(Reg::new(2)));
        // An instruction that consumes the last value leaves the program with no answer to hand back.
        let mut code = arithmetic();
        code.push(instr(Op::Guard));
        let guarded = Program::compile(&code).unwrap();
        assert_eq!(
            guarded.result(),
            Some(Reg::new(2)),
            "the guard took the value, so the destination slot is what the VM reads back as empty"
        );
        assert_eq!(guarded.words()[3].dst, Reg::NONE);
        // A program that computes nothing at all says so.
        assert_eq!(
            Program::compile(&[instr(Op::Begin)]).unwrap().result(),
            None,
            "a frame opening is not a value"
        );
    }

    #[test]
    fn a_scan_inside_a_chain_records_the_set_it_narrows() {
        // `rel:bought`, `unit:purchase`, `purchase.total` — the order the dependency engine emits and the
        // reason a scan cannot mean "the whole unit" whenever a set is already in scope.
        let code = vec![
            instr(Op::Follow(sym("shop.rel.bought"))),
            instr(Op::Scan(sym("shop.unit.purchase"))),
        ];
        let program = Program::compile(&code).unwrap();
        assert_eq!(program.words()[0].dst, Reg::new(0));
        assert_eq!(
            program.words()[1].a,
            Reg::new(0),
            "the word names the followed set, so the VM decides nothing at run time"
        );
        // The same scan alone is a whole-unit read.
        let alone = Program::compile(&[instr(Op::Scan(sym("shop.unit.product")))]).unwrap();
        assert_eq!(alone.words()[0].a, Reg::NONE);
        // What the program answers is settled here too, which is how a repaint tells a table bound to a unit
        // from a field bound element without running either of them.
        assert!(program.answers_set() && alone.answers_set());
        let value = Program::compile(&arithmetic()).unwrap();
        assert!(
            !value.answers_set(),
            "two reads and a subtraction answer one value"
        );
    }

    #[test]
    fn a_program_the_encoder_cannot_make_is_refused_before_it_runs() {
        let column_without_a_set =
            Program::compile(&[instr(Op::Column(sym("shop.prop.product.price")))]).unwrap_err();
        assert_eq!(column_without_a_set.kind, Kind::StaleImage);
        assert_eq!(column_without_a_set.op, "MEM.COLUMN");
        assert!(
            column_without_a_set.detail.contains("no set is in scope"),
            "{}",
            column_without_a_set.detail
        );
        // A set is not a scalar: `MEM.STORE` writes one value, and the encoder knows the difference.
        let shaped_wrong = Program::compile(&[
            instr(Op::Scan(sym("shop.unit.product"))),
            instr(Op::Store(sym("shop.prop.product.stock"))),
        ])
        .unwrap_err();
        assert_eq!(shaped_wrong.op, "MEM.STORE");
        assert!(
            shaped_wrong.detail.contains("expected a value"),
            "{shaped_wrong}"
        );
        // An argument count the function's own arity forbids cannot be executed by either machine.
        let too_many = Program::compile(&[
            instr(Op::Constant(Value::Int(1))),
            instr(Op::Constant(Value::Int(2))),
            instr(Op::Apply {
                func: Func::Sum,
                args: 2,
            }),
        ])
        .unwrap_err();
        assert_eq!(too_many.op, "LOG.CALL");
        assert!(too_many.detail.contains("arity"), "{too_many}");
        // Nothing on the stack to consume.
        assert_eq!(
            Program::compile(&[instr(Op::Negate)]).unwrap_err().op,
            "LOG.NEG"
        );
    }

    #[test]
    fn a_variadic_call_carries_every_source_it_was_written_with() {
        // `coalesce(a, b)`: the two source slots of a word cannot hold a call with more arguments, which is
        // why the operand pool — and not the word — records them.
        let code = vec![
            instr(Op::Load(sym("shop.prop.product.price"))),
            instr(Op::Constant(Value::Int(0))),
            instr(Op::Apply {
                func: Func::Coalesce,
                args: 2,
            }),
        ];
        let program = Program::compile(&code).unwrap();
        let word = program.words()[2];
        assert_eq!(word.a, Reg::NONE, "the sources live in the operand");
        match program.operand(word.operand).unwrap() {
            Operand::Call { func, sources } => {
                assert_eq!(*func, Func::Coalesce);
                assert_eq!(
                    sources,
                    &[Reg::new(0), Reg::new(1)],
                    "in the order they were written"
                );
            }
            other => panic!("a call word must carry its call operand, got {other:?}"),
        }
    }

    #[test]
    fn each_operand_kind_is_reachable_by_index() {
        // One pool, one index per word: a fixed-size instruction is what lets the VM fetch without decoding.
        let code = vec![
            instr(Op::Pin(sym("shop.op.add_stock"))),
            instr(Op::Constant(Value::text("MUG-1"))),
            instr(Op::Check(sym("shop.cap.clerk"))),
            instr(Op::Verify(Observer::Constraint(sym(
                "shop.constraint.stock_covers_reservation",
            )))),
            instr(Op::Negate),
            instr(Op::Load(sym("shop.prop.product.stock"))),
            instr(Op::Constant(Value::Int(0))),
            instr(Op::Binary(BinOp::Ge)),
        ];
        let program = Program::compile(&code).unwrap();
        let kinds: Vec<_> = program
            .words()
            .iter()
            .map(|word| match program.operand(word.operand) {
                Some(Operand::None) => "none",
                Some(Operand::Symbol(_)) => "symbol",
                Some(Operand::Constant(_)) => "constant",
                Some(Operand::Binary(_)) => "binary",
                Some(Operand::Call { .. }) => "call",
                Some(Operand::Watch(_)) => "watch",
                None => "outside the pool",
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "symbol", "constant", "symbol", "watch", "none", "symbol", "constant", "binary"
            ]
        );
        assert!(
            program
                .words()
                .iter()
                .all(|word| program.operand(word.operand).is_some()),
            "no word points outside the pool"
        );
        assert_eq!(program.columns(), &[] as &[(SymbolId, Reg)]);
    }

    #[test]
    fn a_column_projection_is_recorded_as_a_declared_output() {
        let program = Program::compile(&[
            instr(Op::Scan(sym("shop.unit.product"))),
            instr(Op::Column(sym("shop.prop.product.sku"))),
            instr(Op::Column(sym("shop.prop.product.price"))),
        ])
        .unwrap();
        // Both columns project the same scan, which is why the set survives the first one.
        assert_eq!(
            program.columns(),
            &[
                (sym("shop.prop.product.sku"), Reg::new(1)),
                (sym("shop.prop.product.price"), Reg::new(2)),
            ]
        );
        assert_eq!(program.words()[1].a, program.words()[2].a);
        assert_eq!(
            program.result(),
            Some(Reg::new(2)),
            "the last thing computed is the answer"
        );
    }

    // ---- what a body adds: the checks `compile` exists to make ----

    fn stock() -> SymbolId {
        sym("shop.prop.product.stock")
    }

    fn product() -> SymbolId {
        sym("shop.unit.product")
    }

    fn row() -> SymbolId {
        sym("shop.local.row")
    }

    fn yes() -> Instr {
        instr(Op::Constant(Value::Bool(true)))
    }

    fn if_ready(to_else: u16, to_end: u16) -> Instr {
        instr(Op::Branch { to_else, to_end })
    }

    /// `if ready then stock := 7 else stock := 9 end` — each arm balanced, the join past both.
    fn balanced() -> Vec<Instr> {
        vec![
            yes(),
            if_ready(4, 6),
            instr(Op::Constant(Value::Int(7))),
            instr(Op::Store(stock())),
            instr(Op::Constant(Value::Int(9))),
            instr(Op::Store(stock())),
        ]
    }

    /// `depth` branches, each inside the previous one's `then` arm, each with both arms empty at the bottom.
    fn nested(depth: usize) -> Vec<Instr> {
        fn arms_of(code: &mut Vec<Instr>, depth: usize) {
            code.push(yes());
            let head = code.len();
            code.push(instr(Op::Begin));
            if depth > 1 {
                arms_of(code, depth - 1);
            }
            let join = code.len() as u16;
            code[head] = if_ready(join, join);
        }
        let mut code = Vec::new();
        arms_of(&mut code, depth);
        code
    }

    #[test]
    fn a_branch_carries_both_boundaries_in_the_slots_a_value_would_use() {
        let program = Program::compile(&balanced()).unwrap();
        let word = program.words()[1];
        assert_eq!(word.op, Opcode::Branch);
        assert_eq!(word.a, Reg::new(0), "the condition it consumed");
        assert_eq!(
            word.dst,
            Reg::new(4),
            "the else arm starts at instruction 4"
        );
        assert_eq!(
            word.b,
            Reg::new(6),
            "and both arms meet past the end of the code"
        );
        assert_eq!(word.operand, 0, "a branch needs nothing from the pool");
        // The targets are part of the twelve-byte layout, which is what a stored-and-reloaded program needs.
        assert_eq!(Program::decode(&program.bytes()).unwrap(), program.words());
        // Arms that do nothing are legal here and merely useless in a definition.
        let empty = vec![yes(), if_ready(2, 2)];
        assert_eq!(Program::compile(&empty).unwrap().steps(), 2);
    }

    #[test]
    fn an_arm_that_holds_a_value_is_refused_because_the_other_arm_never_got_it_a_register() {
        let mut code = balanced();
        // The `then` arm ends with two values on the stack instead of none.
        code[3] = instr(Op::Constant(Value::Int(8)));
        let trap = Program::compile(&code).unwrap_err();
        assert_eq!(trap.kind, Kind::StaleImage);
        assert_eq!(trap.op, "LOG.BRANCH");
        assert!(
            trap.detail.contains(
                "its then arm ends with 2 value(s) on the stack where the branch began with 0"
            ),
            "{}",
            trap.detail
        );
        assert!(
            trap.detail.contains("LOG.BIND"),
            "the message has to say what to do instead: {}",
            trap.detail
        );
        // The same rule on the other side, and it is stated per arm rather than as a difference between them:
        // two arms leaving one value each in two different registers is still unrepresentable.
        let mirrored = vec![
            yes(),
            if_ready(4, 7),
            instr(Op::Constant(Value::Int(7))),
            instr(Op::Store(stock())),
            instr(Op::Constant(Value::Int(9))),
            instr(Op::Constant(Value::Int(8))),
            instr(Op::Store(stock())),
        ];
        let trap = Program::compile(&mirrored).unwrap_err();
        assert!(
            trap.detail.contains("its else arm ends with 1 value(s)"),
            "{}",
            trap.detail
        );
    }

    #[test]
    fn two_arms_may_bind_one_slot_only_to_one_shape() {
        // The `then` arm holds a count in `row`; the `else` arm holds the whole product set there.
        let code = vec![
            yes(),
            if_ready(4, 6),
            instr(Op::Constant(Value::Int(2))),
            instr(Op::Bind(row())),
            instr(Op::Scan(product())),
            instr(Op::Bind(row())),
        ];
        let trap = Program::compile(&code).unwrap_err();
        assert_eq!(trap.op, "LOG.BRANCH");
        assert!(
            trap.detail
                .contains("holds a value in one arm and a set in the other"),
            "{}",
            trap.detail
        );
        // One arm binds and the other does not, which the join answers by retiring the name rather than by
        // refusing the branch: a body may well create a row in only one arm. The fault belongs to the
        // instruction that still asks for the name, and that is the guard the straight-line walk applies.
        let lopsided = vec![
            yes(),
            if_ready(4, 6),
            instr(Op::Scan(product())),
            instr(Op::Bind(row())),
            instr(Op::Constant(Value::Int(9))),
            instr(Op::Store(stock())),
            instr(Op::Local(row())),
        ];
        let trap = Program::compile(&lopsided).unwrap_err();
        assert_eq!(trap.op, "LOG.LOCAL");
        assert!(
            trap.detail.contains("no LOG.BIND has named"),
            "{}",
            trap.detail
        );
        // Both arms binding the same name to the same shape is the case a body is written for, and the
        // registers behind it differ — which is exactly why the check is about names.
        let same = vec![
            yes(),
            if_ready(4, 6),
            instr(Op::Scan(product())),
            instr(Op::Bind(row())),
            instr(Op::Scan(sym("shop.unit.purchase"))),
            instr(Op::Bind(row())),
        ];
        let program = Program::compile(&same).unwrap();
        // Each arm is allocated its own registers, so an arm that never runs still leaves numbers behind.
        assert_eq!(
            program.registers(),
            3,
            "the condition and one scan per arm, numbered once each"
        );
    }

    #[test]
    fn arms_that_stand_on_different_rows_move_the_refusal_to_the_write() {
        let mug = Value::Ref(ObjId::new(product(), 7));
        // One arm stands on the product it found; the other leaves the focus where the call put it, and a write
        // after the join cannot say which row it means. Refusing the *branch* would be wrong: it is the
        // instruction that needs the answer which is at fault, and a body that only reads after the join (or
        // writes inside each arm) is sound. `Standing::Split` is how the walk records that it no longer knows.
        let uneven = vec![
            yes(),
            if_ready(4, 6),
            instr(Op::Constant(mug.clone())),
            instr(Op::Stand(product())),
            instr(Op::Constant(Value::Int(1))),
            instr(Op::Store(stock())),
            instr(Op::Constant(Value::Int(2))),
            instr(Op::Store(stock())),
        ];
        let trap = Program::compile(&uneven).unwrap_err();
        assert_eq!(trap.op, "MEM.STORE");
        assert!(
            trap.detail
                .contains("left that on a different row in each arm"),
            "{}",
            trap.detail
        );
        // The same two arms, each doing its own write, meet cleanly at the join: nothing after it has to guess.
        let inside = vec![
            yes(),
            if_ready(6, 8),
            instr(Op::Constant(mug.clone())),
            instr(Op::Stand(product())),
            instr(Op::Constant(Value::Int(1))),
            instr(Op::Store(stock())),
            instr(Op::Constant(Value::Int(2))),
            instr(Op::Store(stock())),
        ];
        let program = Program::compile(&inside).unwrap();
        let standing = program.words()[3];
        assert_eq!(standing.a, Reg::new(1), "the reference it consumed");
        assert_eq!(standing.dst, Reg::NONE, "standing computes nothing");
        assert!(matches!(
            program.operand(standing.operand),
            Some(Operand::Symbol(id)) if *id == product()
        ));
    }

    #[test]
    fn a_focus_both_arms_reach_survives_the_join() {
        // Both arms end standing on the same unit, so a write after the join means one thing whichever path ran
        // — which is the whole test of the rule, and the reason the join compares rather than withdraws.
        let mug = Value::Ref(ObjId::new(product(), 7));
        let even = vec![
            yes(),
            if_ready(4, 6),
            instr(Op::Constant(mug.clone())),
            instr(Op::Stand(product())),
            instr(Op::Constant(mug.clone())),
            instr(Op::Stand(product())),
            instr(Op::Constant(Value::Int(3))),
            instr(Op::Store(stock())),
        ];
        let program = Program::compile(&even).unwrap();
        assert_eq!(program.words()[7].op, Opcode::Store);
        // Reading a field of the row both arms reached needs no restatement either: the focus crossed the join,
        // which is what lets a body find a row in an arm and then work on it.
        let reads = vec![
            yes(),
            if_ready(4, 6),
            instr(Op::Constant(mug.clone())),
            instr(Op::Stand(product())),
            instr(Op::Constant(mug)),
            instr(Op::Stand(product())),
            instr(Op::Load(stock())),
        ];
        assert_eq!(
            Program::compile(&reads).unwrap().words()[6].op,
            Opcode::Load
        );
    }

    #[test]
    fn a_target_must_be_forward_and_inside_the_branch_that_holds_it() {
        for (to_else, to_end) in [(0, 6), (4, 3), (4, 99), (9, 9)] {
            let mut code = balanced();
            code[1] = if_ready(to_else, to_end);
            let trap = Program::compile(&code).unwrap_err();
            assert_eq!(
                trap.kind,
                Kind::StaleImage,
                "{to_else}/{to_end} was accepted"
            );
            assert_eq!(trap.op, "LOG.BRANCH");
            assert!(
                trap.detail.contains("is not two arms"),
                "{to_else}/{to_end}: {}",
                trap.detail
            );
        }
        // An inner branch that reaches past the outer one's join is crossing rather than nested, and the
        // message names the arms it was measured against.
        let crossing = vec![
            yes(),
            if_ready(6, 8), // outer: then arm [2..6), else arm [6..8)
            yes(),
            if_ready(5, 9), // inner: stands at 4, inside an arm that ends at 6
            instr(Op::Constant(Value::Int(1))),
            instr(Op::Store(stock())),
            instr(Op::Constant(Value::Int(2))),
            instr(Op::Store(stock())),
        ];
        let trap = Program::compile(&crossing).unwrap_err();
        assert!(
            trap.detail
                .contains("inside the 2 instructions it belongs to"),
            "{}",
            trap.detail
        );
    }

    #[test]
    fn branches_nest_as_deep_as_a_body_can_state_and_no_deeper() {
        // The same bound the checker states as `UAR509`, so the artifact cannot out-argue the definition.
        Program::compile(&nested(MAX_DEPTH)).expect("a body may state this many ifs");
        let trap = Program::compile(&nested(MAX_DEPTH + 1)).unwrap_err();
        assert_eq!(trap.op, "LOG.BRANCH");
        assert!(trap.detail.contains("branches nest"), "{}", trap.detail);
        assert!(
            trap.detail.contains(&MAX_DEPTH.to_string()),
            "{}",
            trap.detail
        );
    }

    #[test]
    fn a_bound_slot_hands_back_the_shape_it_was_bound_with() {
        // `row` holds the scan's set, so a column may still be taken across it after the name was bound. If
        // `LOG.BIND` flattened its slot to "a value", this program would be refused for want of a set.
        let code = vec![
            instr(Op::Scan(product())),
            instr(Op::Bind(row())),
            instr(Op::Local(row())),
            instr(Op::Column(sym("shop.prop.product.sku"))),
        ];
        let program = Program::compile(&code).unwrap();
        assert_eq!(
            program.columns(),
            &[(sym("shop.prop.product.sku"), Reg::new(2))]
        );
        assert_eq!(program.words()[2].dst, Reg::new(1), "the read of the slot");
        assert!(Opcode::Local.produces());
        assert_eq!(
            program.result(),
            Some(Reg::new(2)),
            "the column taken across it is the answer"
        );
        // Reading a name nothing bound is the artifact fault it looks like.
        let trap = Program::compile(&[instr(Op::Local(row()))]).unwrap_err();
        assert_eq!(trap.op, "LOG.LOCAL");
        assert!(
            trap.detail.contains("no LOG.BIND has named"),
            "{}",
            trap.detail
        );
        // And binding nothing has nothing to name.
        let trap = Program::compile(&[instr(Op::Bind(row()))]).unwrap_err();
        assert_eq!(trap.op, "LOG.BIND");
        assert!(
            trap.detail.contains("the program has none"),
            "{}",
            trap.detail
        );
    }

    #[test]
    fn a_refusal_needs_no_operand_but_a_branch_needs_a_bool_shaped_one() {
        // `LOG.REFUSE` ends the call from the pool's literal alone, so it has no register at all.
        let code = vec![
            yes(),
            instr(Op::Refuse(Value::text("stock is already covered"))),
        ];
        let program = Program::compile(&code).unwrap();
        let word = program.words()[1];
        assert_eq!(word.a, Reg::NONE, "it reads nothing");
        assert_eq!(word.dst, Reg::NONE, "and writes nothing");
        assert!(matches!(
            program.operand(word.operand),
            Some(Operand::Constant(Value::Text(_)))
        ));
        // A branch's condition is consumed like a guard's: no value, and the register it needed is gone.
        let trap = Program::compile(&[if_ready(2, 2)]).unwrap_err();
        assert_eq!(trap.op, "LOG.BRANCH");
        assert!(
            trap.detail.contains("the program has none"),
            "{}",
            trap.detail
        );
    }

    #[test]
    fn a_find_consumes_the_set_it_searched() {
        // `find row from products where product.sku = "MUG-07"` — the scan, the key, the narrowing, then the
        // name it is kept under. Both operands are spent: the row a find answers is read again by the next
        // statement through its slot, and a set still on the stack would be a value only one arm of an `if`
        // left behind.
        let code = vec![
            instr(Op::Scan(product())),
            instr(Op::Constant(Value::text("MUG-07"))),
            instr(Op::Find(Some(sym("shop.prop.product.sku")))),
            instr(Op::Bind(row())),
        ];
        let program = Program::compile(&code).unwrap();
        let word = program.words()[2];
        assert_eq!(word.op, Opcode::Find);
        assert_eq!(word.a, Reg::new(0), "the set it searched");
        assert_eq!(word.b, Reg::new(1), "the value it searched for");
        assert_eq!(word.dst, Reg::new(2), "and the row it answered with");
        assert!(matches!(
            program.operand(word.operand),
            Some(Operand::Symbol(id)) if *id == sym("shop.prop.product.sku")
        ));
        assert_eq!(program.result(), Some(Reg::new(2)));
        // A find that states no rule searches the set alone, so it takes no key and names no field — the one
        // instruction whose operand slot legitimately holds nothing.
        let unruly = vec![instr(Op::Scan(product())), instr(Op::Find(None))];
        let program = Program::compile(&unruly).unwrap();
        let word = program.words()[1];
        assert_eq!(word.b, Reg::NONE, "it takes no key");
        assert_eq!(word.operand, NO_OPERAND, "and names no field");
        // Meeting no set is the artifact fault it looks like: the read was never declared.
        let trap = Program::compile(&[instr(Op::Find(None))]).unwrap_err();
        assert_eq!(trap.op, "MEM.FIND");
        assert!(
            trap.detail.contains("no set is in scope"),
            "{}",
            trap.detail
        );
        // And the set does not outlive the search, which is the difference between a body's step and a read
        // chain: a plan may project one scan at five fields, and a statement may not re-search a collection
        // it already narrowed to one row.
        let spent = vec![
            instr(Op::Scan(product())),
            instr(Op::Constant(Value::text("MUG-07"))),
            instr(Op::Find(Some(sym("shop.prop.product.sku")))),
            instr(Op::Column(sym("shop.prop.product.sku"))),
        ];
        let trap = Program::compile(&spent).unwrap_err();
        assert_eq!(trap.op, "MEM.COLUMN");
        assert!(
            trap.detail.contains("no set is in scope"),
            "{}",
            trap.detail
        );
    }
}
