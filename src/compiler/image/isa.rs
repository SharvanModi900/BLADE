//! UAR-ISA — the instruction set an execution image is written in.
//!
//! # Why an instruction set at all, when nothing runs yet
//!
//! Milestone 2 produces an artifact, and an artifact needs a stable form. Naming the operations now
//! fixes their meaning before three engines need them, and it forces the honest question early: what
//! can be decided from a declaration alone? The answer is *most of the frame* — who may call, what
//! must be true, what will be read, in what order the derived values must be rebuilt, which rules
//! have to hold again, and what the user is looking at when it is done. Only the mutation itself
//! needs a body, which is what milestone 8A added.
//!
//! # Families
//!
//! The eight families are the eight subsystems seen from below. An instruction belongs to exactly one,
//! so a plan can be read as "which engines this call touches" — which is also what the transaction
//! engine will use to size a write set and what the journal will record.
//!
//! | family | owns |
//! |---|---|
//! | `ID.*` | identity — the concepts a plan is allowed to name |
//! | `SEM.*` | semantic assertions on what the caller supplied |
//! | `MEM.*` | authoritative state: instances and their fields |
//! | `GR.*` | the relationship graph: edges and traversals |
//! | `LOG.*` | pure evaluation of one declared expression |
//! | `CAP.*` | authority: whether this caller may run this plan |
//! | `TX.*` | the transaction: its frame, its recomputation, its verdict |
//! | `UI.*` | what the change does to a screen |
//!
//! # Operands are identities, never names
//!
//! Every operand is a [`SymbolId`] or a literal. Nothing in an image is resolved at execution time, so
//! renaming a property in the source cannot half-update a compiled plan — the plan simply no longer
//! matches the definition it came from, which is what the image format and app version exist to detect.

//! # The named instruction set, and where this one differs
//!
//! The architecture names an initial instruction set explicitly. Those names are honoured here, with
//! three differences, each of which is a decision rather than an omission:
//!
//! | named there | here | why |
//! |---|---|---|
//! | `ID.RESOLVE` | *not implemented* | Resolution turns a name into an identity. This ISA forbids that at execution time — every operand is already a [`SymbolId`] — so a resolve instruction would undo the guarantee the artifact rests on. `ID.PIN` is what remains once names are gone: it records which concepts a plan may name, so a definition that has since changed is detected instead of mis-executed. |
//! | `LOG.EQ`, `LOG.GT`, `LOG.AND`, `LOG.OR` | `LOG.BIN <op>` | The comparison and conjunction operators are one opcode carrying a typed [`BinOp`] operand. Spelling them out would add an opcode per operator while the operator set is still closed and enumerable in one place. |
//! | `MEM.ALLOC`, `MEM.SNAPSHOT`, `GR.QUERY`, `TX.READ`, `TX.WRITE`, `TX.VALIDATE`, `TX.ABORT`, `CAP.RESOLVE`, `CAP.INVOKE`, `SEM.TYPE_OF`, `SEM.RELATION`, `SEM.CONSTRAINT`, `UI.CREATE`, `UI.BIND`, `UI.LAYOUT`, `UI.UPDATE`, `UI.REMOVE` | *not implemented* | Each is decided where its answer is known, and for most of these that is above the instruction stream: allocation and snapshots are what the memory engine offers a host, a write set with its validation and its abort are the transaction engine's sitting over the store precisely so that no activation can choose durability — milestone 5 emitted `TX.BEGIN`, `TX.GUARD`, `TX.RECOMPUTE`, `TX.VERIFY` and `TX.COMMIT` and stopped there — a graph walk is already spelled out by the operands `MEM.EDGE` and `MEM.SCAN` carry, capability resolution belongs to the lifecycle engine and the UI construction family to the experience engine. Declaring an opcode nothing can execute would be a promise with no test behind it, which is the same reason `MEM.STORE` stayed unemitted in the milestone 2 image. |
//! | *not named there* | `MEM.FIND` | A body's `find` needs it and nothing else in the set can do its job. A plan may only read and project; selecting one instance out of a collection has to hand back something addressable — an identity, not a value — so it belongs to `MEM.*` beside `MEM.SCAN`, and it is the only instruction whose operand may be absent. |
//! | *not named there* | `MEM.MEMBERS` | Milestone 8A's shop example is what asked for it. A body's `find` states the collection it searches, while `MEM.SCAN` answers for the chain a path forms, and one instruction that silently meant both made a command that had read a relation first search the rows that read reached rather than the table the author named. |
//!
//! `LOG.BRANCH` was absent until milestone 8, and it is absent for a reason worth stating: nothing in a
//! *declaration* can branch. A derived value, a constraint and a binding are each one pure expression
//! over a closed value domain, and `and`/`or` are total there rather than short-circuiting (absence
//! propagates as `Value::Missing`, so a dead branch is not what keeps evaluation safe). The instruction
//! therefore arrives with the statement language rather than with the expression language, and it
//! arrives as [`Op::Branch`], which names **both** arm boundaries rather than a single jump target.
//!
//! That choice is what keeps control flow structured. A body's `if` compiles to one branch word carrying
//! the start of the else arm and the join after both arms, so `Program::compile` can check the merge —
//! equal stack, equal locals, equal focus — and there is no backward target in the language for a loop to
//! exist. An opcode carrying one free target would have bought the same expressiveness and lost the check.
//!
//! Two renames were made to match the named set exactly, before any artifact had ever been persisted —
//! so no stored image carries the old spellings: `CAP.GATE` is `CAP.CHECK`, and `GR.CUT` is `GR.UNLINK`.

use std::fmt;

use crate::definition::expression::{BinOp, Func};
use crate::definition::ir::ApplicationIr;
use crate::dependency::Observer;
use crate::diagnostic::Loc;
use crate::identity::SymbolId;
use crate::value::Value;

/// One of the eight instruction families.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Family {
    Identity,
    Semantic,
    Memory,
    Graph,
    Logic,
    Capability,
    Transaction,
    Interface,
}

impl Family {
    pub fn as_str(self) -> &'static str {
        match self {
            Family::Identity => "ID",
            Family::Semantic => "SEM",
            Family::Memory => "MEM",
            Family::Graph => "GR",
            Family::Logic => "LOG",
            Family::Capability => "CAP",
            Family::Transaction => "TX",
            Family::Interface => "UI",
        }
    }
}

/// One instruction. The operand is part of the variant so that a plan cannot hold an instruction
/// whose operand kind does not match its opcode.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Op {
    // ---- ID.* ----
    /// Pin one concept into the plan's identity closure.
    ///
    /// A plan names a finite set of concepts, and naming it explicitly is what lets a runtime refuse
    /// an image built against a definition that has since changed, instead of mis-executing a stale
    /// operand as whatever now occupies that slot.
    Pin(SymbolId),
    // ---- SEM.* ----
    /// The supplied argument must be assignable to the type the signature declared.
    Match(SymbolId),
    /// A required argument must be present. Absence is an error, never a default.
    Demand(SymbolId),
    // ---- MEM.* ----
    /// Push a supplied argument.
    Argument(SymbolId),
    /// Push one stored field of the instance the plan stands on.
    Load(SymbolId),
    /// Push an attribute of the edge the plan stands on.
    Edge(SymbolId),
    /// Push one column across a set.
    Column(SymbolId),
    /// Push the membership of a unit, narrowed to the set already in scope when that set holds instances of
    /// the same unit.
    Scan(SymbolId),
    /// Push the whole membership of a unit, narrowed by nothing.
    ///
    /// `MEM.SCAN` continues a read chain: a path that reaches `rel:purchase_line` and then asks for
    /// `unit:line` means the lines the chain arrived at, so the set in scope is what it must search. A body's
    /// `find product as row` states no chain — it names the product table — and a scan that inherited whatever
    /// set the plan's declared reads had left standing would search the rows some *other* path reached, which
    /// is a refusal no author wrote. This is what a statement's own root emits, so the collection a body
    /// searches is the one the author named.
    Members(SymbolId),
    /// Narrow a set to the one instance holding a given value, and push a reference to it.
    ///
    /// This is what a body's `find` compiles to, and it exists because nothing else in the set does the job:
    /// every other instruction either answers a whole collection (`MEM.SCAN`, `GR.FOLLOW`) or one cell of an
    /// instance already named (`MEM.LOAD`), and a selection over a column would have to be a value the machine
    /// could put back into the graph. `None` states no rule, which the engine answers only when the set holds
    /// exactly one instance — no match and many matches are both refusals, since a `find` that quietly bound
    /// the wrong row would make every statement after it a statement about the wrong row.
    ///
    /// Both operands are **consumed**, which `MEM.COLUMN` is not. The statement searches once and keeps one
    /// answer; the collection it searched has no further use, and a set left on the stack would be a value one
    /// arm of an `if` produced and the other did not.
    Find(Option<SymbolId>),
    /// Write one field of the instance the plan stands on. A body's `set`, and its `unset` by writing
    /// `MISSING`.
    Store(SymbolId),
    /// Create an instance. A body's `create`.
    Create(SymbolId),
    /// Delete an instance. A body's `erase`.
    Drop(SymbolId),
    /// Make the instance on the stack the one the plan stands on. A body's `set`, `unset` and any read of a
    /// field off a name it bound.
    ///
    /// Every other write is focus-bound — `MEM.STORE` writes the field of *this* instance — so a body that
    /// found or created an instance has to say so before it can write to it. Naming the unit here is what
    /// lets [`Program::compile`](crate::execution::byte::Program::compile) refuse a branch whose two arms end
    /// standing on different units, which is the only way this instruction could otherwise be wrong.
    Stand(SymbolId),
    // ---- GR.* ----
    /// Traverse a relation to the set it reaches.
    Follow(SymbolId),
    /// Add an edge. A body's `link`.
    Link(SymbolId),
    /// Remove an edge. A body's `unlink`.
    Unlink(SymbolId),
    // ---- LOG.* ----
    /// Push a literal.
    Constant(Value),
    Negate,
    Not,
    /// Apply a binary operator to the two values on the stack.
    Binary(BinOp),
    /// Apply one function of the closed set to exactly `args` values.
    ///
    /// The count is part of the instruction rather than derived from [`Func::arity`] because several
    /// functions take a variable number of arguments. A push-then-apply program in which the apply does
    /// not say how many values it consumes is not executable: the engine would have to guess where the
    /// call ends, which is a decision the compiler knew and threw away.
    Apply {
        func: Func,
        args: u16,
    },
    /// Index into a collection.
    At,
    /// Name the value on the stack as one of this activation's slots.
    ///
    /// Expressions chain through the stack; a *body* has to hold a found row while it creates another, then
    /// link the two. A slot is named by identity rather than by position, so a branch arm that binds one
    /// leaves nothing for the other arm to wonder about — see [`Op::Local`].
    Bind(SymbolId),
    /// Push what one of this activation's slots holds.
    Local(SymbolId),
    /// Run the then arm, the else arm, or neither, by moving the program counter.
    ///
    /// `to_else` is the first instruction of the else arm and `to_end` the instruction after both arms, so
    /// the word states where the arms meet instead of leaving a merge for an engine to guess. Both are
    /// forward targets; the checking pass that builds the program is what proves it.
    Branch {
        to_else: u16,
        to_end: u16,
    },
    /// Refuse the call with the reason the author wrote.
    ///
    /// This is `TX.GUARD` seen from the other side: a guard refuses because a *declared* precondition came
    /// out false, and this refuses because a statement said so. Both answer the caller with
    /// [`EXEC_GUARD_FAILED`](crate::diagnostic::code::EXEC_GUARD_FAILED), because what the caller may do
    /// about either is the same — change the call.
    Refuse(Value),
    // ---- CAP.* ----
    /// Refuse the call unless the caller holds this capability.
    Check(SymbolId),
    // ---- TX.* ----
    /// Open the transaction frame. Only a command has one.
    Begin,
    /// Abort unless the value on the stack is true.
    Guard,
    /// Recompute one derivation, after everything it waits for.
    Recompute(Observer),
    /// Re-verify one constraint against the state as it will be committed.
    Verify(Observer),
    /// Commit, or fail: the write set is validated here.
    Commit,
    // ---- UI.* ----
    /// Mark one binding as needing a repaint.
    Render(Observer),
}

impl Op {
    pub fn family(&self) -> Family {
        match self {
            Op::Pin(_) => Family::Identity,
            Op::Match(_) | Op::Demand(_) => Family::Semantic,
            Op::Argument(_)
            | Op::Load(_)
            | Op::Edge(_)
            | Op::Column(_)
            | Op::Scan(_)
            | Op::Members(_)
            | Op::Find(_)
            | Op::Store(_)
            | Op::Create(_)
            | Op::Drop(_)
            | Op::Stand(_) => Family::Memory,
            Op::Follow(_) | Op::Link(_) | Op::Unlink(_) => Family::Graph,
            Op::Constant(_)
            | Op::Negate
            | Op::Not
            | Op::Binary(_)
            | Op::Apply { .. }
            | Op::At
            | Op::Bind(_)
            | Op::Local(_)
            | Op::Branch { .. }
            | Op::Refuse(_) => Family::Logic,
            Op::Check(_) => Family::Capability,
            Op::Begin | Op::Guard | Op::Recompute(_) | Op::Verify(_) | Op::Commit => {
                Family::Transaction
            }
            Op::Render(_) => Family::Interface,
        }
    }

    /// The canonical mnemonic, as it appears in a dump and in any future binary encoding.
    pub fn mnemonic(&self) -> &'static str {
        match self {
            Op::Pin(_) => "ID.PIN",
            Op::Match(_) => "SEM.MATCH",
            Op::Demand(_) => "SEM.DEMAND",
            Op::Argument(_) => "MEM.ARG",
            Op::Load(_) => "MEM.LOAD",
            Op::Edge(_) => "MEM.EDGE",
            Op::Column(_) => "MEM.COLUMN",
            Op::Scan(_) => "MEM.SCAN",
            Op::Members(_) => "MEM.MEMBERS",
            Op::Find(_) => "MEM.FIND",
            Op::Store(_) => "MEM.STORE",
            Op::Create(_) => "MEM.CREATE",
            Op::Drop(_) => "MEM.DROP",
            Op::Stand(_) => "MEM.STAND",
            Op::Follow(_) => "GR.FOLLOW",
            Op::Link(_) => "GR.LINK",
            Op::Unlink(_) => "GR.UNLINK",
            Op::Constant(_) => "LOG.CONST",
            Op::Negate => "LOG.NEG",
            Op::Not => "LOG.NOT",
            Op::Binary(_) => "LOG.BIN",
            // The family table names the opcode only; the operand and the argument count are added by
            // the `Display` impl, which is the one place that has a formatter to write them into.
            Op::Apply { .. } => "LOG.CALL",
            Op::At => "LOG.AT",
            Op::Bind(_) => "LOG.BIND",
            Op::Local(_) => "LOG.LOCAL",
            Op::Branch { .. } => "LOG.BRANCH",
            Op::Refuse(_) => "LOG.REFUSE",
            Op::Check(_) => "CAP.CHECK",
            Op::Begin => "TX.BEGIN",
            Op::Guard => "TX.GUARD",
            Op::Recompute(_) => "TX.RECOMPUTE",
            Op::Verify(_) => "TX.VERIFY",
            Op::Commit => "TX.COMMIT",
            Op::Render(_) => "UI.RENDER",
        }
    }

    /// The concept this instruction names, if it names one.
    ///
    /// Everything here is a declared concept except `LOG.BIND` and `LOG.LOCAL`, which name one of the
    /// activation's own slots: interned so a dump can show which slot an instruction means, and never
    /// declared, because a local belongs to one call rather than to the definition. A reader checking the
    /// closure against the declarations must therefore expect those two paths to come from the interning
    /// table rather than from a declaration.
    pub fn target(&self) -> Option<SymbolId> {
        match self {
            Op::Pin(id)
            | Op::Match(id)
            | Op::Demand(id)
            | Op::Argument(id)
            | Op::Load(id)
            | Op::Edge(id)
            | Op::Column(id)
            | Op::Scan(id)
            | Op::Members(id)
            | Op::Store(id)
            | Op::Create(id)
            | Op::Drop(id)
            | Op::Stand(id)
            | Op::Follow(id)
            | Op::Link(id)
            | Op::Unlink(id)
            | Op::Bind(id)
            | Op::Local(id)
            | Op::Check(id) => Some(*id),
            Op::Recompute(observer) | Op::Verify(observer) | Op::Render(observer) => {
                Some(observer.symbol())
            }
            // A find without a rule names no concept at all, so it prints as the bare mnemonic.
            Op::Find(field) => *field,
            Op::Constant(_)
            | Op::Negate
            | Op::Not
            | Op::Binary(_)
            | Op::Apply { .. }
            | Op::At
            | Op::Branch { .. }
            | Op::Refuse(_)
            | Op::Begin
            | Op::Guard
            | Op::Commit => None,
        }
    }

    /// Whether the instruction leaves a value on the stack.
    ///
    /// The claim [`Opcode::produces`](crate::execution::byte::Opcode::produces) makes about the encoded word,
    /// stated on the unencoded instruction so that both the register allocator and the optimizer can read it: an
    /// instruction that computes nothing may not name a destination, and a sequence the pass retires instructions
    /// from has to keep its last producer in place or it would silently change what the call answers.
    pub fn produces(&self) -> bool {
        matches!(
            self,
            Op::Argument(_)
                | Op::Load(_)
                | Op::Edge(_)
                | Op::Column(_)
                | Op::Scan(_)
                | Op::Members(_)
                | Op::Find(_)
                | Op::Follow(_)
                | Op::Create(_)
                | Op::Constant(_)
                | Op::Negate
                | Op::Not
                | Op::Binary(_)
                | Op::Apply { .. }
                | Op::At
                | Op::Local(_)
        )
    }
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Op::Constant(value) => write!(f, "LOG.CONST {value}"),
            Op::Binary(op) => write!(f, "LOG.BIN {}", op.as_str()),
            Op::Apply { func, args } => write!(f, "LOG.CALL {}/{}", func.name(), args),
            // A branch prints the two boundaries it carries, because they are the whole of what it means:
            // without them a dump line says "there is an `if` here" and nothing more.
            Op::Branch { to_else, to_end } => {
                write!(f, "LOG.BRANCH else {to_else} join {to_end}")
            }
            Op::Refuse(reason) => write!(f, "LOG.REFUSE {reason}"),
            other => write!(f, "{}", other.mnemonic()),
        }
    }
}

/// One instruction with the declaration that produced it, so a dump line can always be traced back
/// to text an author wrote and a diagnostic can point at it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Instr {
    pub op: Op,
    pub at: Loc,
}

impl Instr {
    /// As it prints, with concepts named by canonical path.
    pub fn text(&self, ir: &ApplicationIr) -> String {
        let head = self.op.to_string();
        match self.op.target() {
            Some(id) => format!("{head:<16} {}", ir.symbol_path(id)),
            None => head,
        }
    }
}
