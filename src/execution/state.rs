//! The live state graph — what currently exists, keyed by what was declared.
//!
//! # Why the execution subsystem holds one at all
//!
//! [`crate::memory`] is milestone 4, and this is not it: there is no journal, no snapshot, no version
//! and no persistence here. What *is* here is the smallest graph that can answer the [`Host`] contract —
//! instances, their fields, edges and their attributes — because without one, not one instruction of the
//! ISA was executable and milestone 3 would have been a machine with nothing to run. Building it against
//! the trait rather than around it is what made the swap a substitution: [`crate::memory::Store`] now
//! answers the same contract durably, `tests/memory.rs` runs one plan through both hosts and requires the
//! same answers, and the interpreter still never learns which one it is talking to.
//!
//! # The same identities, on both planes
//!
//! A cell is keyed by `(ObjId, SymbolId)` — an *instance* identity from [`identity`](crate::identity::instance)
//! and the *definition* identity of the property that declared it. Nothing is keyed by a name, so renaming a
//! property in the source cannot orphan a stored value, and two units each having a `price` cannot read
//! into each other. This is principle 7 of the architecture — unified identity across definition,
//! execution and memory — in the one place it is easiest to get wrong.
//!
//! # Order is a fact, not an accident
//!
//! [`LiveState`] uses `HashMap`, and a hash map's iteration order is unspecified. That is harmless here
//! because **the graph never iterates a map**: membership and edges are held in vectors in the order
//! they were created, and every read that can return many rows answers from one of those. So
//! `count(bought)` is stable, `sum(bought.total)` is stable, and a constraint violation names the same
//! first row on every machine — which is what makes a journaled call replayable (see
//! [`Limits`](crate::execution::Limits) for the same rule about time).
//!
//! # Derived values are not stored
//!
//! A property declared `derived` has no cell here, and reading one goes through the entry that computes
//! it ([`call`](crate::execution::call) decides that). Keeping derived facts out of the authoritative map
//! is what makes the shop's claim about `available` true: *"Two rules cannot disagree with it, because
//! there is nothing to disagree about."* Caching derived values is a milestone 6 decision, taken per
//! index with an invalidation rule, not a storage convenience decided here.

use std::collections::{HashMap, HashSet};

use crate::execution::host::{Focus, Host};
use crate::identity::{ObjId, SymbolId};
use crate::value::Value;

/// An in-process live state graph.
#[derive(Clone, Debug, Default)]
pub struct LiveState {
    /// The next sequence number per unit. Identity is `(unit, sequence)`, so the counter belongs to the
    /// unit and never to a name.
    next: HashMap<SymbolId, u64>,
    /// Which instances belong to a unit, in creation order.
    members: HashMap<SymbolId, Vec<ObjId>>,
    /// Authoritative field values. An absent key *is* the absence; `Value::Missing` is never stored.
    fields: HashMap<(ObjId, SymbolId), Value>,
    /// Edges per relation, in link order.
    links: HashMap<SymbolId, Vec<(ObjId, ObjId)>>,
    /// Which edges exist, so that a duplicate link is refused rather than counted twice by `sum`.
    present: HashSet<(SymbolId, ObjId, ObjId)>,
    /// Attributes of an existing edge, keyed by the relation *and* the edge. Two relations may join the same
    /// pair, so the pair alone does not identify an attribute.
    edge_fields: HashMap<(SymbolId, ObjId, ObjId, SymbolId), Value>,
}

impl LiveState {
    pub fn new() -> Self {
        LiveState::default()
    }

    /// How many instances exist in total. Used by reports and by tests that must prove a rollback.
    pub fn objects(&self) -> usize {
        self.members.values().map(Vec::len).sum()
    }

    /// How many edges exist in total.
    pub fn links(&self) -> usize {
        self.links.values().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.objects() == 0 && self.links() == 0
    }

    /// Whether an edge is present. Public because the activation layer must check a relation's
    /// cardinality before it is allowed to add a second one.
    pub fn linked(&self, relation: SymbolId, from: ObjId, to: ObjId) -> bool {
        self.present.contains(&(relation, from, to))
    }

    /// The field cells currently held, for a report. Ordered by identity so a dump is reproducible even
    /// though the storage is not.
    pub fn cells(&self) -> Vec<(ObjId, SymbolId, &Value)> {
        let mut out: Vec<_> = self
            .fields
            .iter()
            .map(|((obj, field), value)| (*obj, *field, value))
            .collect();
        out.sort_by_key(|(obj, field, _)| (*obj, *field));
        out
    }
}

impl Host for LiveState {
    fn field(&self, focus: Focus, field: SymbolId) -> Option<Value> {
        match focus {
            // Answering a field of "the whole unit" with some arbitrary member would be a plausible
            // number from the wrong row, which is the worst answer a runtime can give.
            Focus::Whole => None,
            Focus::Instance(obj) => {
                if !self.exists(obj) {
                    return None;
                }
                Some(
                    self.fields
                        .get(&(obj, field))
                        .cloned()
                        .unwrap_or(Value::Missing),
                )
            }
            Focus::Edge { relation, from, to } => {
                if !self.linked(relation, from, to) {
                    return None;
                }
                Some(
                    self.edge_fields
                        .get(&(relation, from, to, field))
                        .cloned()
                        .unwrap_or(Value::Missing),
                )
            }
        }
    }

    fn exists(&self, obj: ObjId) -> bool {
        self.members
            .get(&obj.unit)
            .is_some_and(|list| list.contains(&obj))
    }

    fn members(&self, unit: SymbolId) -> Vec<ObjId> {
        self.members.get(&unit).cloned().unwrap_or_default()
    }

    fn reach(&self, from: Option<ObjId>, relation: SymbolId) -> Vec<ObjId> {
        // A relation nobody has linked yet reaches nothing, which is an answer rather than a failure: the
        // caller asked "which", and "none" is the honest one.
        let Some(edges) = self.links.get(&relation) else {
            return Vec::new();
        };
        match from {
            Some(from) => edges
                .iter()
                .filter(|(a, _)| *a == from)
                .map(|(_, b)| *b)
                .collect(),
            None => edges.iter().map(|(_, b)| *b).collect(),
        }
    }

    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)> {
        self.links.get(&relation).cloned().unwrap_or_default()
    }

    fn create(&mut self, unit: SymbolId) -> ObjId {
        let seq = self.next.entry(unit).or_default();
        *seq += 1;
        let obj = ObjId::new(unit, *seq);
        self.members.entry(unit).or_default().push(obj);
        obj
    }

    fn write(&mut self, obj: ObjId, field: SymbolId, value: Value) {
        debug_assert!(
            self.exists(obj),
            "a field was written to an instance that does not exist"
        );
        if value.is_missing() {
            // Absence is the *absence of a cell*, not a cell holding `Missing`. Storing one would make a
            // later read answer "nobody wrote this" with a value, and the two must stay distinguishable.
            self.fields.remove(&(obj, field));
            return;
        }
        self.fields.insert((obj, field), value);
    }

    fn write_edge(
        &mut self,
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
        field: SymbolId,
        value: Value,
    ) {
        if value.is_missing() {
            self.edge_fields.remove(&(relation, from, to, field));
            return;
        }
        self.edge_fields.insert((relation, from, to, field), value);
    }

    fn erase(&mut self, obj: ObjId) {
        if let Some(list) = self.members.get_mut(&obj.unit) {
            list.retain(|other| *other != obj);
        }
        self.fields.retain(|(other, _), _| *other != obj);
        // Whether an endpoint may be deleted at all is the relation's declared rule, applied by the
        // activation layer before it calls this. What is *not* a policy decision is that a graph must not
        // keep an edge pointing at nothing, so every edge touching the instance goes with it — along with
        // the attributes that belonged to those edges and to no other edge.
        let mut dropped: Vec<(SymbolId, ObjId, ObjId)> = Vec::new();
        for (relation, edges) in &self.links {
            for (from, to) in edges {
                if *from == obj || *to == obj {
                    dropped.push((*relation, *from, *to));
                }
            }
        }
        for (relation, from, to) in dropped {
            self.disconnect(relation, from, to);
        }
    }

    fn connect(&mut self, relation: SymbolId, from: ObjId, to: ObjId) {
        if self.linked(relation, from, to) {
            return;
        }
        self.links.entry(relation).or_default().push((from, to));
        self.present.insert((relation, from, to));
    }

    fn disconnect(&mut self, relation: SymbolId, from: ObjId, to: ObjId) {
        if let Some(edges) = self.links.get_mut(&relation) {
            edges.retain(|edge| *edge != (from, to));
        }
        self.present.remove(&(relation, from, to));
        self.edge_fields
            .retain(|(other, a, b, _), _| !(*other == relation && *a == from && *b == to));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::fingerprint;

    fn ids<const N: usize>(names: [&str; N]) -> [SymbolId; N] {
        names.map(fingerprint)
    }

    #[test]
    fn identities_come_from_the_unit_and_the_sequence_never_repeats() {
        let [product, customer] = ids(["shop.unit.product", "shop.unit.customer"]);
        let mut state = LiveState::new();
        let first = state.create(product);
        let second = state.create(product);
        let someone = state.create(customer);
        assert_eq!(
            (first.unit, second.unit, someone.unit),
            (product, product, customer)
        );
        assert_ne!(first, second, "two products are two facts");
        assert_eq!(state.members(product), vec![first, second]);
        assert_eq!(state.members(customer), vec![someone]);
        assert_eq!(state.objects(), 3);
    }

    #[test]
    fn an_absent_field_and_an_unanswerable_one_are_different_answers() {
        // `None` means the read was illegitimate; `Missing` means it was legitimate and empty. Collapsing
        // them is how an engine starts reporting a zero for a row that does not exist.
        //
        // The graph answers for cells and not for schemas: it holds no notion of which unit declared which
        // property, so a field no unit owns still reads back as absence on a live instance. Deciding that a
        // product cannot hold a customer's name is the engine's job — it is the side holding the definition
        // — and `Frame::owns` is where that refusal happens before this is ever consulted.
        let [unit, other, price, note] = ids(["u", "v", "u.prop.price", "u.prop.note"]);
        let mut state = LiveState::new();
        let obj = state.create(unit);
        state.write(obj, price, Value::Int(7));
        let focus = Focus::Instance(obj);
        assert_eq!(state.field(focus, price), Some(Value::Int(7)));
        assert_eq!(state.field(focus, note), Some(Value::Missing));
        let ghost = ObjId::new(unit, 99);
        assert_eq!(
            state.field(Focus::Instance(ghost), price),
            None,
            "there is no such instance to answer about"
        );
        let elsewhere = state.create(other);
        assert_eq!(
            state.field(Focus::Instance(elsewhere), price),
            Some(Value::Missing),
            "a live instance answers every field it was never given"
        );
    }

    #[test]
    fn the_whole_unit_answers_no_field() {
        let [unit, price] = ids(["u", "u.prop.price"]);
        let mut state = LiveState::new();
        let obj = state.create(unit);
        state.write(obj, price, Value::Int(7));
        assert_eq!(state.field(Focus::Whole, price), None);
    }

    #[test]
    fn two_relations_joining_one_pair_keep_their_attributes_apart() {
        // The reason `write_edge` names its relation. A customer can both want and have bought one product,
        // and the rank of the wish is not the quantity of the purchase: keyed by the pair alone, the second
        // write would silently overwrite the first and the graph would answer with a plausible wrong number.
        let [customer, product, wishlist, bought, rank, quantity] = ids([
            "c",
            "p",
            "c.rel.wishlist.p",
            "c.rel.bought.p",
            "c.rel.wishlist.attr.rank",
            "c.rel.bought.attr.quantity",
        ]);
        let mut state = LiveState::new();
        let person = state.create(customer);
        let mug = state.create(product);
        state.connect(wishlist, person, mug);
        state.connect(bought, person, mug);
        state.write_edge(wishlist, person, mug, rank, Value::Int(4));
        state.write_edge(bought, person, mug, quantity, Value::Int(2));
        let wish = Focus::Edge {
            relation: wishlist,
            from: person,
            to: mug,
        };
        let purchase = Focus::Edge {
            relation: bought,
            from: person,
            to: mug,
        };
        assert_eq!(state.field(wish, rank), Some(Value::Int(4)));
        assert_eq!(state.field(purchase, quantity), Some(Value::Int(2)));
        assert_eq!(
            state.field(wish, quantity),
            Some(Value::Missing),
            "the purchase's quantity is not an attribute of the wish"
        );
        state.disconnect(bought, person, mug);
        assert_eq!(
            state.field(wish, rank),
            Some(Value::Int(4)),
            "unlinked one relation does not erase the other's fact"
        );
    }

    #[test]
    fn writing_absence_removes_the_cell() {
        let [unit, email] = ids(["u", "u.prop.email"]);
        let mut state = LiveState::new();
        let obj = state.create(unit);
        state.write(obj, email, Value::text("a@b"));
        assert_eq!(state.objects(), 1);
        assert_eq!(state.cells().len(), 1);
        state.write(obj, email, Value::Missing);
        assert!(
            state.cells().is_empty(),
            "absence must not leave a cell behind"
        );
        assert_eq!(
            state.field(Focus::Instance(obj), email),
            Some(Value::Missing)
        );
    }

    #[test]
    fn edges_reach_in_the_order_they_were_linked() {
        let [customer, purchase, bought] = ids(["a", "b", "a.rel.b"]);
        let mut state = LiveState::new();
        let person = state.create(customer);
        let first = state.create(purchase);
        let second = state.create(purchase);
        state.connect(bought, person, second);
        state.connect(bought, person, first);
        assert_eq!(state.reach(Some(person), bought), vec![second, first]);
        assert_eq!(state.reach(None, bought), vec![second, first]);
        assert_eq!(state.edges(bought).len(), 2);
        // A duplicate link is not a second fact: `sum` would count the same purchase twice.
        state.connect(bought, person, first);
        assert_eq!(state.links(), 2);
        assert_eq!(state.reach(Some(first), bought), Vec::<ObjId>::new());
    }

    #[test]
    fn an_edge_carries_attributes_that_its_endpoints_do_not() {
        let [customer, product, wishlist, rank] = ids([
            "c",
            "p",
            "c.rel.wishlist.p",
            "c.rel.wishlist.attr.added_rank",
        ]);
        let mut state = LiveState::new();
        let person = state.create(customer);
        let item = state.create(product);
        state.connect(wishlist, person, item);
        let edge = Focus::Edge {
            relation: wishlist,
            from: person,
            to: item,
        };
        assert_eq!(state.field(edge, rank), Some(Value::Missing));
        state.write_edge(wishlist, person, item, rank, Value::Int(3));
        assert_eq!(state.field(edge, rank), Some(Value::Int(3)));
        assert_eq!(
            state.field(Focus::Instance(person), rank),
            Some(Value::Missing),
            "the rank is a fact about the wish, not about the customer"
        );
        state.disconnect(wishlist, person, item);
        assert_eq!(
            state.field(edge, rank),
            None,
            "the edge is gone, so its attribute is unreachable"
        );
    }

    #[test]
    fn erasing_an_instance_leaves_no_edge_pointing_at_it() {
        let [customer, product, sku, wishlist] = ids(["c", "p", "p.prop.sku", "c.rel.wishlist.p"]);
        let mut state = LiveState::new();
        let person = state.create(customer);
        let wanted = state.create(product);
        state.connect(wishlist, person, wanted);
        state.write_edge(wishlist, person, wanted, wishlist, Value::Int(1));
        state.write(wanted, sku, Value::text("A-1"));
        state.write(person, sku, Value::text("never a product sku"));
        state.erase(wanted);
        assert_eq!(state.edges(wishlist), vec![]);
        assert_eq!(state.reach(Some(person), wishlist), vec![]);
        assert_eq!(state.objects(), 1);
        assert!(
            state.cells().iter().all(|(obj, _, _)| *obj != wanted),
            "a dead instance keeps no cell"
        );
        assert_eq!(
            state.field(Focus::Instance(person), sku),
            Some(Value::text("never a product sku")),
            "one instance's deletion does not touch another's facts"
        );
    }
}
