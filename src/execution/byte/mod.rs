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
use crate::dependency::Observer;
use crate::diagnostic::Loc;
use crate::execution::regs::Reg;
use crate::execution::trap::{Kind, Trap};
use crate::identity::SymbolId;
use crate::value::Value;

mod encode;
#[cfg(test)]
mod tests;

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
