//! The store as a [`Host`], and as the committed-basis view the Reactive region re-asks.
//!
//! This is the file that keeps the store's central promise at the read/write boundary: reads come from `working`
//! so an activation sees its own writes, while a [`Basis`] is re-asked only of `committed`, and every mutation is
//! mirrored into a record as it is applied.

use crate::dependency::{Answer, Basis, Entry, Held, Observed, Observer, Part, Reach};
use crate::execution::host::{Cached, Focus, Host};
use crate::identity::{ObjId, SymbolId};
use crate::memory::graph::Graph;
use crate::memory::record::{Record, Scope};
use crate::memory::store::Store;
use crate::value::Value;

/// The committed half, asked again as a cached basis needs to be.
///
/// A newtype rather than the [`Host`] implementation, for two reasons that are both about this file's central
/// rule. A basis is re-asked of `committed` and *never* of `working`: a staged write that a refused transaction
/// discards must not have expired an answer, because no state the log acknowledged ever held it. And the store
/// must hand the cache something to ask while holding the cache itself mutably, which two disjoint field borrows
/// permit and one `&mut self` would not.
///
/// The facts come back in the shape they were recorded in, so a comparison is a straight
/// [`Part`]`s` equality rather than a re-derivation of which field of the state answers which kind of part.
pub(super) struct Committed<'a>(pub(super) &'a Graph);

impl Observed for Committed<'_> {
    fn look(&self, fact: &Part) -> Part {
        match *fact {
            Part::Cell { field, obj, .. } => {
                Part::cell(field, obj, Host::field(self.0, Focus::Instance(obj), field))
            }
            // The relation is carried rather than guessed at: this graph holds no definition, so an attribute
            // symbol alone does not say which of two relations joining one pair it belongs to.
            Part::Attribute {
                field,
                relation,
                from,
                to,
                ..
            } => Part::attribute(
                field,
                relation,
                from,
                to,
                Host::field(self.0, Focus::Edge { relation, from, to }, field),
            ),
            Part::Exists { obj, .. } => Part::exists(obj, self.0.exists(obj)),
            Part::Members { unit, .. } => Part::members(unit, self.0.members(unit)),
            Part::Reach { relation, from, .. } => {
                Part::reach(relation, from, self.0.reach(from, relation))
            }
            Part::Edges { relation, .. } => Part::edges(relation, self.0.edges(relation)),
        }
    }
}

/// The committed state, asked only which links exist.
///
/// The other half of the edge milestone 6 opened: [`Reach`] is the dependency
/// engine's own trait — four set-shaped questions, no values and no meanings — and this implementation is what
/// lets a coordinator holding a [`Schedule`](crate::dependency::Schedule) resolve a change set against a real
/// state after the call has ended. The two edge questions go through [`Indexes`](crate::memory::Indexes) rather than the graph, which is
/// the whole reason the index exists: narrowing an invalidation over a large unit then costs the reached rows and
/// not a scan of every link the relation holds.
///
/// The committed half, deliberately, and not the working one a [`Host`] read answers from. A schedule written
/// against a state the log has not acknowledged would drop answers that a refused transaction then makes correct
/// again — the same reasoning that keeps a [`Basis`] pointed at `committed`.
impl Reach for Store {
    fn members(&self, unit: SymbolId) -> Vec<ObjId> {
        Host::members(&self.committed, unit)
    }

    fn targets(&self, relation: SymbolId, from: ObjId) -> Vec<ObjId> {
        self.indexes.targets(relation, from).to_vec()
    }

    fn sources(&self, relation: SymbolId, to: ObjId) -> Vec<ObjId> {
        self.indexes.sources(relation, to).to_vec()
    }

    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)> {
        Host::edges(&self.committed, relation)
    }
}

/// The durable host.
///
/// Reads are answered from the working half, so an activation sees its own writes, and every mutation is
/// mirrored into a record as it is applied. The two guards that appear in each write arm — refuse what the state
/// cannot support, and stay silent about what did not change — are what keep the write set replayable: a record
/// is a fact about the past, so a link between instances that do not exist would make a log the store itself
/// cannot read back, and writing down a value that was already there would make the log a transcript of
/// requests rather than of commits.
impl Host for Store {
    fn field(&self, focus: Focus, field: SymbolId) -> Option<Value> {
        Host::field(&self.working, focus, field)
    }

    fn exists(&self, obj: ObjId) -> bool {
        self.working.exists(obj)
    }

    fn members(&self, unit: SymbolId) -> Vec<ObjId> {
        self.working.members(unit)
    }

    /// One hop, from the state rather than from the derived index.
    ///
    /// The index describes the committed version and this must include the activation's own links, so using it
    /// here would be both wrong and stale-by-construction. Where the index earns its keep is a query over the
    /// whole state — [`Store::indexes`], and the multi-hop [`Indexes::reached_from`](crate::memory::Indexes::reached_from).
    fn reach(&self, from: Option<ObjId>, relation: SymbolId) -> Vec<ObjId> {
        self.working.reach(from, relation)
    }

    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)> {
        self.working.edges(relation)
    }

    fn create(&mut self, unit: SymbolId) -> ObjId {
        let obj = self.working.create(unit);
        self.staged.push(Record::create(obj));
        obj
    }

    fn write(&mut self, obj: ObjId, field: SymbolId, value: Value) {
        debug_assert!(
            self.working.exists(obj),
            "a field was written to an instance that does not exist"
        );
        if !self.working.exists(obj) {
            return;
        }
        let before = Host::field(&self.working, Focus::Instance(obj), field);
        Host::write(&mut self.working, obj, field, value.clone());
        self.stage(Scope::Instance { obj, field }, before, &value);
    }

    fn write_edge(
        &mut self,
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
        field: SymbolId,
        value: Value,
    ) {
        debug_assert!(
            self.working.linked(relation, from, to),
            "an attribute was written on an edge that does not exist"
        );
        if !self.working.linked(relation, from, to) {
            return;
        }
        let before = Host::field(&self.working, Focus::Edge { relation, from, to }, field);
        Host::write_edge(&mut self.working, relation, from, to, field, value.clone());
        self.stage(
            Scope::Edge {
                relation,
                from,
                to,
                field,
            },
            before,
            &value,
        );
    }

    fn erase(&mut self, obj: ObjId) {
        debug_assert!(
            self.working.exists(obj),
            "an instance was erased that does not exist"
        );
        if !self.working.exists(obj) {
            return;
        }
        // The links go down first, as their own records. What a cascade *did* is then a fact in the log rather
        // than a rule the definition could change before the next replay, and the recovered state is the state
        // that was committed.
        for (relation, from, to) in self.working.edges_lost_by(obj) {
            self.staged.push(Record::unlink(relation, from, to));
        }
        Host::erase(&mut self.working, obj);
        self.staged.push(Record::erase(obj));
    }

    fn connect(&mut self, relation: SymbolId, from: ObjId, to: ObjId) {
        debug_assert!(
            self.working.exists(from) && self.working.exists(to),
            "an edge was made between instances that do not exist"
        );
        if !self.working.exists(from)
            || !self.working.exists(to)
            || self.working.linked(relation, from, to)
        {
            return;
        }
        Host::connect(&mut self.working, relation, from, to);
        self.staged.push(Record::link(relation, from, to));
    }

    fn disconnect(&mut self, relation: SymbolId, from: ObjId, to: ObjId) {
        if !self.working.linked(relation, from, to) {
            // Already unlinked is already true, and the edge's attributes went with it the first time — the
            // [`Record::Unlink`] grammar says an edge is gone *with* its attributes, so there is nothing left
            // for a second record to carry.
            return;
        }
        Host::disconnect(&mut self.working, relation, from, to);
        self.staged.push(Record::unlink(relation, from, to));
    }

    /// Ask the Reactive region before the answer is computed, which is the whole of what the store gives the
    /// engine: a value it no longer has to evaluate, and the version it was true at.
    fn answer(&mut self, observer: Observer, held: Held) -> Cached {
        match self.ask(observer, held) {
            Answer::Serve(entry) => Cached::Served {
                value: entry.value.clone(),
                at: entry.at,
            },
            // The store dropped the entry as it refused, so the caller's recomputation replaces it rather than
            // arguing with it. `UAR062` is what this branch *was*, and a caller that wants the sentence asks
            // [`answer_at`](Store::answer_at) or reads [`verify`](Store::verify).
            Answer::Stale(_) => Cached::Stale,
            Answer::Absent => Cached::Absent,
        }
    }

    /// Hold an answer the engine evaluated at the version this store has acknowledged.
    ///
    /// `self.version` and not the caller's claim: within an activation the log has not moved, so an answer
    /// offered here is by construction offered at an acknowledged version and
    /// [`DEP_ANSWER_UNCOMMITTED`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED) cannot arise from this path.
    /// It arises from [`note_answer`](Store::note_answer), which is the form that trusts a caller's tag.
    fn note_answer(&mut self, observer: Observer, held: Held, value: Value, basis: Basis) -> bool {
        let at = self.version;
        Store::note_answer(self, observer, held, Entry::new(value, basis, at)).is_ok()
    }
}
