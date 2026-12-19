//! The activation's own named slots: `LOG.BIND` and `LOG.LOCAL`.

use crate::diagnostic::Loc;
use crate::execution::regs::Cell;
use crate::execution::trap::{Kind, Trap};
use crate::identity::SymbolId;
use crate::value::Value;

use super::Frame;

impl<'a> Frame<'a> {
    /// `LOG.BIND` — name a cell so the rest of this activation can read it back.
    ///
    /// A stack slot cannot cross a branch: the two arms of an `if` are walked with different registers by
    /// [the checking pass](crate::execution::byte::Program::compile), so a value an arm wants to keep has to be
    /// named rather than left on the stack. A slot belongs to the activation, so both paths reach the same
    /// name — and rebinding it replaces what it holds, which is what a body that finds twice expects.
    ///
    /// The definition is consulted for one name and one only. A slot bound to a **declared output** of the
    /// operation is what `return` compiles to, and that cell is also the call's answer, so it is put on the
    /// receipt as a column — in declaration order, because the plan binds its outputs in the order the author
    /// wrote them. A body-local name never reaches the report: a name invented inside a body is not a fact
    /// about the call, and the store never sees any of it.
    pub fn bind(&mut self, local: SymbolId, cell: Cell, at: &Loc) -> Result<(), Trap> {
        if matches!(cell, Cell::Empty) {
            // Either the machine moved the value out already or the program was built wrong. Naming nothing
            // would make the next `LOG.LOCAL` answer absence, which is a plausible-looking data bug.
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "LOG.BIND",
                "it was handed nothing to name",
            ));
        }
        if self.depth == 0 && self.runtime.output(self.operation, local).is_some() {
            let rows = match &cell {
                Cell::Scalar(value) => vec![value.clone()],
                Cell::Set(objects) => objects.iter().copied().map(Value::Ref).collect(),
                Cell::Column { values, .. } => values.clone(),
                // Refused above: a slot is never handed nothing.
                Cell::Empty => Vec::new(),
            };
            self.report.columns.push((local, rows));
        }
        match self.locals.iter_mut().find(|(name, _)| *name == local) {
            Some(held) => held.1 = cell,
            None => self.locals.push((local, cell)),
        }
        Ok(())
    }

    /// `LOG.LOCAL` — a copy of what one of this activation's slots holds.
    ///
    /// Copied rather than moved because a body reads the same row more than once — `set row.count =
    /// (row.count + amount)` reads it twice — and a slot that emptied on the first read would turn the second
    /// into an engine fault.
    pub fn local(&self, local: SymbolId, at: &Loc) -> Result<Cell, Trap> {
        self.locals
            .iter()
            .find(|(name, _)| *name == local)
            .map(|(_, cell)| cell.clone())
            .ok_or_else(|| {
                Trap::new(
                    Kind::StaleImage,
                    at.clone(),
                    "LOG.LOCAL",
                    format!("nothing is bound to slot {local}"),
                )
            })
    }
}
