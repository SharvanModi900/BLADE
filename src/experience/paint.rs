//! Presentation: what one answer looks like as text, and which way it leans.
//!
//! # The rules, stated once
//!
//! Until milestone 7 the execution engine held these rules in a private function documented as standing in for
//! an engine that did not exist yet, and every caller of a repaint — the text report, the JSON report, a test —
//! either reused that sentence or wrote its own. That is how one answer ends up spelled three ways. So the table
//! below is the whole of it, and a caller that wants a binding as text asks [`shows`] rather than matching on a
//! [`Cell`] of its own.
//!
//! | input | reads as |
//! |---|---|
//! | [`Cell::Empty`] | `nothing` |
//! | `Cell::Scalar(value)` | the value's own rendering |
//! | `Cell::Set(objects)` | `{n} row(s)` |
//! | `Cell::Column { values, .. }` | the values, joined `", "` |
//! | [`Shows::Label`] | the label, as declared |
//! | [`Shows::Single`] | that one cell, as above |
//! | [`Shows::Rows`] | each row's cell, joined `", "` |
//!
//! Two of these deserve a word. **`nothing` is not empty**: an empty cell is a fact about the state — the field
//! was never written — while [`Shows::Rows`] with no rows in it is a fact about the *write*, saying that this
//! repaint covers nothing. Printing the label there, as this build used to, made the two indistinguishable.
//! **`Cell::Set` answers a count and not a list**, because a table bound to a whole unit states one fact about
//! the table; listing its members would put the entire unit on a line to say how big it is.
//!
//! # Alignment is decided here too
//!
//! [`aligns`] answers which way a column leans, from the declared [`Type`](crate::value::Type) the cell carries
//! rather than from the text that came out of it: numbers right, so a column of amounts reads as a sum, and
//! everything else left. A layout may not guess this, and neither may a caller that wants a different answer —
//! one rule for what a number looks like is the reason this file exists at all.

use crate::execution::{Cell, Repaint, Shows};
use crate::experience::tree::Node;
use crate::identity::ObjId;
use crate::value::Value;

/// Which way a column's values sit against its own cell.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Alignment {
    /// Words, identities and counts: read from the left, where the eye starts.
    Left,
    /// Numbers: read from the right, so one column's magnitudes line up.
    Right,
}

/// How one cell reads as text.
pub fn cell(cell: &Cell) -> String {
    match cell {
        Cell::Empty => "nothing".to_string(),
        Cell::Scalar(value) => value.render(),
        Cell::Set(objects) => format!("{} row(s)", objects.len()),
        Cell::Column { values, .. } => join(values.iter().map(Value::render)),
    }
}

/// How one repaint reads as the body of a line.
///
/// The three shapes are the three things a binding can be asked to show, and no fourth case is invented for a
/// frame that has nothing to say: an empty [`Shows::Rows`] is an empty string, which the layout reports as the
/// row count it narrowed to rather than as a label that would look like an answer.
pub fn shows(repaint: &Repaint) -> String {
    match &repaint.shows {
        Shows::Label(label) => label.clone(),
        Shows::Single(one) => cell(one),
        Shows::Rows(rows) => join(rows.iter().map(|(_, one)| cell(one))),
    }
}

/// Which way the column this node draws leans.
///
/// A node that presents no rows has nothing to lean — a heading and a button are printed as labelled — and a
/// shape that carries no declared type is treated as text, because "I do not know this is a number" is an
/// ordinary sentence.
pub fn aligns(node: &Node, cell: &Cell) -> Alignment {
    if !node.presents() {
        return Alignment::Left;
    }
    match cell {
        // A column knows the declared type of its items, which is the only type question worth asking: the
        // values it holds may be empty, and an empty column of money is still money.
        Cell::Column { item, .. } if item.is_numeric() => Alignment::Right,
        Cell::Scalar(Value::Int(_) | Value::Decimal(_)) => Alignment::Right,
        // A set answers `2 row(s)`, which is a sentence about the table and reads from the left like one.
        _ => Alignment::Left,
    }
}

/// The values one cell answers, for a frame that has to draw them row by row.
///
/// A repaint shaped per row is the only shape with identities to name; [`Shows::Single`] answers one fact about
/// the whole collection and [`Shows::Label`] answers none.
pub fn rows(repaint: &Repaint) -> Option<&[(ObjId, Cell)]> {
    match &repaint.shows {
        Shows::Rows(rows) => Some(rows),
        _ => None,
    }
}

fn join(parts: impl Iterator<Item = String>) -> String {
    parts.collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::definition::ir::ElementKind;
    use crate::identity::SymbolId;
    use crate::value::Type;

    fn row(seq: u64) -> ObjId {
        ObjId::new(SymbolId(11), seq)
    }

    fn node(kind: ElementKind, binds: bool, unit: Option<SymbolId>) -> Node {
        Node {
            element: SymbolId(12),
            kind,
            label: "stock".to_string(),
            binds,
            writable: false,
            unit,
        }
    }

    fn repaint(shows: Shows) -> Repaint {
        Repaint {
            element: SymbolId(12),
            shows,
        }
    }

    #[test]
    fn every_cell_shape_has_exactly_one_reading() {
        // The four shapes the register model keeps apart, each said one way. `Empty` and an empty `Column` are
        // different facts and must not print alike.
        assert_eq!(cell(&Cell::Empty), "nothing");
        assert_eq!(cell(&Cell::Scalar(Value::Int(7))), "7");
        assert_eq!(cell(&Cell::Scalar(Value::text("MUG-1"))), "MUG-1");
        assert_eq!(cell(&Cell::Set(vec![row(1), row(2)])), "2 row(s)");
        assert_eq!(cell(&Cell::Set(Vec::new())), "0 row(s)");
        let column = Cell::Column {
            field: SymbolId(13),
            item: Type::Int,
            values: vec![Value::Int(7), Value::Int(0)],
        };
        assert_eq!(cell(&column), "7, 0");
    }

    #[test]
    fn a_repaint_says_what_the_execution_engine_used_to_print() {
        // The five lines `tests/execution.rs` asserted before the renderer existed, byte for byte: a table bound
        // to a unit, a money column, a text column, and a derived count twice over. The move changed which file
        // owns the rule, and that is all it was allowed to change.
        let money = Cell::Column {
            field: SymbolId(14),
            item: Type::decimal(2),
            values: vec![Value::decimal(1250, 2), Value::decimal(0, 2)],
        };
        let count = Cell::Column {
            field: SymbolId(15),
            item: Type::Int,
            values: vec![Value::Int(7), Value::Int(0)],
        };
        assert_eq!(shows(&repaint(Shows::Single(count))), "7, 0");
        let sku = Cell::Column {
            field: SymbolId(16),
            item: Type::text(None),
            values: vec![Value::text("MUG-1"), Value::text("CUP-2")],
        };
        assert_eq!(
            shows(&repaint(Shows::Single(Cell::Set(vec![row(1), row(2)])))),
            "2 row(s)"
        );
        assert_eq!(shows(&repaint(Shows::Single(money.clone()))), "12.50, 0.00");
        assert_eq!(shows(&repaint(Shows::Single(sku))), "MUG-1, CUP-2");
        let per_row = Shows::Rows(vec![
            (row(1), Cell::Scalar(Value::Int(7))),
            (row(2), Cell::Scalar(Value::Int(0))),
        ]);
        assert_eq!(shows(&repaint(per_row)), "7, 0");
        assert_eq!(
            shows(&repaint(Shows::Label("Products".to_string()))),
            "Products",
            "a heading shows the label the definition declared, and nothing else"
        );
        assert_eq!(
            shows(&repaint(Shows::Rows(Vec::new()))),
            "",
            "and a repaint that reached no row says so by saying nothing, not by printing a label"
        );
    }

    #[test]
    fn numbers_lean_right_because_they_are_declared_as_numbers() {
        // Decided from the declared type, so an empty column of money still leans the way money does.
        let field = node(ElementKind::Field, true, Some(SymbolId(11)));
        let empty_money = Cell::Column {
            field: SymbolId(14),
            item: Type::decimal(2),
            values: Vec::new(),
        };
        assert_eq!(aligns(&field, &empty_money), Alignment::Right);
        let words = Cell::Column {
            field: SymbolId(16),
            item: Type::text(None),
            values: vec![Value::text("MUG-1")],
        };
        assert_eq!(aligns(&field, &words), Alignment::Left);
        // A scalar carries no declared type, so its own shape is the only evidence available.
        assert_eq!(
            aligns(&field, &Cell::Scalar(Value::decimal(1250, 2))),
            Alignment::Right
        );
        assert_eq!(
            aligns(&field, &Cell::Scalar(Value::Bool(true))),
            Alignment::Left
        );
        // A table bound to a unit answers a count, and a heading answers a label: neither is a column of numbers.
        assert_eq!(
            aligns(
                &node(ElementKind::Table, true, Some(SymbolId(11))),
                &Cell::Set(vec![row(1)])
            ),
            Alignment::Left
        );
        assert_eq!(
            aligns(&node(ElementKind::Heading, false, None), &Cell::Empty),
            Alignment::Left,
            "a node that presents no rows has nothing to lean"
        );
    }

    #[test]
    fn only_a_per_row_repaint_has_row_identities_to_name() {
        let table = repaint(Shows::Single(Cell::Set(vec![row(1), row(2)])));
        assert!(rows(&table).is_none());
        let per_row = repaint(Shows::Rows(vec![(row(4), Cell::Empty)]));
        assert_eq!(
            rows(&per_row).expect("a repaint shaped per row").len(),
            1,
            "the row the answer belongs to travels with it"
        );
        assert!(rows(&per_row).is_some_and(|found| found[0].1 == Cell::Empty));
        assert!(rows(&repaint(Shows::Label("title".to_string()))).is_none());
    }
}
