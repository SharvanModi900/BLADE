//! The read set: every fact a transaction was told, and which region told it.
//!
//! # Why this exists separately from the write set
//!
//! [`memory::Store`](crate::memory::Store) already knows what a call intends to change — that is its staged
//! write set, and the log is built from it. It has no idea what the call *based the intention on*, because
//! [`Host`](crate::execution::Host) answers a read and forgets it. A commit decision needs both halves: "write
//! stock 8" is only sound while the read that produced it holds. This file is the second half, as data.
//!
//! # What one record costs, and why that is the whole design
//!
//! | fact | kept | why not more |
//! |---|---|---|
//! | a cell | the value returned, or that nothing was returned | the value is what a conflict must quote: "you read 3, it is 5" |
//! | an existence | the answer | a lost update on existence is a create/create or a delete/create collision, and the answer is the fact |
//! | a set — members, reach, edges, holders | how many, and a digest of their identities | a scan of ten thousand instances kept as ten thousand entries would make the read set larger than the state it describes, while a digest catches every change to it |
//!
//! A set is therefore validated as a whole: if the digest differs, the transaction is refused, and the report
//! says *how many* moved rather than which. That is a deliberate loss of detail. Naming one changed member
//! would mean keeping both sets and diffing them, and the decision — refuse — does not depend on which one
//! moved, so the diff would be spent on a sentence.
//!
//! # Authoritative versus derived
//!
//! A read answered by the graph is a fact. A read answered by a rule — a derived property, or the reverse
//! index standing in for "who else holds this value" — is a conclusion. Both are recorded, and
//! [`Source`] keeps them apart, because a conclusion cannot be re-checked by reading the state: re-deriving it
//! means running the application's rules, which belongs to [`execution`](crate::execution) and not here.
//!
//! That is not a hole, and the reason is worth stating exactly, because everything else in this subsystem
//! rests on it. **A derived answer is validated through the facts it was computed from.** A derivation runs
//! inside the activation that asked for it and reads its inputs through the same host, so every input is in
//! the same read set, recorded as authoritative. If the world moved under a derived value, one of its inputs
//! moved, and that input is refused on its own. The rules themselves are not state — they are the definition,
//! which is checked as a whole against the store at open
//! ([`Store::check_against`](crate::memory::Store::check_against)) and cannot change mid-transaction.
//! `tests/transaction.rs` says so with a scenario rather than with this paragraph.
//!
//! [`Host`]: crate::execution::Host

use std::collections::BTreeMap;

use crate::execution::{Focus, Trace};
use crate::identity::{ObjId, SymbolId};
use crate::memory::fingerprint;
use crate::value::Value;

/// Which region answered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// The authoritative graph: the object, relationship or attribute region the definition says owns the
    /// cell. A read like this is a fact.
    Authoritative,
    /// A derived answer: a computed property, or an index consulted instead of a scan. A read like this is a
    /// conclusion, and is validated through the facts it was drawn from.
    Derived,
}

/// One fact a transaction was told.
#[derive(Clone, PartialEq, Debug)]
pub enum Observation {
    /// One field of one instance, or of one edge, or at the whole-unit focus. `None` is the store refusing to
    /// answer at all — no such instance — which is a different answer from `Some(Value::Missing)` and has to
    /// stay distinguishable or a conflict will be reported as the absence of a fact that was never there.
    Cell {
        focus: Focus,
        field: SymbolId,
        saw: Option<Value>,
        source: Source,
    },
    Exists {
        obj: ObjId,
        saw: bool,
    },
    Members {
        unit: SymbolId,
        saw: usize,
        digest: u64,
        source: Source,
    },
    Reach {
        from: Option<ObjId>,
        relation: SymbolId,
        saw: usize,
        digest: u64,
        source: Source,
    },
    Edges {
        relation: SymbolId,
        saw: usize,
        digest: u64,
    },
    /// The instances a unique index says hold one value. Recorded when a caller asks *before* creating, which
    /// is the only way a uniqueness promise can be defended: the write set proves the new value is unique in
    /// the state this transaction holds, and this proves nobody else's transaction put it there meanwhile.
    Holders {
        field: SymbolId,
        value: Value,
        saw: usize,
        digest: u64,
    },
}

/// What distinguishes two observations. The first field of each variant is the identity of the fact; the
/// answer it carried is deliberately not part of the key, so asking twice records once.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Key {
    Cell(Focus, SymbolId),
    Exists(ObjId),
    Members(SymbolId),
    Reach(Option<ObjId>, SymbolId),
    Edges(SymbolId),
    Holders(SymbolId, u64),
}

/// Every fact one transaction read, deduplicated, with the subset that a later state contradicted.
#[derive(Clone, Debug, Default)]
pub struct ReadSet {
    facts: BTreeMap<Key, Fact>,
}

#[derive(Clone, PartialEq, Debug)]
struct Fact {
    seen: Observation,
    /// The state the log acknowledges now says otherwise. Set by
    /// [`isolation::compare`](crate::transaction::isolation::compare), which is the only code that re-reads a
    /// fact, and the reason a conflict can list what moved without a second pass over the read set.
    conflicted: bool,
}

/// What the activation's own markers said about the write set they bracketed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Marks {
    /// `TX.BEGIN` retired.
    pub began: bool,
    /// `TX.COMMIT` retired.
    pub decided: bool,
}

impl ReadSet {
    pub fn new() -> Self {
        ReadSet::default()
    }

    /// Take the execution engine's transcript into this set, converting each answer into the engine's own
    /// vocabulary as it goes.
    ///
    /// This is the only place the two subsystems meet, and the direction is the reason it is written this way:
    /// [`Trace`] says *what the state answered*, which the interpreter can know, and a
    /// read set says *what this commit is standing on*, which needs the digest routine and the version this
    /// subsystem holds. Execution never imports transaction, so the conversion is one-way and a change to the
    /// transcript's shape fails here rather than in a dispatch loop.
    pub fn absorb(&mut self, trace: &[Trace]) -> Marks {
        let mut marks = Marks::default();
        for event in trace {
            match event {
                Trace::Cell {
                    focus,
                    field,
                    saw,
                    derived,
                } => self.cell(*focus, *field, saw.clone(), source(*derived)),
                Trace::Exists { obj, saw } => self.exists(*obj, *saw),
                Trace::Members { unit, ids, derived } => self.members(*unit, ids, source(*derived)),
                Trace::Reach {
                    from,
                    relation,
                    ids,
                    derived,
                } => self.reach(*from, *relation, ids, source(*derived)),
                Trace::Edges { relation, ends } => self.edges(*relation, ends),
                Trace::Began => marks.began = true,
                Trace::Decided => marks.decided = true,
            }
        }
        marks
    }

    pub fn cell(&mut self, focus: Focus, field: SymbolId, saw: Option<Value>, source: Source) {
        self.record(
            Key::Cell(focus, field),
            Observation::Cell {
                focus,
                field,
                saw: saw.clone(),
                source,
            },
        );
    }

    pub fn exists(&mut self, obj: ObjId, saw: bool) {
        self.record(Key::Exists(obj), Observation::Exists { obj, saw });
    }

    pub fn members(&mut self, unit: SymbolId, ids: &[ObjId], source: Source) {
        self.record(
            Key::Members(unit),
            Observation::Members {
                unit,
                saw: ids.len(),
                digest: digest_ids(ids),
                source,
            },
        );
    }

    pub fn reach(
        &mut self,
        from: Option<ObjId>,
        relation: SymbolId,
        ids: &[ObjId],
        source: Source,
    ) {
        self.record(
            Key::Reach(from, relation),
            Observation::Reach {
                from,
                relation,
                saw: ids.len(),
                digest: digest_ids(ids),
                source,
            },
        );
    }

    pub fn edges(&mut self, relation: SymbolId, ends: &[(ObjId, ObjId)]) {
        self.record(
            Key::Edges(relation),
            Observation::Edges {
                relation,
                saw: ends.len(),
                digest: digest_edges(ends),
            },
        );
    }

    pub fn holders(&mut self, field: SymbolId, value: &Value, holders: &[ObjId]) {
        self.record(
            Key::Holders(field, digest_value(value)),
            Observation::Holders {
                field,
                value: value.clone(),
                saw: holders.len(),
                digest: digest_ids(holders),
            },
        );
    }

    /// Facts this transaction was told. Ordered, so two processes that read the same state produce the same
    /// report — a conflict whose list of moved facts came out in a hash's order could not be compared
    /// between two runs, which is the main thing a person does with one.
    pub fn facts(&self) -> impl Iterator<Item = &Observation> {
        self.facts.values().map(|fact| &fact.seen)
    }

    /// The cells read, with the region each was answered from. This is the half the execution engine needs:
    /// an instruction may not write a derived cell, and the only way to know which cells an activation wrote
    /// is to have watched it read them.
    pub fn cells(&self) -> impl Iterator<Item = (Focus, SymbolId, Option<&Value>, Source)> {
        self.facts.values().filter_map(|fact| match &fact.seen {
            Observation::Cell {
                focus,
                field,
                saw,
                source,
            } => Some((*focus, *field, saw.as_ref(), *source)),
            _ => None,
        })
    }

    pub fn len(&self) -> usize {
        self.facts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.facts.is_empty()
    }

    /// How many of the recorded facts were answered by a rule rather than by the graph. A report separates
    /// them, because "read 40 facts, 36 of them derived" tells a person where a slow call spent its time.
    pub fn derived_reads(&self) -> usize {
        self.facts
            .values()
            .filter(|fact| {
                matches!(
                    fact.seen,
                    Observation::Cell {
                        source: Source::Derived,
                        ..
                    } | Observation::Members {
                        source: Source::Derived,
                        ..
                    } | Observation::Reach {
                        source: Source::Derived,
                        ..
                    }
                )
            })
            .count()
    }

    pub fn authoritative_reads(&self) -> usize {
        self.facts.len() - self.derived_reads()
    }

    /// Mark a fact as contradicted by the state the log acknowledges. Internal to this subsystem: only
    /// [`isolation`](super::isolation) re-reads facts.
    pub(crate) fn mark(&mut self, key: &Observation) {
        if let Some(found) = key_of(key).and_then(|key| self.facts.get_mut(&key)) {
            found.conflicted = true;
        }
    }

    /// The facts a later state disagreed with, in the same order as [`facts`](Self::facts).
    pub fn conflicted(&self) -> impl Iterator<Item = &Observation> {
        self.facts
            .values()
            .filter(|fact| fact.conflicted)
            .map(|fact| &fact.seen)
    }

    /// How many facts the newer state contradicted. Zero alongside a conflict verdict means the log moved while
    /// every fact happened to survive, which is not evidence that committing is safe: an instance identity is a
    /// fact no read observes, which is why the version decides and the read set only explains.
    pub fn conflicts(&self) -> usize {
        self.facts.values().filter(|fact| fact.conflicted).count()
    }

    fn record(&mut self, key: Key, seen: Observation) {
        self.facts.entry(key).or_insert_with(|| Fact {
            seen,
            conflicted: false,
        });
    }
}

/// Whether an answer came from the graph or from a rule, in the vocabulary this subsystem uses.
fn source(derived: bool) -> Source {
    if derived {
        Source::Derived
    } else {
        Source::Authoritative
    }
}

/// The key an observation was stored under. Kept next to [`ReadSet::record`] rather than recomputed by each
/// caller, so the two cannot drift: a fact recorded under one key and looked up under another would make a
/// conflict invisible.
fn key_of(seen: &Observation) -> Option<Key> {
    Some(match seen {
        Observation::Cell {
            focus,
            field,
            saw,
            source,
        } => {
            // `record` is the only writer of this key, and the value it stored is the one this lookup
            // compares against; `mark` matches on the key alone, so the answer is not needed here.
            let _ = (saw, source);
            Key::Cell(*focus, *field)
        }
        Observation::Exists { obj, .. } => Key::Exists(*obj),
        Observation::Members { unit, .. } => Key::Members(*unit),
        Observation::Reach { from, relation, .. } => Key::Reach(*from, *relation),
        Observation::Edges { relation, .. } => Key::Edges(*relation),
        Observation::Holders {
            field,
            value,
            saw: _,
            digest: _,
        } => Key::Holders(*field, digest_value(value)),
    })
}

/// A digest over a set of identities. FNV-1a over the same 16 bytes [`ObjId`] is written down as, so two
/// processes holding the same set agree on the number without agreeing on anything else.
fn digest_ids(ids: &[ObjId]) -> u64 {
    let mut bytes = Vec::with_capacity(ids.len() * ObjId::SIZE);
    for id in ids {
        bytes.extend_from_slice(&id.to_bytes());
    }
    fingerprint(&bytes)
}

fn digest_edges(ends: &[(ObjId, ObjId)]) -> u64 {
    let mut bytes = Vec::with_capacity(ends.len() * 2 * ObjId::SIZE);
    for (from, to) in ends {
        bytes.extend_from_slice(&from.to_bytes());
        bytes.extend_from_slice(&to.to_bytes());
    }
    fingerprint(&bytes)
}

/// A digest over a value's canonical bytes. The same routine [`Indexes`](crate::memory::Indexes) keys on (its
/// private `key_of`), which is what lets a predicate read and an index lookup agree about `12.50` and `12.5`
/// being different facts.
fn digest_value(value: &Value) -> u64 {
    let mut bytes = Vec::new();
    // The digest is of the value's own encoding, so a scale change is a different key and a `Missing` never
    // stands in for an absent cell. `write_value`'s error case is a value the format cannot carry, which this
    // build refuses to store anyway; a digest of such a value is nothing a conflict could report.
    if let Ok(encoded) = crate::memory::write_value(value, "read set") {
        bytes = encoded;
    }
    fingerprint(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::fingerprint as symbol;

    fn field(name: &str) -> SymbolId {
        symbol(name)
    }

    #[test]
    fn asking_twice_records_one_fact_and_keeps_the_first_answer() {
        let stock = field("shop.prop.product.stock");
        let product = ObjId::new(field("shop.unit.product"), 1);
        let mut reads = ReadSet::new();
        reads.cell(
            Focus::Instance(product),
            stock,
            Some(Value::Int(3)),
            Source::Authoritative,
        );
        reads.cell(
            Focus::Instance(product),
            stock,
            Some(Value::Int(9)),
            Source::Authoritative,
        );
        assert_eq!(reads.len(), 1, "a fact read twice is one fact");
        let Observation::Cell { saw, source, .. } = reads.facts().next().expect("the cell") else {
            panic!("only a cell was recorded");
        };
        assert_eq!(
            *saw,
            Some(Value::Int(3)),
            "the transaction read 3, so 3 is what it read"
        );
        assert_eq!(*source, Source::Authoritative);
    }

    #[test]
    fn absence_and_refusal_are_different_facts() {
        let stock = field("shop.prop.product.stock");
        let ghost = ObjId::new(field("shop.unit.product"), 40);
        let mut reads = ReadSet::new();
        reads.cell(Focus::Instance(ghost), stock, None, Source::Authoritative);
        reads.cell(
            Focus::Instance(ghost),
            stock,
            Some(Value::Missing),
            Source::Authoritative,
        );
        assert_eq!(reads.len(), 1, "one cell, whichever answer it carried");
        let Observation::Cell { saw, .. } = reads.facts().next().expect("the cell") else {
            panic!("only a cell was recorded");
        };
        assert_eq!(
            *saw, None,
            "the answer the transaction met is the answer it is refused on"
        );
    }

    #[test]
    fn a_set_is_kept_as_a_digest_so_a_scan_costs_one_entry() {
        let unit = field("shop.unit.product");
        let ids: Vec<ObjId> = (1..=5_000).map(|seq| ObjId::new(unit, seq)).collect();
        let mut reads = ReadSet::new();
        reads.members(unit, &ids, Source::Authoritative);
        assert_eq!(reads.len(), 1);
        let Observation::Members { saw, digest, .. } = reads.facts().next().expect("the set")
        else {
            panic!("only a set was recorded");
        };
        assert_eq!(*saw, 5_000);
        // A different set of the same size is a different fact: a concurrent create and delete cannot slip
        // past a count.
        let mut moved = ids.clone();
        moved.pop();
        moved.push(ObjId::new(unit, 5_001));
        let mut other = ReadSet::new();
        other.members(unit, &moved, Source::Authoritative);
        let Observation::Members { digest: other, .. } = other.facts().next().expect("the set")
        else {
            panic!("only a set was recorded");
        };
        assert_ne!(digest, other, "same count, different identities");
    }

    #[test]
    fn the_same_value_at_two_scales_is_two_predicates() {
        // The read set keys a predicate on the index's own notion of a value, so it cannot disagree with the
        // index that answered it. `12.50` is not `12.5` there, and is not here either.
        let price = field("shop.prop.product.price");
        let holders = [ObjId::new(field("shop.unit.product"), 7)];
        let mut reads = ReadSet::new();
        reads.holders(price, &Value::decimal(1_250, 2), &holders);
        reads.holders(price, &Value::decimal(125, 1), &holders);
        assert_eq!(
            reads.len(),
            2,
            "a predicate on each of two spellings is two promises"
        );
        let Observation::Holders { value, saw, .. } = reads.facts().next().expect("a predicate")
        else {
            panic!("only predicates were recorded");
        };
        assert_eq!(
            *value,
            Value::decimal(1_250, 2),
            "and the report keeps the spelling that was asked"
        );
        assert_eq!(*saw, 1);
    }

    #[test]
    fn derived_reads_are_counted_apart_because_they_are_validated_apart() {
        let available = field("shop.prop.product.available");
        let product = ObjId::new(field("shop.unit.product"), 1);
        let mut reads = ReadSet::new();
        reads.cell(
            Focus::Instance(product),
            available,
            Some(Value::Int(4)),
            Source::Derived,
        );
        reads.cell(
            Focus::Instance(product),
            field("shop.prop.product.stock"),
            Some(Value::Int(4)),
            Source::Authoritative,
        );
        assert_eq!(reads.derived_reads(), 1);
        assert_eq!(reads.authoritative_reads(), 1);
        let cells: Vec<(Focus, SymbolId, Option<&Value>, Source)> = reads.cells().collect();
        assert_eq!(cells.len(), 2);
        assert!(
            cells
                .iter()
                .any(|(_, _, _, source)| { *source == Source::Derived }),
            "the cell view carries the source, which is what lets a write refuse a derived cell"
        );
    }

    #[test]
    fn marking_a_fact_leaves_the_rest_of_the_set_clean() {
        let stock = field("shop.prop.product.stock");
        let one = ObjId::new(field("shop.unit.product"), 1);
        let two = ObjId::new(field("shop.unit.product"), 2);
        let mut reads = ReadSet::new();
        reads.cell(
            Focus::Instance(one),
            stock,
            Some(Value::Int(3)),
            Source::Authoritative,
        );
        reads.cell(
            Focus::Instance(two),
            stock,
            Some(Value::Int(5)),
            Source::Authoritative,
        );
        reads.mark(&Observation::Cell {
            focus: Focus::Instance(one),
            field: stock,
            saw: Some(Value::Int(9)),
            source: Source::Authoritative,
        });
        assert_eq!(
            reads.conflicts(),
            1,
            "the other product's stock was not read wrongly"
        );
        assert_eq!(
            reads.len(),
            2,
            "a conflict is a mark on a fact, not a new fact"
        );
    }

    #[test]
    fn a_transcript_becomes_a_read_set_and_its_markers_stay_markers() {
        let unit = field("shop.unit.product");
        let stock = field("shop.prop.product.stock");
        let product = ObjId::new(unit, 1);
        let trace = vec![
            Trace::Began,
            Trace::field(Focus::Instance(product), stock, Some(Value::Int(3))),
            Trace::computed(
                Focus::Instance(product),
                field("shop.prop.product.available"),
                Value::Int(3),
            ),
            Trace::members(unit, vec![product]),
            Trace::Exists {
                obj: product,
                saw: true,
            },
            Trace::Decided,
        ];
        let mut reads = ReadSet::new();
        let marks = reads.absorb(&trace);
        assert_eq!(
            marks,
            Marks {
                began: true,
                decided: true
            }
        );
        assert_eq!(
            reads.len(),
            4,
            "the two markers bracket the facts; they are not facts the log can be compared to"
        );
        assert_eq!(reads.derived_reads(), 1, "one cell was a conclusion");
        assert_eq!(reads.authoritative_reads(), 3);
        let again = reads.absorb(&trace);
        assert!(again.began && again.decided);
        assert_eq!(
            reads.len(),
            4,
            "absorbing the same transcript twice changes nothing"
        );
    }
}
