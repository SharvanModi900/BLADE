//! The register model — what a compiled instruction reads and writes.
//!
//! # Why registers, when the image is a stack program
//!
//! The artifact is written as pushes and pops because that is what an expression *is*: `stock - reserved`
//! is two fetches and an operator, and no author has to understand a calling convention to read the
//! dump. A machine wants something else. A stack slot is addressed by how many pushes have happened, so
//! reading it correctly depends on the path taken to it — which is precisely the kind of runtime
//! bookkeeping that turns one bad instruction into a wrong number instead of a refusal.
//!
//! So the engine keeps both. The image stays the stack-shaped artifact an author audits; a program
//! compiled for the VM names every value by a [`Reg`] that was assigned when the program was built, so
//! the VM's read of a value does not depend on what ran before it. The two views are provably the same
//! computation: [`crate::execution::interp`] and [`crate::execution::vm`] are run against each other over
//! every plan and entry in the shop example.
//!
//! # Consumed, not merely overwritten
//!
//! Most instructions *move* their operands: after `LOG.BIN -` has taken two registers, nothing should
//! still be able to read them. [`Registers::take`] leaves [`Cell::Empty`] behind, and reading an empty
//! register is a trap rather than a default. A register allocator bug therefore fails the call that
//! meets it instead of quietly producing an answer from a stale value — which is the difference between
//! a crash and a wrong invoice.

use crate::diagnostic::Loc;
use crate::execution::trap::{Kind, Trap};
use crate::identity::{ObjId, SymbolId};
use crate::value::{Type, Value};

/// One slot of a frame's register file. Numbered from zero, never reused within one activation.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Reg(pub u16);

impl Reg {
    pub const fn new(index: u16) -> Self {
        Reg(index)
    }

    /// The register an instruction that produces no value writes to. Reading it back is impossible — no
    /// register file has this slot — so a missing operand fails loudly instead of yielding a stale cell.
    pub const NONE: Reg = Reg(u16::MAX);

    pub const fn is_none(self) -> bool {
        self.0 == u16::MAX
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// What a register holds.
///
/// Three shapes and not one, because the difference between them is the difference between a correct
/// plan and a wrong one: `sum(bought.total)` applies to a *column* taken across a *set*, and an engine
/// that flattened both into a list of values could not tell `count(bought)` from `sum(bought)`. The
/// compiler already knew — the [`set` flag on a recorded access](crate::compiler::check::Access) is what
/// chose `MEM.COLUMN` over `MEM.LOAD` — and the register model is where that knowledge has to survive.
///
/// A column also keeps its declared element [`Type`]. That is not decoration: `sum` of no purchases is
/// zero *at the scale the property declares*, and an engine that had to infer the scale from the values
/// it happened to find would answer `0` where the definition demands `0.00` — the kind of difference
/// that only ever shows up in an empty case, in production.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum Cell {
    /// Nothing is here: never written, or already moved into an instruction that consumed it.
    ///
    /// This is also the `Default`, so [`Registers::take`] can empty a slot without a special case — and a
    /// cell that was never produced and a cell that was consumed are deliberately the same answer.
    #[default]
    Empty,
    /// One fact. `Value::Missing` is a legal scalar — it is what reading an absent optional yields.
    Scalar(Value),
    /// A set of instances, in the order the state graph gives them.
    Set(Vec<ObjId>),
    /// One field read across a set, aligned with the set that produced it.
    Column {
        field: SymbolId,
        /// The declared type of `field`, stripped of optionality: what a value of this column is.
        item: Type,
        values: Vec<Value>,
    },
}

impl Cell {
    /// The shape's name, for messages that must say what was met without echoing a whole collection.
    pub fn shape(&self) -> &'static str {
        match self {
            Cell::Empty => "empty",
            Cell::Scalar(value) => match value {
                Value::List(_) => "list",
                _ => "scalar",
            },
            Cell::Set(_) => "set",
            Cell::Column { .. } => "column",
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Cell::Empty)
    }

    pub fn scalar(&self) -> Option<&Value> {
        match self {
            Cell::Scalar(value) => Some(value),
            _ => None,
        }
    }

    pub fn objects(&self) -> Option<&[ObjId]> {
        match self {
            Cell::Set(items) => Some(items),
            _ => None,
        }
    }

    /// The values a collection carries, in order. A set of instances carries no values to read — taking a
    /// column is the instruction that turns instances into values, which is the whole reason the two
    /// shapes are kept apart.
    pub fn values(&self) -> Option<&[Value]> {
        match self {
            Cell::Column { values, .. } => Some(values),
            Cell::Scalar(Value::List(items)) => Some(items),
            _ => None,
        }
    }

    /// How many items the cell stands for, which is what `count`, `exists` and `len` answer.
    pub fn count(&self) -> usize {
        match self {
            Cell::Empty => 0,
            Cell::Scalar(Value::List(items)) => items.len(),
            Cell::Scalar(_) => 1,
            Cell::Set(items) => items.len(),
            Cell::Column { values, .. } => values.len(),
        }
    }

    /// The declared element type of a collection, or `None` for a shape that carries no values.
    pub fn item(&self) -> Option<&Type> {
        match self {
            Cell::Column { item, .. } => Some(item),
            _ => None,
        }
    }

    /// The single value this cell reduces to, for the scalar case of a function like `len(text)`.
    pub fn into_scalar(self) -> Option<Value> {
        match self {
            Cell::Scalar(value) => Some(value),
            _ => None,
        }
    }
}

/// One activation's register file.
#[derive(Clone, Debug, Default)]
pub struct Registers {
    cells: Vec<Cell>,
}

impl Registers {
    /// A file holding `count` slots, all empty. Sizes come from the compiled program, never from a guess.
    pub fn new(count: usize) -> Self {
        Registers {
            cells: vec![Cell::Empty; count],
        }
    }

    pub fn len(&self) -> usize {
        self.cells.len()
    }

    /// True when the file holds nothing, which for a register file of size zero is the honest answer.
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    pub fn get(&self, at: Reg) -> &Cell {
        self.cells.get(at.index()).unwrap_or(&Cell::Empty)
    }

    pub fn set(&mut self, at: Reg, cell: Cell) {
        if let Some(slot) = self.cells.get_mut(at.index()) {
            *slot = cell;
        }
    }

    /// Moves the value out, leaving the slot empty.
    pub fn take(&mut self, at: Reg) -> Cell {
        self.cells
            .get_mut(at.index())
            .map(std::mem::take)
            .unwrap_or(Cell::Empty)
    }

    /// Reads a scalar, refusing anything else. The location and mnemonic belong to the caller because a
    /// register holds no provenance of its own — only the instruction that wrote it does.
    pub fn read_scalar(&mut self, at: Reg, where_: &Loc, op: &'static str) -> Result<Value, Trap> {
        match self.take(at) {
            Cell::Scalar(value) => Ok(value),
            Cell::Empty => Err(Trap::new(
                Kind::TypeMismatch,
                where_.clone(),
                op,
                format!("r{} was already consumed", at.0),
            )),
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

    /// Reads a collection of instances, refusing a scalar.
    pub fn read_set(
        &mut self,
        at: Reg,
        where_: &Loc,
        op: &'static str,
    ) -> Result<Vec<ObjId>, Trap> {
        match self.take(at) {
            Cell::Set(items) => Ok(items),
            Cell::Empty => Err(Trap::new(
                Kind::TypeMismatch,
                where_.clone(),
                op,
                format!("r{} was already consumed", at.0),
            )),
            other => Err(Trap::new(
                Kind::TypeMismatch,
                where_.clone(),
                op,
                format!("r{} holds {} where a set was expected", at.0, other.shape()),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::Loc;
    use crate::identity::SymbolId;

    #[test]
    fn a_taken_register_cannot_be_read_again() {
        // This is the trap that makes the allocator's correctness observable. Without it, a register
        // handed out twice would keep its old value and the second reader would get a plausible number.
        let mut regs = Registers::new(2);
        regs.set(Reg::new(0), Cell::Scalar(Value::Int(7)));
        assert_eq!(
            regs.get(Reg::new(0)).scalar(),
            Some(&Value::Int(7)),
            "reading does not consume"
        );
        assert!(matches!(
            regs.take(Reg::new(0)),
            Cell::Scalar(Value::Int(7))
        ));
        let trap = regs
            .read_scalar(Reg::new(0), &Loc::Whole, "LOG.BIN")
            .unwrap_err();
        assert_eq!(trap.kind, Kind::TypeMismatch);
        assert!(trap.detail.contains("consumed"), "{}", trap.detail);
    }

    #[test]
    fn a_set_and_a_column_are_not_interchangeable() {
        // `count` accepts both shapes; `sum` must refuse the set, because summing instance identities is
        // not a business answer and the compiler would never have asked for one.
        let unit = SymbolId(0x0000_0000_0000_00aa);
        let field = SymbolId(0x0000_0000_0000_00bb);
        let set = Cell::Set(vec![ObjId::new(unit, 1), ObjId::new(unit, 2)]);
        let column = Cell::Column {
            field,
            item: Type::Decimal(2),
            values: vec![Value::Int(3), Value::Int(4)],
        };
        assert_eq!(set.count(), 2);
        assert_eq!(column.count(), 2);
        assert!(set.values().is_none());
        assert_eq!(
            column.values().map(<[Value]>::len),
            Some(2),
            "a column carries the values a set does not"
        );
        assert_eq!(set.shape(), "set");
        assert_eq!(column.shape(), "column");
        assert_eq!(
            column.item(),
            Some(&Type::Decimal(2)),
            "the column keeps the scale its property declared"
        );
        assert_eq!(
            set.item(),
            None,
            "instances have no element type to sum into"
        );
    }

    #[test]
    fn shapes_are_distinguished_in_messages() {
        assert_eq!(Cell::Empty.shape(), "empty");
        assert_eq!(Cell::Scalar(Value::Int(1)).shape(), "scalar");
        assert_eq!(
            Cell::Scalar(Value::List(vec![Value::Int(1)].into())).shape(),
            "list",
            "a list is not a scalar even when it is the only value in the register"
        );
    }

    #[test]
    fn an_out_of_range_register_is_empty_rather_than_wrong() {
        let regs = Registers::new(1);
        assert!(regs.get(Reg::new(9)).is_empty());
        // Writing past the end cannot grow the file behind the program's back: the count is the
        // allocator's promise, and silently exceeding it would make `Program::registers` a lie.
        let mut regs = regs;
        regs.set(Reg::new(9), Cell::Scalar(Value::Int(1)));
        assert_eq!(regs.len(), 1);
    }
}
