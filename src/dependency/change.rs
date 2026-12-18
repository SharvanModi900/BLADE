//! Instance-keyed change sets: which facts moved, not merely which declarations they belong to.
//!
//! # Why the static vocabulary is not enough
//!
//! [`Source`] says *which declaration* a write touched — `Field(shop.prop.product.stock)` — and that is all a
//! compiler needs, because a compiler is deciding an order. A runtime deciding *what to redo* needs one more
//! fact: which product. Writing stock on one row of a ten-thousand-row unit dirties one derived answer, and a
//! model that cannot say which row is a model whose only sound answer is "recompute the unit". [`Source`] stays
//! the shape of the question — [`Change::source`] projects back to it, so
//! [`triggered_by`](crate::dependency::DependencyGraph::triggered_by)
//! still answers — and [`Change`] adds the instance the question is about.
//!
//! This is the same insistence the fact module already makes, now at instance granularity. **A field write is not
//! a membership change**: [`Change::Cell`] and [`Change::Member`] cannot be collapsed, because creating a `line`
//! dirties the `purchase` whose total aggregates it while writing that line's `quantity` dirties the same total
//! through a different path — and a change set that records only "something about line" cannot tell the two
//! apart, so it must over-recompute and call it safe.
//!
//! # What this type deliberately does not know
//!
//! Nothing about storage. The store's [`Record`](crate::memory::Record) alphabet and this alphabet are
//! deliberately separate: `Record` names a journal entry (a byte sequence that became durable), `Change` names a
//! dependency decision (which answers die). Mapping one to the other is the memory engine's job — see
//! [`crate::memory::Store`] — and writing that mapping onto these variants would put journal framing inside the
//! one subsystem that is supposed to be able to answer "what depends on what" for a state that was never
//! journaled at all.

use std::fmt;

use crate::definition::ir::ApplicationIr;
use crate::dependency::fact::Source;
use crate::identity::{ObjId, SymbolId};

/// One fact that moved, pinned to the instance or edge it moved on.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Change {
    /// A stored property of one instance held a different value, or started or stopped existing.
    Cell { field: SymbolId, obj: ObjId },
    /// An attribute of one existing edge moved. Kept apart from [`Change::Cell`] because an attribute belongs to
    /// a pair: the same field identity on two relations, or on a different edge, is a different fact.
    Attribute {
        field: SymbolId,
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
    },
    /// An instance of a unit came or went, which changes the unit's membership and nothing else directly.
    Member { obj: ObjId },
    /// An edge of a relation came or went, which changes the relation's links and both ends' aggregations.
    Edge {
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
    },
}

impl Change {
    /// The declaration-level source this change is an instance of, which is what the graph indexes on.
    pub fn source(self) -> Source {
        match self {
            Change::Cell { field, .. } | Change::Attribute { field, .. } => Source::Field(field),
            Change::Member { obj } => Source::Members(obj.unit),
            Change::Edge { relation, .. } => Source::Links(relation),
        }
    }

    /// The instances this change names outright: the ones whose own cells or existence moved.
    ///
    /// Aggregations over a *relation* are not named here, because the change names their input rather than their
    /// subject — a `line.total` write is a fact about a line, and the customers whose `spent` depends on it are
    /// reached by walking the graph. [`crate::dependency::Schedule`] does that walk and records the hop, so a
    /// subject set is either named here or justified by one declared link.
    pub fn subjects(self) -> Vec<ObjId> {
        match self {
            Change::Cell { obj, .. } | Change::Member { obj } => vec![obj],
            Change::Attribute { from, to, .. } | Change::Edge { from, to, .. } => {
                let mut ends = vec![from, to];
                ends.sort_unstable();
                ends.dedup();
                ends
            }
        }
    }

    /// The relation an edge or attribute change moved, if it names one.
    pub fn relation(self) -> Option<SymbolId> {
        match self {
            Change::Attribute { relation, .. } | Change::Edge { relation, .. } => Some(relation),
            Change::Cell { .. } | Change::Member { .. } => None,
        }
    }

    pub fn family(self) -> &'static str {
        match self {
            Change::Cell { .. } => "cell",
            Change::Attribute { .. } => "attribute",
            Change::Member { .. } => "member",
            Change::Edge { .. } => "edge",
        }
    }

    /// The change as an author would name it, for a report that has to say why work happened.
    ///
    /// Paths rather than hashes: `shop.prop.line.quantity` and `line #3` are readable in a log line, and the
    /// lesson milestone 5 learned about [`Movement`](crate::transaction::Movement) applies unchanged — a reader
    /// who cannot tell which row moved cannot check the answer.
    pub fn describe(self, ir: &ApplicationIr) -> String {
        match self {
            Change::Cell { field, obj } => {
                format!("the field '{}' of {}", ir.symbol_path(field), row(ir, obj))
            }
            Change::Attribute {
                field,
                relation,
                from,
                to,
            } => format!(
                "the attribute '{}' of the '{}' edge {} -> {}",
                ir.symbol_path(field),
                ir.symbol_path(relation),
                row(ir, from),
                row(ir, to)
            ),
            Change::Member { obj } => format!(
                "the membership of '{}' ({} came or went)",
                ir.symbol_path(obj.unit),
                row(ir, obj)
            ),
            Change::Edge { relation, from, to } => format!(
                "a link of '{}' ({} -> {})",
                ir.symbol_path(relation),
                row(ir, from),
                row(ir, to)
            ),
        }
    }
}

/// One instance named inside a sentence about a change.
///
/// [`ObjId`]'s own [`Display`](std::fmt::Display) prints the unit as sixteen hex digits, which is what a
/// transcript or a journal dump needs and what a reason does not: the unit is already named by the field or
/// relation in the same clause, so only the row number is news. Shared with [`crate::dependency::Cache`], whose
/// basis sentences are the same shape, so that a report never prints one row two ways.
pub(crate) fn row(ir: &ApplicationIr, obj: ObjId) -> String {
    let path = ir.symbol_path(obj.unit);
    let tail = path.rsplit('.').next().unwrap_or(path);
    format!("{tail} #{}", obj.seq)
}

impl fmt::Display for Change {
    /// Structural and stable, for a caller with no IR at hand. A report over an application must use
    /// [`Change::describe`], which names concepts by path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Change::Cell { field, obj } => write!(f, "cell {field:#x}@{obj}"),
            Change::Attribute {
                field,
                relation,
                from,
                to,
            } => write!(f, "attribute {field:#x} of {relation:#x}: {from} -> {to}"),
            Change::Member { obj } => write!(f, "member {obj}"),
            Change::Edge { relation, from, to } => {
                write!(f, "edge {relation:#x}: {from} -> {to}")
            }
        }
    }
}

/// The set of changes one transaction made, ordered and deduplicated.
///
/// Sorted by [`Change`]`'s` own order rather than kept in write order, because a change set is evidence about a
/// state and not a transcript of an activation: two transactions that wrote the same facts in different orders
/// must produce one change set, and the schedule derived from it must therefore be one schedule. Recomputation
/// *order* is not lost — it comes from
/// [`order`](crate::dependency::DependencyGraph::order), which is the only sequence downstream passes
/// may iterate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Delta {
    changes: Vec<Change>,
}

impl Delta {
    pub fn new() -> Delta {
        Delta::default()
    }

    pub fn push(&mut self, change: Change) {
        match self.changes.binary_search(&change) {
            Ok(_) => {}
            Err(at) => self.changes.insert(at, change),
        }
    }

    pub fn extend(&mut self, changes: impl IntoIterator<Item = Change>) {
        for change in changes {
            self.push(change);
        }
    }

    /// The changes, in the order [`Change`] sorts to.
    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    pub fn len(&self) -> usize {
        self.changes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// The declarations these changes moved, sorted — the input
    /// [`impact`](crate::dependency::DependencyGraph::impact) already takes, so the
    /// incremental answer and the static one can be compared rather than merely believed.
    pub fn sources(&self) -> Vec<Source> {
        let mut sources: Vec<Source> = self.changes.iter().map(|change| change.source()).collect();
        sources.sort_unstable();
        sources.dedup();
        sources
    }

    /// The instances of `unit` this delta names outright.
    ///
    /// Only the instances a change points at, which is the honest half: an aggregation over a relation reaches
    /// further, and [`crate::dependency::Schedule`] is where that reach is justified by a declaration.
    pub fn subjects(&self, unit: SymbolId) -> Vec<ObjId> {
        let mut subjects: Vec<ObjId> = self
            .changes
            .iter()
            .flat_map(|change| change.subjects())
            .filter(|obj| obj.unit == unit)
            .collect();
        subjects.sort_unstable();
        subjects.dedup();
        subjects
    }

    /// Every change that names `obj`, so a report can answer "why was this row recomputed?" about one instance.
    pub fn changes_at(&self, obj: ObjId) -> Vec<Change> {
        self.changes
            .iter()
            .copied()
            .filter(|change| change.subjects().contains(&obj))
            .collect()
    }

    pub fn mentions(&self, obj: ObjId) -> bool {
        self.changes
            .iter()
            .any(|change| change.subjects().contains(&obj))
    }

    /// One line per change, for a report that must show its work.
    pub fn describe(&self, ir: &ApplicationIr) -> Vec<String> {
        self.changes
            .iter()
            .map(|change| change.describe(ir))
            .collect()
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
    fn the_four_variants_project_onto_the_three_static_families() {
        // Four runtime events, three declarations, and the mapping is many-to-one by design: an attribute and a
        // property are both fields to the graph, but not to the store.
        let stock = sym("shop.prop.product.stock");
        let rank = sym("shop.attr.wishlist.added_rank");
        let product = sym("shop.unit.product");
        let bought = sym("shop.rel.bought");
        let obj = ObjId::new(product, 3);
        let other = ObjId::new(sym("shop.unit.purchase"), 1);
        assert_eq!(
            Change::Cell { field: stock, obj }.source(),
            Source::Field(stock)
        );
        assert_eq!(
            Change::Attribute {
                field: rank,
                relation: bought,
                from: obj,
                to: other
            }
            .source(),
            Source::Field(rank)
        );
        assert_eq!(Change::Member { obj }.source(), Source::Members(product));
        assert_eq!(
            Change::Edge {
                relation: bought,
                from: obj,
                to: other
            }
            .source(),
            Source::Links(bought)
        );
    }

    #[test]
    fn a_cell_change_names_one_instance_and_an_edge_change_names_two() {
        let product = sym("shop.unit.product");
        let purchase = sym("shop.unit.purchase");
        let first = ObjId::new(product, 1);
        let second = ObjId::new(purchase, 4);
        assert_eq!(
            Change::Cell {
                field: sym("shop.prop.product.stock"),
                obj: first
            }
            .subjects(),
            vec![first]
        );
        let mut both = vec![first, second];
        both.sort_unstable();
        assert_eq!(
            Change::Edge {
                relation: sym("shop.rel.bought"),
                from: second,
                to: first
            }
            .subjects(),
            both,
            "an edge names its ends in identity order, whichever end was written first"
        );
        let mut self_loop = vec![first, first];
        self_loop.sort_unstable();
        self_loop.dedup();
        assert_eq!(
            Change::Edge {
                relation: sym("shop.rel.peer"),
                from: first,
                to: first
            }
            .subjects(),
            self_loop,
            "one end of a self-link is one instance, not two facts"
        );
    }

    #[test]
    fn a_delta_is_ordered_and_holds_each_change_once() {
        let product = sym("shop.unit.product");
        let stock = sym("shop.prop.product.stock");
        let price = sym("shop.prop.product.price");
        let obj = ObjId::new(product, 2);
        let mut delta = Delta::new();
        // Written twice, in the opposite order to the sort: a change set is evidence about a state.
        for change in [
            Change::Cell { field: price, obj },
            Change::Cell { field: stock, obj },
            Change::Cell { field: price, obj },
        ] {
            delta.push(change);
        }
        assert_eq!(delta.len(), 2);
        // Sorted by [`Change`]'s own order rather than in write order, and the identities decide: two hashes
        // sort one way, the names sort another, and a change set is evidence about a state, not a transcript.
        assert!(
            delta.changes().windows(2).all(|pair| pair[0] <= pair[1]),
            "{:?}",
            delta.changes()
        );
        let sources = delta.sources();
        assert!(sources.contains(&Source::Field(price)));
        assert!(sources.contains(&Source::Field(stock)));
        let again = {
            let mut other = Delta::new();
            other.extend([
                Change::Cell { field: stock, obj },
                Change::Cell { field: price, obj },
            ]);
            other
        };
        assert_eq!(
            delta, again,
            "two write orders over the same facts must give one change set"
        );
        assert_eq!(
            delta.subjects(product),
            vec![obj],
            "both changes name the same instance once"
        );
        assert_eq!(delta.subjects(sym("shop.unit.purchase")), vec![]);
        assert_eq!(delta.changes_at(obj).len(), 2);
        assert!(delta.mentions(obj) && !delta.mentions(ObjId::new(product, 3)));
    }

    #[test]
    fn a_membership_change_is_not_a_field_change_over_the_same_instance() {
        // The claim this module exists for, asserted rather than stated: same instance, same unit, and the two
        // changes project to different sources, so an invalidation engine may not treat them alike.
        let product = sym("shop.unit.product");
        let obj = ObjId::new(product, 7);
        let field = Change::Cell {
            field: sym("shop.prop.product.stock"),
            obj,
        };
        let member = Change::Member { obj };
        assert_ne!(field.source(), member.source());
        assert_eq!(field.subjects(), member.subjects());
        assert_eq!(field.relation(), None);
        assert_eq!(
            Change::Edge {
                relation: sym("shop.rel.bought"),
                from: obj,
                to: obj
            }
            .relation(),
            Some(sym("shop.rel.bought"))
        );
    }
}
