//! The contract between the engine and whatever holds state.
//!
//! # Why the engine asks through a trait instead of owning a store
//!
//! The execution engine and the memory engine are two of the seven subsystems, and the architecture
//! insists they share one identity space rather than one data structure. This trait is that shared
//! boundary: the engine names a field by its [`SymbolId`] and asks for the value, and the store decides
//! how a field is laid out, where an instance lives and what a relationship costs.
//!
//! Keeping it this way buys the milestone its testability. Every instruction in the image is executable
//! against any implementation, so the engine is verified now — before allocation policy, journaling or
//! recovery exist — and the memory engine will inherit those tests instead of needing the interpreter
//! rewritten around it.
//!
//! # What is deliberately not here
//!
//! No transactions, no write sets, no snapshots, no versions. A commit that can be refused, a read
//! version, and an optimistic-concurrency check are the transaction engine's decisions, and a
//! `commit(&mut self, …)` method on this trait would quietly make the interpreter the coordinator of a
//! protocol it knows nothing about.
//!
//! Nor is a host ever asked what its writes *invalidate*. Milestone 6 decides that above the host, from the
//! write set the activation recorded, because the answer belongs to the definition's graph rather than to the
//! data structure that happens to hold the rows: a [`Store`](crate::memory::Store) and a test's in-memory host
//! must invalidate identically, and a `Host::invalidates` method would let the second one disagree. What a host
//! *may* be asked is narrower — whether it already holds a derived answer ([`Host::answer`]) and whether it will
//! keep one ([`Host::note_answer`]) — and both questions default to "no", so the cache stays the store's own
//! affair and a host that holds no answers is still a complete implementation of this trait.
//!
//! Milestone 5 kept the line where it was drawn rather than widening the trait to reach it. [`crate::transaction`]
//! sits above a [`crate::memory::Store`]: it takes the transcript this layer leaves behind
//! ([`Trace`](crate::execution::Trace)) as its read set, and it stages write sets through the very methods
//! below. Writes here still land directly — the store has no idea a transaction is open above it — and that is
//! precisely why a failed call is a *discard* of records nobody acknowledged rather than a rewind of a log that
//! cannot be un-appended. So the engine that runs a plan is still not the engine that decides whether the plan's
//! changes are durable.
//!
//! # Allocation is the store's, not the engine's
//!
//! [`Host::create`] hands back an [`ObjId`] because instance identity is `(unit, sequence)` and only the
//! store knows the sequence. The engine never invents an identity, which is what keeps a created object
//! indistinguishable from a loaded one.

use crate::dependency::{Basis, Held, Observer};
use crate::identity::{ObjId, SymbolId};
use crate::value::Value;

/// What an instruction stands on while it runs.
///
/// The same instruction text means different things depending on this, which is why it is part of the
/// activation rather than an argument: `MEM.LOAD(shop.prop.product.stock)` inside the derivation of
/// `available` means *this* product's stock, and there is no way to say that in the definition.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Focus {
    /// No particular instance. Reads that need one are refused rather than answered with an arbitrary
    /// member of the unit, because a plausible number from the wrong row is the worst possible answer.
    Whole,
    /// One instance of a unit.
    Instance(ObjId),
    /// One edge of a relation. A rule written on a relation — shop's
    /// `wish_rank_is_within_ten` — reads its attribute off the edge and not off either endpoint, which
    /// is the same distinction the dependency engine makes between a field write and a link change.
    Edge {
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
    },
}

impl Focus {
    pub fn instance(self) -> Option<ObjId> {
        match self {
            Focus::Instance(obj) => Some(obj),
            _ => None,
        }
    }

    /// The endpoints this focus carries, used to resolve a field of either side of a focused edge.
    pub fn ends(self) -> Option<(ObjId, ObjId)> {
        match self {
            Focus::Edge { from, to, .. } => Some((from, to)),
            _ => None,
        }
    }

    pub fn describe(self) -> String {
        match self {
            Focus::Whole => "the whole unit".to_string(),
            Focus::Instance(obj) => obj.to_string(),
            Focus::Edge { from, to, .. } => format!("{from}->{to}"),
        }
    }

    /// The answer that belongs here, or `None` when nothing can.
    ///
    /// A derived property answers one instance and a derived relation attribute one edge, so a focus standing
    /// on the whole unit owns no answer: caching it would key one row's value under every row's question.
    pub fn held(self) -> Option<Held> {
        match self {
            Focus::Instance(obj) => Some(Held::Instance(obj)),
            Focus::Edge { relation, from, to } => Some(Held::edge(relation, from, to)),
            Focus::Whole => None,
        }
    }
}

/// The live state graph, as far as the execution engine is concerned.
pub trait Host {
    // ---- reads ----

    /// One field of one object.
    ///
    /// `Some(Value::Missing)` means the field is absent, which is a real answer about an optional
    /// property. `None` means the store cannot answer at all: no such instance, or an edge that is not
    /// there. A store is not expected to know which unit *declared* a property — that is the definition's
    /// knowledge rather than the state's, and `Frame::owns` refuses
    /// a read across the unit boundary before this is consulted. The engine turns a `None` into a trap
    /// instead of a zero.
    fn field(&self, focus: Focus, field: SymbolId) -> Option<Value>;

    /// Whether an object exists. Kept separate from [`Host::field`] because an instance with every
    /// optional field absent exists, and treating absence as non-existence would make a freshly created
    /// object invisible to the derivation that is about to read it.
    fn exists(&self, obj: ObjId) -> bool;

    /// The instances of a unit, in a stable order.
    fn members(&self, unit: SymbolId) -> Vec<ObjId>;

    /// What `relation` reaches from `from`, or the whole relation's far side when `from` is `None`.
    fn reach(&self, from: Option<ObjId>, relation: SymbolId) -> Vec<ObjId>;

    /// Every edge of a relation, ordered. A rule written on the relation is evaluated once per edge, so
    /// the order decides which violation a report names first and has to be the store's, not a hash's.
    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)>;

    // ---- writes ----

    /// Mint the next instance of a unit.
    fn create(&mut self, unit: SymbolId) -> ObjId;

    /// Store one field. The caller has already established that the field belongs to the object's unit
    /// and that the operation was allowed to write it.
    fn write(&mut self, obj: ObjId, field: SymbolId, value: Value);

    /// Store one attribute of an existing edge.
    ///
    /// The relation is part of the key rather than derivable from the endpoints: two relations may join the
    /// same pair — a customer both `wishlist`s and `bought` the same product — and a rank on one wish is not
    /// a fact about the other. [`Host::field`] already carries the relation inside [`Focus::Edge`], so this
    /// makes the write side as specific as the read side. The journal depends on it: an attribute stored
    /// without its relation is an entry that two relations could each claim, which is not a durable fact.
    fn write_edge(
        &mut self,
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
        field: SymbolId,
        value: Value,
    );

    /// Remove an instance. Cascade and restrict rules belong to the relation's declaration, and the
    /// activation layer applies them; this performs the removal it was told to perform.
    fn erase(&mut self, obj: ObjId);

    fn connect(&mut self, relation: SymbolId, from: ObjId, to: ObjId);

    fn disconnect(&mut self, relation: SymbolId, from: ObjId, to: ObjId);

    // ---- derived answers ----

    /// Whether the host already holds the answer `observer` computes for `held`.
    ///
    /// Defaulted to [`Cached::Absent`], which is the whole of what a host with no Reactive region has to say.
    /// The engine asks once per answer it is about to compute and counts what it was served, so a host that
    /// does hold answers needs no further cooperation from this layer to have them used. It stops asking as soon
    /// as the activation has written: an answer describes the state the host can prove, and an activation
    /// holding an unproven change must derive from that change instead of around it.
    fn answer(&mut self, _observer: Observer, _held: Held) -> Cached {
        Cached::Absent
    }

    /// Offer the answer the engine just computed, with the authoritative facts it was computed from.
    ///
    /// Answers whether the host kept it rather than returning a `Result`, because a refusal is not the call's
    /// problem: a host declines an answer computed over a state the log has not acknowledged
    /// ([`DEP_ANSWER_UNCOMMITTED`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED)) and the answer the caller
    /// is holding is unaffected either way. A coordinator that wants the *reason* asks the store directly
    /// ([`Store::note_answer`](crate::memory::Store::note_answer)).
    fn note_answer(
        &mut self,
        _observer: Observer,
        _held: Held,
        _value: Value,
        _basis: Basis,
    ) -> bool {
        false
    }
}

/// What a host says about an answer it might already hold.
///
/// Three states rather than an `Option`, because "I have nothing" and "I had something and it moved" are
/// different facts about the Reactive region, and the second one is a finding the store reports
/// (`UAR062`) even though the call in front of it just recomputes the value.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Cached {
    /// The host holds this answer, and holds it for the state as acknowledged at `at`.
    Served { value: Value, at: u64 },
    /// The host held an answer whose basis no longer holds, and dropped it rather than serve it.
    Stale,
    /// The host holds nothing: it caches no answers, or never met this fact.
    Absent,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::state::LiveState;
    use crate::identity::fingerprint;

    #[test]
    fn an_edge_focus_carries_both_ends_and_an_instance_carries_one() {
        let product = fingerprint("shop.unit.product");
        let customer = fingerprint("shop.unit.customer");
        let one = ObjId::new(product, 1);
        let two = ObjId::new(customer, 2);
        let edge = Focus::Edge {
            relation: fingerprint("shop.rel.wishlist"),
            from: two,
            to: one,
        };
        assert_eq!(edge.instance(), None, "an edge is not an instance");
        assert_eq!(edge.ends(), Some((two, one)));
        assert_eq!(Focus::Instance(one).ends(), None);
        assert_eq!(Focus::Instance(one).instance(), Some(one));
        assert_eq!(Focus::Whole.instance(), None);
    }

    #[test]
    fn the_two_read_refusals_are_not_the_same_answer() {
        // Absence and unanswerability both arrive as a `Value` decision, so the distinction has to be
        // representable at all. This pins the shape the engine relies on.
        let missing: Option<Value> = Some(Value::Missing);
        let refused: Option<Value> = None;
        assert!(missing.is_some_and(|v| v.is_missing()));
        assert!(refused.is_none());
    }

    #[test]
    fn a_focus_holds_one_answer_per_instance_or_edge_and_none_whole() {
        let product = fingerprint("shop.unit.product");
        let customer = fingerprint("shop.unit.customer");
        let relation = fingerprint("shop.rel.bought");
        let one = ObjId::new(product, 1);
        let two = ObjId::new(customer, 2);
        assert_eq!(Focus::Instance(one).held(), Some(Held::Instance(one)));
        assert_eq!(
            Focus::Edge {
                relation,
                from: two,
                to: one
            }
            .held(),
            Some(Held::edge(relation, two, one)),
            "a derived attribute is keyed by the pair, as its change is"
        );
        assert_eq!(
            Focus::Whole.held(),
            None,
            "a whole-unit focus would key one row's answer under every row's question"
        );
    }

    #[test]
    fn a_host_that_caches_nothing_is_still_a_complete_host() {
        // The layering claim, pinned: both derived-answer methods are defaulted, so a host written before
        // milestone 6 still compiles and still says it holds nothing. A cache is therefore something a store
        // *may* offer the engine, not something the engine requires.
        let mut state = LiveState::new();
        let observer = Observer::Derived(fingerprint("shop.prop.product.available"));
        let held = Held::Instance(ObjId::new(fingerprint("shop.unit.product"), 1));
        assert_eq!(state.answer(observer, held), Cached::Absent);
        assert!(
            !state.note_answer(observer, held, Value::Int(7), Basis::new()),
            "an answer offered to a host with no Reactive region is declined, not stored somewhere else"
        );
    }
}
