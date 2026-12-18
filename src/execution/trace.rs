//! What one activation asked the state, kept in the order it asked.
//!
//! # Why the engine records this at all
//!
//! [`Host`] answers a read and forgets it, which is right for a host and fatal for a commit: a write set that
//! cannot say what it was reasoned from can only be committed on trust. So the *activation layer* — the place
//! that already charges a budget for every read and refuses every field the operation did not declare — writes
//! down what the state answered. This file is that record, in the execution engine's own vocabulary: a focus, a
//! symbol, a value. Nothing here mentions versions, read sets or conflicts, because the interpreter must not
//! know what will be done with the list.
//!
//! # Why it stops here
//!
//! The transcript is *facts*, and the [`ReadSet`](crate::transaction::ReadSet) that a commit is validated
//! against is a *decision's input*: deduplicated, digested where a set was returned, and separated into what the
//! graph answered and what a rule concluded. Turning one into the other needs the identity space's digest
//! routine and the schema's declaration paths, both of which belong to other subsystems. So the conversion lives
//! in the transaction engine ([`ReadSet::absorb`](crate::transaction::ReadSet::absorb)) and this file keeps to
//! the single promise the transaction engine needs: **every read the activation made is here, and nothing that
//! was not a read is.**
//!
//! The two markers are the exception, and they are here because only the engine sees them: [`Trace::Began`] and
//! [`Trace::Decided`] say the plan retired `TX.BEGIN` and `TX.COMMIT`, which is how a coordinator tells whether
//! the write set it is holding was bracketed as one transaction.
//!
//! # One recorded read, two uses
//!
//! Milestone 6 gave the same list a second consumer. A cached derived answer expires when the facts it was
//! computed from move, and the facts it was computed from are exactly the events between the moment its
//! derivation started and the moment it answered — so [`Trace::basis`] projects an event into the
//! [`Part`] a [`Basis`](crate::dependency::Basis) holds. It is a projection and not a
//! copy: the transcript stays the one record of what the call read, and a cache entry borrows its expiry
//! condition from it. Nothing is recorded twice, which is the whole reason a cache can be trusted to agree with
//! a conflict check about what the activation actually read.
//!
//! Two events have no basis part, and each absence is a rule rather than an omission. A derived cell is not a
//! fact a cached answer may stand on — it is the answer another derivation gave, which is the thing being
//! cached — and a `Focus::Whole` read answers a question about a set rather than about the instance being
//! asked about, so pinning an expiry to it would expire one instance's answer on another's membership.
//!
//! [`Host`]: crate::execution::Host

use crate::dependency::Part;
use crate::identity::{ObjId, SymbolId};
use crate::value::Value;

use super::Focus;

/// One event an activation left in its transcript.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Trace {
    /// [`Host::field`](super::Host::field), or the value a derivation computed. `derived` separates the two, and
    /// the difference is not cosmetic: an authoritative cell is re-read and compared at commit, a derived answer
    /// is validated through the cells it was computed from, and an instruction may not write one at all.
    ///
    /// `saw` is `None` when the state refused to answer — no such instance, an edge that is not there. That
    /// refusal is a fact the activation reasoned from (a create-after-delete check is exactly this) and is
    /// recorded as such rather than dropped.
    Cell {
        focus: Focus,
        field: SymbolId,
        saw: Option<Value>,
        derived: bool,
    },
    /// [`Host::exists`](super::Host::exists). Kept apart from a cell because an instance with every optional
    /// field absent still exists, and a collision on existence is its own kind of lost update.
    Exists { obj: ObjId, saw: bool },
    /// [`Host::members`](super::Host::members) — the instances of a unit, as the state listed them. A `MEM.SCAN`
    /// narrowed to an ambient set records the *un-narrowed* answer: the narrowing is reasoning about the state,
    /// and it is the state a later transaction has to agree with.
    Members {
        unit: SymbolId,
        ids: Vec<ObjId>,
        derived: bool,
    },
    /// [`Host::reach`](super::Host::reach) — one hop from one instance, or a relation's whole far side.
    Reach {
        from: Option<ObjId>,
        relation: SymbolId,
        ids: Vec<ObjId>,
        derived: bool,
    },
    /// [`Host::edges`](super::Host::edges) — every edge of a relation, with both ends.
    Edges {
        relation: SymbolId,
        ends: Vec<(ObjId, ObjId)>,
    },
    /// `TX.BEGIN` retired. Only a command's plan has this instruction, which is why its presence tells a
    /// coordinator that the write set was opened as a transaction.
    Began,
    /// `TX.COMMIT` retired: the activation reached its decision point with every gate passed.
    Decided,
}

impl Trace {
    /// A cell the graph answered.
    pub fn field(focus: Focus, field: SymbolId, saw: Option<Value>) -> Self {
        Trace::Cell {
            focus,
            field,
            saw,
            derived: false,
        }
    }

    /// A cell a derivation computed.
    pub fn computed(focus: Focus, field: SymbolId, saw: Value) -> Self {
        Trace::Cell {
            focus,
            field,
            saw: Some(saw),
            derived: true,
        }
    }

    pub fn members(unit: SymbolId, ids: Vec<ObjId>) -> Self {
        Trace::Members {
            unit,
            ids,
            derived: false,
        }
    }

    pub fn reach(from: Option<ObjId>, relation: SymbolId, ids: Vec<ObjId>) -> Self {
        Trace::Reach {
            from,
            relation,
            ids,
            derived: false,
        }
    }

    /// Whether this event is a transaction marker rather than an answer from the state. Markers are counted
    /// separately, because a report that says "the call read 40 facts" must not include the two instructions
    /// that bracketed them.
    pub fn is_mark(&self) -> bool {
        matches!(self, Trace::Began | Trace::Decided)
    }

    /// The authoritative fact this event recorded, in the shape a cached answer's
    /// [`Basis`](crate::dependency::Basis) expires against, or `None` for an event that is not one.
    ///
    /// Two kinds of event are refused, both deliberately. A cell a derivation *computed* is not a fact the
    /// state holds — nothing stores it, so nothing can be re-read to check it — and an answer is validated
    /// through the cells under it, which are in the same window of the transcript. The markers are not reads.
    /// A cell's focus decides which part it becomes, because a field of an instance and an attribute of an edge
    /// are facts about different things, and keying the second by one of its ends would let two relations
    /// joining one pair each believe they hold the other's value.
    pub fn basis(&self) -> Option<Part> {
        match self {
            Trace::Cell {
                focus,
                field,
                saw,
                derived,
            } => {
                if *derived {
                    return None;
                }
                match *focus {
                    Focus::Instance(obj) => Some(Part::cell(*field, obj, saw.clone())),
                    // The relation travels with the pair: the state a basis is re-asked of holds no
                    // definition, so it needs all three to find the edge again.
                    Focus::Edge { relation, from, to } => {
                        Some(Part::attribute(*field, relation, from, to, saw.clone()))
                    }
                    // `Frame::owns` refuses a stored field at the whole-unit focus, so no authoritative cell
                    // read is ever recorded there. Refusing rather than guessing which row was meant is the
                    // house rule: a basis part with the wrong subject would serve an answer past its expiry.
                    Focus::Whole => None,
                }
            }
            Trace::Exists { obj, saw } => Some(Part::exists(*obj, *saw)),
            // `derived` says which region a *conflict* over this set is reported against, not whether the state
            // answered it, so both spellings of a membership or reach fact belong in a basis.
            Trace::Members { unit, ids, .. } => Some(Part::members(*unit, ids.clone())),
            Trace::Reach {
                from,
                relation,
                ids,
                ..
            } => Some(Part::reach(*relation, *from, ids.clone())),
            Trace::Edges { relation, ends } => Some(Part::edges(*relation, ends.clone())),
            Trace::Began | Trace::Decided => None,
        }
    }

    /// How many instances this event names. Used by a report that has to say what a call cost without printing
    /// a set of ten thousand identities.
    pub fn width(&self) -> usize {
        match self {
            Trace::Cell { .. } | Trace::Exists { .. } | Trace::Began | Trace::Decided => 1,
            Trace::Members { ids, .. } | Trace::Reach { ids, .. } => ids.len(),
            Trace::Edges { ends, .. } => ends.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::fingerprint;

    fn sym(text: &str) -> SymbolId {
        fingerprint(text)
    }

    #[test]
    fn a_refusal_and_an_absent_cell_are_two_different_events() {
        // `None` is the state declining to answer, `Some(Missing)` is the state answering that a cell is empty.
        // Collapsing them would make a transaction blind to the difference a trap is reported for.
        let product = sym("shop.unit.product");
        let stock = sym("shop.prop.product.stock");
        let focus = Focus::Instance(ObjId::new(product, 9));
        let refused = Trace::field(focus, stock, None);
        let empty = Trace::field(focus, stock, Some(Value::Missing));
        assert_ne!(refused, empty);
        let Trace::Cell { saw, derived, .. } = &refused else {
            panic!("a field read is a cell event");
        };
        assert_eq!(*saw, None);
        assert!(!*derived, "the graph answered this one");
    }

    #[test]
    fn a_computed_cell_says_so_because_it_is_validated_differently() {
        let product = sym("shop.unit.product");
        let focus = Focus::Instance(ObjId::new(product, 1));
        let event = Trace::computed(focus, sym("shop.prop.product.available"), Value::Int(4));
        let Trace::Cell {
            saw,
            derived,
            focus: at,
            ..
        } = &event
        else {
            panic!("a derivation answers a cell");
        };
        assert!(*derived);
        assert_eq!(*saw, Some(Value::Int(4)));
        assert_eq!(*at, focus);
    }

    #[test]
    fn the_two_markers_are_not_reads_and_every_event_knows_its_width() {
        let unit = sym("shop.unit.product");
        let ids: Vec<ObjId> = (1..=3).map(|seq| ObjId::new(unit, seq)).collect();
        assert!(Trace::Began.is_mark() && Trace::Decided.is_mark());
        assert!(!Trace::members(unit, ids.clone()).is_mark());
        assert_eq!(Trace::members(unit, ids).width(), 3);
        assert_eq!(
            Trace::Edges {
                relation: sym("shop.rel.wishlist"),
                ends: vec![(ObjId::new(unit, 1), ObjId::new(unit, 2))],
            }
            .width(),
            1
        );
        assert_eq!(Trace::Began.width(), 1);
    }
}
