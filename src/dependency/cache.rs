//! Derived answers, kept because producing one walked the state — and worth nothing once it moves.
//!
//! # Why this lives in the Reactive region
//!
//! A derived value is authoritative nowhere. It is a conclusion the runtime reached by reading cells, links and
//! membership, and the state keeps none of it ([`Record`](crate::memory::Record) has no `Recompute` variant for
//! exactly that reason). Recomputing a conclusion on every read is always correct and sometimes ruinous:
//! `customer.spent` sums every purchase's total, which sums every line. A cache is the difference between
//! "answered in the time of the closure" and "answered in the time of the write", and the whole of milestone 6's
//! second half is the discipline that lets the faster answer be trusted.
//!
//! # Why it is a sibling of the index and not a section of it
//!
//! [`Indexes`](crate::memory::Indexes) is a pure function of the graph: the same state gives the same index, and
//! it can be rebuilt and digested without asking anyone what an expression meant. A derived answer is a function
//! of the graph *and* of the definition's expressions, which the memory engine is forbidden to evaluate. Merging
//! the two would hand `Indexes::build` a caller-supplied evaluator and destroy the property that makes the index
//! trustworthy. So the cache inherits the *rules* — rebuilt on open, verified against the authoritative regions,
//! refused outright when the two disagree — as its own type, and
//! [`index`](crate::memory::index) records why it could not join that structure.
//!
//! # The guarantee is a missing method
//!
//! There is no `encode` here, and no `save`, and no caller can add one: [`Cache`] holds
//! [`Value`]s in a [`HashMap`] and is dropped when the process is. That is the same
//! guarantee the index gives, for a second reason — the index is not written because it is derivable, and the
//! cache is not written because writing it would make a stale answer survivable, which is the failure Design F
//! exists to prevent.
//!
//! # Exact values, not digests
//!
//! A basis stores the fact *as it was seen*: `shop.prop.line.quantity` of `line #3` was `4`. The plan for this
//! milestone sketched a `u64` digest per part, and it is worth saying why that was dropped: there is no canonical
//! value encoding below the memory engine (`Value` is encoded only inside a journal frame, with its own framing),
//! and `Value` is already [`Eq`], so an exact comparison costs nothing to state and loses nothing to a hash. The
//! real gain is in the report: a digest can say *a basis cell moved* and a value can say *this one, from four to
//! five* — which is the lesson milestone 5 learned about [`Movement`](crate::transaction::Movement).
//!
//! # Refusing is the only healing allowed
//!
//! [`Cache::answer`] re-asks the basis through [`Observed`] and serves nothing it cannot justify. A caller cannot
//! leave a stale answer served by forgetting to pass a change set, because the basis check refuses independently.
//! [`Cache::settle`] is the fast path — the schedule says which answers died, so they go — and the basis is the
//! unfalsifiable backstop that catches the case the schedule missed. When the backstop fires, that is a report
//! ([`UAR062`](crate::diagnostic::code::DEP_ANSWER_STALE)), not a silent repair, and a value that disagrees while
//! its basis still holds is a worse one
//! ([`UAR063`](crate::diagnostic::code::DEP_ANSWER_DIVERGED)) because it means this build evaluated one
//! declaration two ways.

use std::collections::HashMap;
use std::fmt;

use crate::definition::ir::ApplicationIr;
use crate::dependency::change::row;
use crate::dependency::error::{Error, Kind};
use crate::dependency::fact::Observer;
use crate::diagnostic::Loc;
use crate::identity::{ObjId, SymbolId};
use crate::value::Value;

/// Who an answer belongs to: one instance, or one edge.
///
/// A property derived on a unit is an answer about a row. A relation attribute derived on a link is an answer
/// about a *pair*, and keying it by either end would let two customers sharing a purchase overwrite each other's
/// answer — the same conflation [`Change`](crate::dependency::Change) refuses between a cell and
/// an edge, now in the cache's own key.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Held {
    Instance(ObjId),
    Edge {
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
    },
}

impl Held {
    pub fn instance(obj: ObjId) -> Held {
        Held::Instance(obj)
    }

    pub fn edge(relation: SymbolId, from: ObjId, to: ObjId) -> Held {
        Held::Edge { relation, from, to }
    }

    /// The instances this answer's truth depends on being there.
    pub fn objects(self) -> Vec<ObjId> {
        match self {
            Held::Instance(obj) => vec![obj],
            Held::Edge { from, to, .. } => {
                let mut objs = vec![from, to];
                objs.sort_unstable();
                objs.dedup();
                objs
            }
        }
    }

    /// The answer as a developer names it, paths rather than identities.
    pub fn describe(self, ir: &ApplicationIr) -> String {
        match self {
            Held::Instance(obj) => row(ir, obj),
            Held::Edge { relation, from, to } => format!(
                "{} -> {} of '{}'",
                row(ir, from),
                row(ir, to),
                ir.symbol_path(relation)
            ),
        }
    }
}

impl fmt::Display for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Held::Instance(obj) => write!(f, "{obj}"),
            Held::Edge { relation, from, to } => {
                write!(f, "{from} -{relation:#x}-> {to}")
            }
        }
    }
}

/// One authoritative fact an answer was computed from, recorded exactly as it was seen.
///
/// These are the reads [`Trace`](crate::execution::Trace) writes down, minus a derivation's own computed
/// cells — which are validated through the facts underneath them, the way
/// [`compare`](crate::transaction::isolation::compare) treats them — and minus the transaction markers, which
/// are not reads. One trace event becomes one part, with a cell split by what it stood on: a field of an
/// instance and an attribute of an edge are different facts about different things, which is the same
/// distinction [`Change`](crate::dependency::Change) draws and
/// [`Held`] keys an answer by.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Part {
    /// One cell of one instance. `saw: None` is the state declining to answer, which is a fact the answer
    /// relied on and not a gap in the record.
    Cell {
        field: SymbolId,
        obj: ObjId,
        saw: Option<Value>,
    },
    /// One attribute of one edge. The relation and both ends are carried, because this part is re-asked of a
    /// state that keys an edge by all three: the memory engine holds no definition, so it cannot infer from an
    /// attribute's symbol which relation it belongs to, and an endpoint plus a field would leave it guessing
    /// which of two sides was meant. Two relations joining the same pair differ by the attribute's symbol as
    /// well, which is the same distinction
    /// [`Change::Attribute`](crate::dependency::Change::Attribute) draws against
    /// [`Change::Cell`](crate::dependency::Change::Cell).
    Attribute {
        field: SymbolId,
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
        saw: Option<Value>,
    },
    /// Whether an instance existed.
    Exists { obj: ObjId, saw: bool },
    /// Which instances a unit held. A set: two scans of one membership in different orders are one fact.
    Members { unit: SymbolId, ids: Vec<ObjId> },
    /// Which instances one hop reached. `from: None` is the relation's whole far side.
    Reach {
        relation: SymbolId,
        from: Option<ObjId>,
        ids: Vec<ObjId>,
    },
    /// Every edge of a relation, both ends.
    Edges {
        relation: SymbolId,
        ends: Vec<(ObjId, ObjId)>,
    },
}

impl Part {
    pub fn cell(field: SymbolId, obj: ObjId, saw: Option<Value>) -> Part {
        Part::Cell { field, obj, saw }
    }

    pub fn attribute(
        field: SymbolId,
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
        saw: Option<Value>,
    ) -> Part {
        Part::Attribute {
            field,
            relation,
            from,
            to,
            saw,
        }
    }

    pub fn exists(obj: ObjId, saw: bool) -> Part {
        Part::Exists { obj, saw }
    }

    pub fn members(unit: SymbolId, ids: Vec<ObjId>) -> Part {
        Part::Members {
            unit,
            ids: sorted(ids),
        }
    }

    pub fn reach(relation: SymbolId, from: Option<ObjId>, ids: Vec<ObjId>) -> Part {
        Part::Reach {
            relation,
            from,
            ids: sorted(ids),
        }
    }

    pub fn edges(relation: SymbolId, ends: Vec<(ObjId, ObjId)>) -> Part {
        Part::Edges {
            relation,
            ends: sorted(ends),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Part::Cell { .. } => "cell",
            Part::Attribute { .. } => "attribute",
            Part::Exists { .. } => "existence",
            Part::Members { .. } => "membership",
            Part::Reach { .. } => "reach",
            Part::Edges { .. } => "edges",
        }
    }

    /// The readable form, for a report that has the IR and has to say which fact moved.
    pub fn describe(&self, ir: &ApplicationIr) -> String {
        match self {
            Part::Cell { field, obj, saw } => format!(
                "the field '{}' of {} was {}",
                ir.symbol_path(*field),
                row(ir, *obj),
                saw.as_ref().map_or_else(
                    || "unreadable (the state refused to answer)".to_string(),
                    |value| value.render()
                )
            ),
            Part::Attribute {
                field,
                relation,
                from,
                to,
                saw,
            } => format!(
                "the attribute '{}' of the '{}' edge {} -> {} was {}",
                ir.symbol_path(*field),
                ir.symbol_path(*relation),
                row(ir, *from),
                row(ir, *to),
                saw.as_ref().map_or_else(
                    || "unreadable (the state refused to answer)".to_string(),
                    |value| value.render()
                )
            ),
            Part::Exists { obj, saw } => format!(
                "{} was read as {}",
                row(ir, *obj),
                if *saw { "there" } else { "absent" }
            ),
            Part::Members { unit, ids } => format!(
                "'{}' held {} instance(s): {}",
                ir.symbol_path(*unit),
                ids.len(),
                ids.iter()
                    .map(|obj| row(ir, *obj))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Part::Reach {
                relation,
                from,
                ids,
            } => format!(
                "'{}' from {} reached {}",
                ir.symbol_path(*relation),
                from.map_or_else(|| "anywhere".to_string(), |obj| row(ir, obj)),
                ids.iter()
                    .map(|obj| row(ir, *obj))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Part::Edges { relation, ends } => format!(
                "'{}' held {} edge(s): {}",
                ir.symbol_path(*relation),
                ends.len(),
                ends.iter()
                    .map(|(from, to)| format!("{} -> {}", row(ir, *from), row(ir, *to)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

impl fmt::Display for Part {
    /// Structural, for a refusal a caller has to build without an IR at hand.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Part::Cell { field, obj, saw } => write!(
                f,
                "cell {field:#x}@{obj} = {}",
                saw.as_ref()
                    .map_or_else(|| "nothing".to_string(), |value| value.render())
            ),
            Part::Attribute {
                field,
                relation,
                from,
                to,
                saw,
            } => write!(
                f,
                "attribute {field:#x} of {relation:#x}@{from}->{to} = {}",
                saw.as_ref()
                    .map_or_else(|| "nothing".to_string(), |value| value.render())
            ),
            Part::Exists { obj, saw } => write!(f, "existence {obj} = {saw}"),
            Part::Members { unit, ids } => {
                write!(f, "membership {unit:#x} = {} instance(s)", ids.len())
            }
            Part::Reach {
                relation,
                from,
                ids,
            } => write!(
                f,
                "reach {relation:#x} from {} = {} instance(s)",
                from.map_or("-".to_string(), |obj| obj.to_string()),
                ids.len()
            ),
            Part::Edges { relation, ends } => {
                write!(f, "edges {relation:#x} = {} pair(s)", ends.len())
            }
        }
    }
}

fn sorted<T: Ord>(mut items: Vec<T>) -> Vec<T> {
    items.sort_unstable();
    items.dedup();
    items
}

/// Everything one answer was computed from, in no particular order because each part is a set or a cell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Basis {
    parts: Vec<Part>,
}

impl Basis {
    pub fn new() -> Basis {
        Basis::default()
    }

    /// Record one read the answer relied on. Duplicate readings of one fact are one part: a derivation that
    /// visited the same cell twice has learned nothing extra, and storing it twice would double the work of
    /// every verification pass.
    pub fn push(&mut self, part: Part) {
        if !self.parts.contains(&part) {
            self.parts.push(part);
        }
    }

    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    pub fn len(&self) -> usize {
        self.parts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// One line per fact, in record order.
    pub fn describe(&self, ir: &ApplicationIr) -> Vec<String> {
        self.parts.iter().map(|part| part.describe(ir)).collect()
    }
}

/// One cached answer: the value, the facts behind it, and the version it was true at.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    pub value: Value,
    pub basis: Basis,
    /// The acknowledged version this was computed against. A caller may not offer an answer from a later,
    /// unacknowledged one — see [`Cache::note`].
    pub at: u64,
}

impl Entry {
    pub fn new(value: Value, basis: Basis, at: u64) -> Entry {
        Entry { value, basis, at }
    }

    /// The first fact this answer was computed from that the state no longer answers the same way.
    pub fn moved(&self, observer: Observer, held: Held, seen: &dyn Observed) -> Option<Moved> {
        for part in self.basis.parts() {
            let now = seen.look(part);
            if &now != part {
                return Some(Moved {
                    observer,
                    held,
                    was: part.clone(),
                    now,
                });
            }
        }
        None
    }
}

/// The one part that spoiled an answer, with both answers, so the report can name what moved instead of noticing
/// that something did.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Moved {
    pub observer: Observer,
    pub held: Held,
    pub was: Part,
    pub now: Part,
}

impl Moved {
    pub fn describe(&self, ir: &ApplicationIr) -> String {
        format!(
            "{} of {} was computed from {}, which now reads {}",
            observer_name(ir, self.observer),
            self.held.describe(ir),
            self.was.describe(ir),
            self.now.describe(ir)
        )
    }

    /// The refusal to serve, as the dependency engine reports it: [`code::DEP_ANSWER_STALE`](crate::diagnostic::code::DEP_ANSWER_STALE).
    ///
    /// Constructed here rather than at the call site so a stale basis cannot be described as some other kind of
    /// failure by a caller in a hurry.
    pub fn error(&self, at: Loc, site: &'static str) -> Error {
        Error::new(
            Kind::AnswerStale,
            at,
            site,
            format!(
                "the {} answer for {} was computed from {self_was}, which now reads {self_now}",
                self.observer.role(),
                self.held,
                self_was = self.was,
                self_now = self.now
            ),
        )
    }
}

/// What the authoritative state answers for a recorded fact, asked again now.
///
/// Dependency defines the trait and the engines implement it, which is what keeps the edge pointing the right
/// way: the cache can re-ask a basis without knowing that a page, a journal or a frame is on the other side of
/// the question. A state with no answer must give the answer an absent fact has — `None` for a cell, `false` for
/// an existence, the empty set for a membership or a hop — because an instance that was deleted really does stop
/// holding a value, and that is precisely the movement the basis is meant to catch.
pub trait Observed {
    fn look(&self, fact: &Part) -> Part;
}

/// What the cache says about one answer, which is a different question from what it says about its trustworthiness.
#[derive(Debug)]
pub enum Answer<'a> {
    /// Every part of the basis still holds. The value may be served, and the hit counted.
    Serve(&'a Entry),
    /// An answer was on file and its basis moved. The entry is dropped rather than served, and the part that
    /// moved comes along so the caller can say why it recomputed.
    ///
    /// Boxed because a stale answer is the rare branch: an entry holding two recorded facts, each carrying a
    /// value and two identities, would otherwise set the size of every answer the cache gives — including the
    /// `Absent` one a host with no cache returns on every question.
    Stale(Box<Moved>),
    /// Nothing was ever cached for this answer.
    Absent,
}

impl<'a> Answer<'a> {
    pub fn is_serve(&self) -> bool {
        matches!(self, Answer::Serve(_))
    }

    /// The cached value, when there is one to serve.
    pub fn value(&self) -> Option<&'a Value> {
        match self {
            Answer::Serve(entry) => Some(&entry.value),
            _ => None,
        }
    }
}

/// The derived answers this process is holding, and the counters that make the holding visible.
///
/// `Clone` because a store clones itself: [`Runtime::invoke`](crate::execution::Runtime::invoke) snapshots the
/// host before an activation and restores it when one traps, so a call that failed takes its cache notes back
/// with it and leaves the answers that were true before it started. Nothing durable is involved either way —
/// this map is why the region is called derived.
#[derive(Clone, Debug, Default)]
pub struct Cache {
    entries: HashMap<(Observer, Held), Entry>,
    hits: usize,
    misses: usize,
    dropped: usize,
}

impl Cache {
    pub fn new() -> Cache {
        Cache::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Answers served because their basis held.
    pub fn hits(&self) -> usize {
        self.hits
    }

    /// Questions asked that could not be answered from the cache — a miss either because nothing was there or
    /// because something there had to be thrown away.
    pub fn misses(&self) -> usize {
        self.misses
    }

    /// Answers thrown away: settled against a schedule, found stale, or cleared with the region.
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// The entry on file, without asking the state anything. For a report that must show what is held.
    pub fn get(&self, observer: Observer, held: Held) -> Option<&Entry> {
        self.entries.get(&(observer, held))
    }

    pub fn holds(&self, observer: Observer, held: Held) -> bool {
        self.entries.contains_key(&(observer, held))
    }

    /// Ask for an answer, and serve it only if every fact behind it still reads the same.
    pub fn answer(&mut self, observer: Observer, held: Held, seen: &dyn Observed) -> Answer<'_> {
        // The judgement is taken on one borrow and the mutation happens after it, because a report that names
        // the part which moved and a served entry cannot both be holding the map.
        let moved = match self.entries.get(&(observer, held)) {
            None => {
                self.misses += 1;
                return Answer::Absent;
            }
            Some(entry) => entry.moved(observer, held, seen),
        };
        match moved {
            None => {
                self.hits += 1;
                Answer::Serve(&self.entries[&(observer, held)])
            }
            Some(moved) => {
                // Dropped now rather than kept and skipped: the basis is known to be false, so the entry can
                // never serve again, and leaving it would let `len` describe answers that do not exist.
                self.entries.remove(&(observer, held));
                self.dropped += 1;
                self.misses += 1;
                Answer::Stale(Box::new(moved))
            }
        }
    }

    /// Take an answer a caller computed, refusing one the log has not acknowledged.
    ///
    /// `acknowledged` is the version the state the caller read is actually at. An answer computed at a later one
    /// describes a write that may still be refused — a version that may never exist — and caching it would make
    /// a refused transaction look committed, which is the exact confusion milestone 5's staging state exists to
    /// prevent. Reported as
    /// [`DEP_ANSWER_UNCOMMITTED`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED), the only one of the three
    /// dependency failures that is the caller's own fault.
    pub fn note(
        &mut self,
        observer: Observer,
        held: Held,
        entry: Entry,
        acknowledged: u64,
        at: Loc,
        site: &'static str,
    ) -> Result<(), Error> {
        if entry.at > acknowledged {
            return Err(Error::new(
                Kind::AnswerUncommitted,
                at,
                site,
                format!(
                    "an answer for {}/{} computed at version {} was offered while the log is at {}",
                    observer.role(),
                    held,
                    entry.at,
                    acknowledged
                ),
            ));
        }
        // An answer the caller recomputed replaces the one on file, including a stale one already dropped by
        // `answer`: the newest justified value at the newest acknowledged version is the only thing worth keeping.
        self.entries.insert((observer, held), entry);
        Ok(())
    }

    /// Throw away exactly the answers a schedule reached, and report how many went.
    ///
    /// The list comes from [`Schedule::answers`](crate::dependency::Schedule::answers) rather than from a
    /// graph walk inside this type, so the cache cannot disagree with the scheduler about what reached what: there
    /// is one reach rule, and it is [`DependencyGraph`](crate::dependency::DependencyGraph)'s.
    pub fn settle(&mut self, reached: &[(Observer, Held)]) -> usize {
        let mut gone = 0;
        for (observer, held) in reached {
            if self.entries.remove(&(*observer, *held)).is_some() {
                gone += 1;
            }
        }
        self.dropped += gone;
        gone
    }

    /// Throw away everything, and report how much. A recovery replay that rebuilt the state did so without ever
    /// seeing the answers that used to describe it, so none of them may be served again.
    pub fn clear(&mut self) -> usize {
        let gone = self.entries.len();
        self.entries.clear();
        self.dropped += gone;
        gone
    }

    /// Re-ask every basis and, where it holds, re-evaluate the answer.
    ///
    /// Two failures and they mean different things. A basis that has moved means the settle pass missed an
    /// entry: the answer is wrong about the state and this build's change tracking is what has to be believed
    /// less ([`DEP_ANSWER_STALE`](crate::diagnostic::code::DEP_ANSWER_STALE)). A basis that holds while the value
    /// disagrees means one declaration was evaluated two ways over one state
    /// ([`DEP_ANSWER_DIVERGED`](crate::diagnostic::code::DEP_ANSWER_DIVERGED)) — nothing to do with the caller,
    /// and nothing healed here, because the disagreement is the evidence.
    ///
    /// Keys are sorted before anything is read, so the first refusal a run reports is the same refusal the next
    /// run reports. A stale entry is dropped *as it is reported* and not before: the check must not be preceded
    /// by the sweeping it is auditing, or an answer the change tracking missed would be repaired instead of
    /// found.
    pub fn verify(
        &mut self,
        seen: &dyn Observed,
        recompute: &mut dyn FnMut(Observer, Held) -> Option<Value>,
        site: &'static str,
    ) -> Result<(), Error> {
        let mut keys: Vec<(Observer, Held)> = self.entries.keys().copied().collect();
        keys.sort_unstable();
        for (observer, held) in keys {
            let entry = &self.entries[&(observer, held)];
            let at = Loc::key(vec![
                crate::diagnostic::Key::name("reactive"),
                crate::diagnostic::Key::name(format!("{observer} {held}")),
            ]);
            if let Some(moved) = entry.moved(observer, held, seen) {
                let error = moved.error(at, site);
                self.entries.remove(&(observer, held));
                self.dropped += 1;
                return Err(error);
            }
            match recompute(observer, held) {
                Some(value) if value == entry.value => {}
                Some(value) => {
                    return Err(Error::new(
                        Kind::AnswerDiverged,
                        at,
                        site,
                        format!(
                            "the {} answer for {} was {} and re-evaluates to {} while every fact behind it still \
                             reads the same",
                            observer.role(),
                            held,
                            entry.value.render(),
                            value.render()
                        ),
                    ));
                }
                // The caller cannot say what the answer is right now — no plan for this observer, an instance
                // gone from a region the schedule has not been told about. An unanswerable re-check is not
                // evidence of disagreement, and pretending otherwise would fail a store for a caller's gap.
                None => {}
            }
        }
        Ok(())
    }

    /// Every answer on file, ordered, for a report that has to show what the region holds.
    pub fn describe(&self, ir: &ApplicationIr) -> Vec<String> {
        let mut keys: Vec<(Observer, Held)> = self.entries.keys().copied().collect();
        keys.sort_unstable();
        keys.into_iter()
            .map(|(observer, held)| {
                let entry = &self.entries[&(observer, held)];
                format!(
                    "{} of {} = {} at version {}, from {} fact(s)",
                    observer_name(ir, observer),
                    held.describe(ir),
                    entry.value.render(),
                    entry.at,
                    entry.basis.len()
                )
            })
            .collect()
    }
}

/// An observer named by path, because `derived:0000abcd` is not a thing an author recognises.
fn observer_name(ir: &ApplicationIr, observer: Observer) -> String {
    format!(
        "{} '{}'",
        observer.role(),
        ir.symbol_path(observer.symbol())
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::code;
    use crate::identity::fingerprint;

    fn sym(text: &str) -> SymbolId {
        fingerprint(text)
    }

    /// A state that answers the six questions a basis can ask, holding nothing it was never told.
    #[derive(Default)]
    struct Seen {
        cells: HashMap<(SymbolId, ObjId), Option<Value>>,
        attributes: HashMap<(SymbolId, ObjId, ObjId), Option<Value>>,
        exists: HashMap<ObjId, bool>,
        members: HashMap<SymbolId, Vec<ObjId>>,
        reach: HashMap<(SymbolId, Option<ObjId>), Vec<ObjId>>,
        edges: HashMap<SymbolId, Vec<(ObjId, ObjId)>>,
    }

    impl Observed for Seen {
        fn look(&self, fact: &Part) -> Part {
            match fact {
                Part::Cell { field, obj, .. } => Part::Cell {
                    field: *field,
                    obj: *obj,
                    saw: self.cells.get(&(*field, *obj)).cloned().flatten(),
                },
                Part::Attribute {
                    field,
                    relation,
                    from,
                    to,
                    ..
                } => Part::Attribute {
                    field: *field,
                    relation: *relation,
                    from: *from,
                    to: *to,
                    saw: self
                        .attributes
                        .get(&(*field, *from, *to))
                        .cloned()
                        .flatten(),
                },
                Part::Exists { obj, .. } => Part::Exists {
                    obj: *obj,
                    saw: self.exists.get(obj).copied().unwrap_or(false),
                },
                Part::Members { unit, .. } => {
                    Part::members(*unit, self.members.get(unit).cloned().unwrap_or_default())
                }
                Part::Reach { relation, from, .. } => Part::reach(
                    *relation,
                    *from,
                    self.reach
                        .get(&(*relation, *from))
                        .cloned()
                        .unwrap_or_default(),
                ),
                Part::Edges { relation, .. } => Part::edges(
                    *relation,
                    self.edges.get(relation).cloned().unwrap_or_default(),
                ),
            }
        }
    }

    fn stock() -> SymbolId {
        sym("shop.prop.product.stock")
    }

    fn product() -> SymbolId {
        sym("shop.unit.product")
    }

    fn row1() -> ObjId {
        ObjId::new(product(), 1)
    }

    fn row2() -> ObjId {
        ObjId::new(product(), 2)
    }

    fn available() -> Observer {
        Observer::Derived(sym("shop.prop.product.available"))
    }

    /// An answer of four available units, computed from stock=5 on its own row and stock absent on the next.
    fn entry(at: u64) -> Entry {
        let mut basis = Basis::new();
        basis.push(Part::cell(stock(), row1(), Some(Value::Int(5))));
        basis.push(Part::cell(stock(), row2(), None));
        Entry::new(Value::Int(4), basis, at)
    }

    fn holding() -> Seen {
        let mut seen = Seen::default();
        seen.cells.insert((stock(), row1()), Some(Value::Int(5)));
        seen
    }

    #[test]
    fn a_basis_that_still_holds_serves_the_answer_and_counts_a_hit() {
        let mut cache = Cache::new();
        cache
            .note(
                available(),
                Held::instance(row1()),
                entry(3),
                3,
                Loc::Whole,
                "cache",
            )
            .expect("version 3 is acknowledged");
        assert_eq!(cache.len(), 1);
        let answer = cache.answer(available(), Held::instance(row1()), &holding());
        assert!(answer.is_serve(), "{answer:?}");
        assert_eq!(answer.value(), Some(&Value::Int(4)));
        assert_eq!(cache.hits(), 1);
        assert_eq!(cache.misses(), 0);
        assert_eq!(cache.len(), 1, "a served answer stays on file");
        // The second part of this basis is a refusal — the state declined to answer for `product #2` — and a
        // refusal that is asked again and comes back a refusal is the basis holding rather than moving.
        let mut asked_again = holding();
        asked_again.cells.insert((stock(), row2()), None);
        assert!(matches!(
            cache.answer(available(), Held::instance(row1()), &asked_again),
            Answer::Serve(_)
        ));
        assert_eq!(cache.hits(), 2);
        // And the same part turning into an answer is a change: absent and present are two different facts.
        let mut answered = holding();
        answered
            .cells
            .insert((stock(), row2()), Some(Value::Int(2)));
        let stale = cache.answer(available(), Held::instance(row1()), &answered);
        let Answer::Stale(moved) = &stale else {
            panic!("a cell that went from unread to 2 spoiled the answer: {stale:?}");
        };
        assert_eq!(moved.was, Part::cell(stock(), row2(), None));
        assert_eq!(cache.misses(), 1);
    }

    #[test]
    fn a_basis_that_moves_is_reported_and_never_served() {
        let mut cache = Cache::new();
        cache
            .note(
                available(),
                Held::instance(row1()),
                entry(3),
                3,
                Loc::Whole,
                "cache",
            )
            .expect("acknowledged");
        let mut moved_on = holding();
        moved_on
            .cells
            .insert((stock(), row1()), Some(Value::Int(1)));
        let answer = cache.answer(available(), Held::instance(row1()), &moved_on);
        let Answer::Stale(moved) = &answer else {
            panic!("a cell that went from 5 to 1 must not serve: {answer:?}");
        };
        assert_eq!(moved.was, Part::cell(stock(), row1(), Some(Value::Int(5))));
        assert_eq!(moved.now, Part::cell(stock(), row1(), Some(Value::Int(1))));
        assert_eq!(moved.observer, available());
        assert_eq!(moved.held, Held::instance(row1()));
        // The entry is gone rather than skipped, so the next question is an honest miss.
        assert_eq!(cache.len(), 0);
        assert!(cache.is_empty());
        assert_eq!(cache.misses(), 1);
        assert_eq!(cache.dropped(), 1);
        assert!(matches!(
            cache.answer(available(), Held::instance(row1()), &moved_on),
            Answer::Absent
        ));
    }

    #[test]
    fn an_edge_attribute_expires_on_the_pair_it_was_read_from() {
        // A derived relation attribute is a fact about an edge, and the basis has to say which one: keying it by
        // an endpoint would let a customer's own field expire an answer that was computed from the edge to a
        // product, and would hide the movement when the attribute itself changed.
        let customer = ObjId::new(sym("shop.unit.customer"), 1);
        let wishlist = sym("shop.rel.wishlist");
        let rank = sym("shop.attr.wishlist.rank");
        let edge = Held::edge(wishlist, customer, row1());
        let mut cache = Cache::new();
        let mut basis = Basis::new();
        basis.push(Part::attribute(
            rank,
            wishlist,
            customer,
            row1(),
            Some(Value::Int(3)),
        ));
        cache
            .note(
                available(),
                edge,
                Entry::new(Value::Int(3), basis, 5),
                5,
                Loc::Whole,
                "cache",
            )
            .expect("acknowledged");
        let mut unchanged = Seen::default();
        unchanged
            .attributes
            .insert((rank, customer, row1()), Some(Value::Int(3)));
        assert!(
            cache.answer(available(), edge, &unchanged).is_serve(),
            "the same attribute of the same pair is the same fact"
        );
        // The same field held by the same instance as a *cell* is a different fact, and re-asking it cannot
        // settle the edge's part: `Frame::owns` refuses a stored field at an edge focus, so this is the shape
        // where a careless key would have merged the two.
        let mut only_the_cell = Seen::default();
        only_the_cell
            .cells
            .insert((rank, customer), Some(Value::Int(3)));
        let answer = cache.answer(available(), edge, &only_the_cell);
        let Answer::Stale(moved) = &answer else {
            panic!("a cell is not the attribute of an edge: {answer:?}");
        };
        assert_eq!(
            moved.was,
            Part::attribute(rank, wishlist, customer, row1(), Some(Value::Int(3)))
        );
        assert_eq!(
            moved.now,
            Part::attribute(rank, wishlist, customer, row1(), None)
        );
    }

    #[test]
    fn an_answer_from_an_unacknowledged_version_is_refused() {
        // UAR064 on the real staging shape: the caller computed at a version the log has not agreed to.
        let mut cache = Cache::new();
        let refused = cache
            .note(
                available(),
                Held::instance(row1()),
                entry(4),
                3,
                Loc::Whole,
                "cache",
            )
            .expect_err("version 4 does not exist yet");
        assert_eq!(refused.kind, Kind::AnswerUncommitted);
        assert!(refused.kind.is_caller_fault());
        assert_eq!(refused.kind.code(), code::DEP_ANSWER_UNCOMMITTED);
        assert_eq!(cache.len(), 0, "a refusal stores nothing");
        // And the same answer succeeds once the log has caught up, which is the whole remedy.
        cache
            .note(
                available(),
                Held::instance(row1()),
                entry(4),
                4,
                Loc::Whole,
                "cache",
            )
            .expect("version 4 is acknowledged now");
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn settling_drops_exactly_the_answers_that_were_reached() {
        let mut cache = Cache::new();
        for obj in [row1(), row2()] {
            cache
                .note(
                    available(),
                    Held::instance(obj),
                    entry(1),
                    1,
                    Loc::Whole,
                    "cache",
                )
                .expect("acknowledged");
        }
        let gone = cache.settle(&[(available(), Held::instance(row1()))]);
        assert_eq!(gone, 1, "one answer was reached, so one answer went");
        assert!(
            cache.holds(available(), Held::instance(row2())),
            "the unreached row survives — that is the entire point of narrowing"
        );
        assert_eq!(cache.dropped(), 1);
        assert_eq!(cache.clear(), 1);
        assert!(cache.is_empty());
        assert_eq!(cache.dropped(), 2);
        assert_eq!(
            cache.settle(&[]),
            0,
            "an empty schedule invalidates nothing"
        );
    }

    #[test]
    fn a_basis_records_a_set_and_not_a_scan_order() {
        // Two derivations that visited the same membership in opposite orders relied on one fact.
        let units = vec![row2(), row1()];
        let mut forwards = Basis::new();
        forwards.push(Part::members(product(), vec![row1(), row2()]));
        let mut backwards = Basis::new();
        backwards.push(Part::members(product(), units));
        assert_eq!(forwards, backwards);
        // And a repeated read of one cell is one part, not two to re-ask on every verification.
        let mut twice = Basis::new();
        twice.push(Part::cell(stock(), row1(), Some(Value::Int(5))));
        twice.push(Part::cell(stock(), row1(), Some(Value::Int(5))));
        assert_eq!(twice.len(), 1);
    }

    #[test]
    fn a_moved_basis_and_a_disagreeing_value_are_two_different_reports() {
        // UAR062: the settle pass missed an entry, so the basis itself has to refuse it.
        let mut cache = Cache::new();
        cache
            .note(
                available(),
                Held::instance(row1()),
                entry(1),
                1,
                Loc::Whole,
                "cache",
            )
            .expect("acknowledged");
        let mut moved_on = holding();
        moved_on
            .cells
            .insert((stock(), row1()), Some(Value::Int(9)));
        let stale = cache
            .verify(&moved_on, &mut |_, _| Some(Value::Int(4)), "verify")
            .expect_err("the basis no longer holds");
        assert_eq!(stale.kind, Kind::AnswerStale);
        assert_eq!(stale.kind.code(), code::DEP_ANSWER_STALE);
        assert!(
            !stale.kind.is_caller_fault(),
            "a caller cannot repair this build's change tracking"
        );
        assert_eq!(
            cache.len(),
            0,
            "a stale answer goes as it is reported: an entry known false must not be counted as one the \
             region holds"
        );

        // UAR063: every basis cell still matches, and the answer is still not the one the derivation gives.
        let mut cache = Cache::new();
        cache
            .note(
                available(),
                Held::instance(row1()),
                entry(1),
                1,
                Loc::Whole,
                "cache",
            )
            .expect("acknowledged");
        let diverged = cache
            .verify(&holding(), &mut |_, _| Some(Value::Int(7)), "verify")
            .expect_err("the same cells gave two answers");
        assert_eq!(diverged.kind, Kind::AnswerDiverged);
        assert_eq!(diverged.kind.code(), code::DEP_ANSWER_DIVERGED);
        assert!(diverged.detail.contains("7") && diverged.detail.contains("4"));
        assert!(
            cache.verify(&holding(), &mut |_, _| None, "verify").is_ok(),
            "a caller that cannot re-evaluate is not evidence of a defect"
        );
        assert_eq!(
            cache.len(),
            1,
            "a divergence is a finding and not something this repairs: dropping the entry would delete the \
             evidence and let the same question report the same defect again as though it were new"
        );
    }

    #[test]
    fn an_edge_answer_is_keyed_by_the_pair_and_not_by_either_end() {
        // The bug this prevents: two customers sharing one purchase overwriting each other's rank.
        let rank = Observer::Derived(sym("shop.attr.wishlist.added_rank"));
        let first = Held::edge(sym("shop.rel.bought"), row1(), row2());
        let second = Held::edge(sym("shop.rel.bought"), row2(), row1());
        assert_ne!(
            first, second,
            "the direction is part of the answer's identity"
        );
        let mut cache = Cache::new();
        cache
            .note(
                rank,
                first,
                Entry::new(Value::Int(1), Basis::new(), 1),
                1,
                Loc::Whole,
                "cache",
            )
            .expect("acknowledged");
        cache
            .note(
                rank,
                second,
                Entry::new(Value::Int(2), Basis::new(), 1),
                1,
                Loc::Whole,
                "cache",
            )
            .expect("acknowledged");
        assert_eq!(cache.len(), 2, "one purchase, two ends, two answers");
        assert_eq!(
            cache.answer(rank, second, &Seen::default()).value(),
            Some(&Value::Int(2))
        );
        assert_eq!(
            cache.answer(rank, first, &Seen::default()).value(),
            Some(&Value::Int(1)),
            "the other end's answer is untouched"
        );
        assert_eq!(first.objects(), vec![row1(), row2()]);
        assert_eq!(second.objects(), vec![row1(), row2()]);
    }
}
