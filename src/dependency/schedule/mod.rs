//! The runtime half of reach: which *instances* a real write set obliges the engine to rebuild.
//!
//! # What [`DependencyGraph::impact`](crate::dependency::graph::DependencyGraph::impact) cannot answer
//!
//! `impact` returns declarations, in order, and that is the whole of what a compiler can know: `purchase.total`
//! must be rebuilt before `customer.spent`. A call that changed one line of one order does not need every order's
//! total, and a runtime that asks "which derivations?" when it should ask "which *answers*?" has no way to be
//! minimal â€” it can only be conservative, and conservatism at the declaration level means recomputing a unit. A
//! [`Schedule`] is the same walk at instance granularity: the closure of one [`Delta`](crate::dependency::Delta), narrowed to the rows the
//! change actually reached, in the graph's order, with the reason each entry is in it.
//!
//! # One graph, two granularities
//!
//! Nothing here re-derives what depends on what. The sequence comes from [`DependencyGraph::order`](crate::dependency::graph::DependencyGraph::order), the edges
//! from [`DependencyGraph::reads`](crate::dependency::graph::DependencyGraph::reads) and [`DependencyGraph::waits_for`](crate::dependency::graph::DependencyGraph::waits_for), and the closure rule is the same "walk
//! through a node it has already queued" that `impact` uses. What milestone 6 adds is the *subject* of each entry,
//! which the static graph has no way to name because a subject is a fact about live state and not about a
//! definition.
//!
//! # Narrowing is three rules and an escape hatch, and the hatch is reported
//!
//! A subject set is either named by the change, or reached over one link the observer itself declares that it
//! reads, or neither is possible and the observer's unit is swept. The last case is recorded as [`Via::Swept`],
//! counted against the budget, and visible in the report, because a silent sweep is the "recompute the unit"
//! approximation [`fact`](crate::dependency::fact) exists to forbid, dressed up as an incremental answer. Sweeping
//! honestly turns it into a number a developer can see and a definition can fix by declaring the traversal it
//! actually relies on.
//!
//! The middle rule is what makes the two-relations case work: `customer.spent` is reached by a change to a
//! `line`'s quantity through *two* hops, but no entry needs two hops, because the hop is always from the source
//! the consumer reads to the consumer's own rows, and the intermediate derivation supplies the instances. The
//! schedule is walked in graph order, so by the time `customer.spent` is narrowed, `purchase.total`'s reached
//! purchases are already concrete facts.
//!
//! # The budget refuses; it never truncates
//!
//! [`DependencyGraph::schedule`](crate::dependency::graph::DependencyGraph::schedule) stops when the subjects exceed `budget` and reports [`Refusal::Impact`] with the
//! count it reached. Truncating instead would produce a *partial* recomputation reported as success, which is the
//! one outcome worse than an expensive one: a stale value arriving with an exit code of zero.

use crate::definition::ir::ApplicationIr;
use crate::dependency::cache::Held;
use crate::dependency::change::{Change, row};
use crate::dependency::fact::Observer;
use crate::identity::{ObjId, SymbolId};

mod graph;
#[cfg(test)]
mod tests;

/// The state a schedule may ask about while it narrows, and nothing else.
///
/// Four questions, all of them answers [`Indexes`](crate::memory::Indexes) already gives the memory engine and
/// [`Host`](crate::execution::Host) already gives the execution engine, restated as the *minimum* a scheduler
/// needs. Dependency defines the trait instead of importing either one, which is what keeps the edge pointing
/// downward: the scheduler asks which links exist, never what a value means, who may read it, or where it came
/// from.
pub trait Reach {
    /// Every instance of a unit, in identity order. Consulted only for a [`Via::Swept`] entry, which is the
    /// case this type exists to make visible rather than routine.
    fn members(&self, unit: SymbolId) -> Vec<ObjId>;

    /// The far ends of `relation` leaving `from`, in identity order.
    fn targets(&self, relation: SymbolId, from: ObjId) -> Vec<ObjId>;

    /// The near ends of `relation` arriving at `to`, in identity order.
    fn sources(&self, relation: SymbolId, to: ObjId) -> Vec<ObjId>;

    /// Every edge of a relation, ordered.
    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)>;
}

/// How an entry's subjects were reached from the change that obliged the work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Via {
    /// The change named these instances or edges itself.
    Named,
    /// One link the observer declares it reads carried the change from the named rows to these.
    Over(SymbolId),
    /// Nothing the observer declares narrows the reach, so its own rows were swept.
    Swept(SymbolId),
}

/// Why one entry is in the schedule, in the form a report can print.
///
/// A count of recomputations says that work happened; this says *which fact* made it happen and *which
/// declarations* carried it, which is the difference between an explainable runtime and merely a fast one.
/// Milestone 5 made the same argument for a refused commit's [`Movement`](crate::transaction::Movement), and for
/// the same reason: the reader is not holding this graph in their head.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Why {
    /// The stored change the work traces back to. Where several reach one observer, the one whose route was used:
    /// a report needs *a* true reason, and [`Delta::changes_at`](crate::dependency::Delta::changes_at) gives the exhaustive list.
    pub change: Change,
    /// The derivations between that change and this observer, nearest the write first, so the sequence reads
    /// outward from the change.
    pub through: Vec<Observer>,
    pub via: Via,
}

impl Why {
    /// The reason as one clause, naming concepts by path.
    pub fn describe(&self, ir: &ApplicationIr) -> String {
        let mut out = format!("because {}", self.change.describe(ir));
        if !self.through.is_empty() {
            let carried = self
                .through
                .iter()
                .map(|observer| ir.symbol_path(observer.symbol()))
                .collect::<Vec<_>>()
                .join("', '");
            out.push_str(&format!(", carried through '{carried}'"));
        }
        match self.via {
            Via::Named => out,
            Via::Over(relation) => {
                let _ = write_over(&mut out, ir.symbol_path(relation));
                out
            }
            Via::Swept(unit) => {
                let _ = write_swept(&mut out, ir.symbol_path(unit));
                out
            }
        }
    }
}

fn write_over(out: &mut String, relation: &str) -> std::fmt::Result {
    use std::fmt::Write as _;
    write!(out, ", reached over '{relation}'")
}

fn write_swept(out: &mut String, unit: &str) -> std::fmt::Result {
    use std::fmt::Write as _;
    write!(
        out,
        ", which no declared link narrows: every instance of '{unit}' was swept"
    )
}

/// The answers of one observer that a write set reached.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Subjects {
    /// Instances to re-evaluate, for a derivation declared on a unit.
    Instances(Vec<ObjId>),
    /// Edges to re-evaluate, for a derivation declared as a relation attribute. Its answers belong to a pair,
    /// which is why they are not instances of either end.
    Edges {
        relation: SymbolId,
        ends: Vec<(ObjId, ObjId)>,
    },
}

impl Subjects {
    pub fn len(&self) -> usize {
        match self {
            Subjects::Instances(objs) => objs.len(),
            Subjects::Edges { ends, .. } => ends.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The instances named on either side, which is the set whose cached answers die.
    pub fn objects(&self) -> Vec<ObjId> {
        match self {
            Subjects::Instances(objs) => objs.clone(),
            Subjects::Edges { ends, .. } => {
                let mut objs: Vec<ObjId> =
                    ends.iter().flat_map(|(from, to)| [*from, *to]).collect();
                objs.sort_unstable();
                objs.dedup();
                objs
            }
        }
    }

    /// The answers themselves, in the form a [`Cache`](crate::dependency::Cache) keys them by.
    ///
    /// A unit derivation answers once per row and a relation attribute answers once per edge, so this cannot be
    /// [`Subjects::objects`] in disguise: invalidating a link attribute by both of its ends would drop answers
    /// belonging to other pairs, which is the over-invalidation this milestone set out to remove.
    pub fn holds(&self) -> Vec<Held> {
        match self {
            Subjects::Instances(objs) => objs.iter().copied().map(Held::Instance).collect(),
            Subjects::Edges { relation, ends } => ends
                .iter()
                .map(|(from, to)| Held::edge(*relation, *from, *to))
                .collect(),
        }
    }
}

/// One derivation, and exactly which of its answers the write set made stale.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    pub observer: Observer,
    pub subjects: Subjects,
    pub because: Why,
}

impl Entry {
    /// How many answers this entry obliges. A sweep counts every row it touched, which is the point.
    pub fn work(&self) -> usize {
        self.subjects.len()
    }

    pub fn is_swept(&self) -> bool {
        matches!(self.because.via, Via::Swept(_))
    }
}

/// One binding, and exactly which rows of its view the write set moved.
///
/// The sibling of an [`Entry`], produced by the same walk and standing on the same [`Subjects`]/[`Why`] shape,
/// because the question is the same question â€” which rows did this change reach â€” asked of a declaration that
/// shows answers rather than of one that computes them. It is kept apart because it is not billable work: see
/// [`Schedule::reached`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Paint {
    pub observer: Observer,
    pub subjects: Subjects,
    pub because: Why,
}

impl Paint {
    pub fn is_swept(&self) -> bool {
        matches!(self.because.via, Via::Swept(_))
    }
}

/// Work the plan cannot be told to do â€” the only way a disagreement between two artifacts can surface.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Refusal {
    /// The closure needs more recomputation than `budget` allows. `reached` is the count at the moment the
    /// budget ran out, so the report says how far past it the write set goes.
    Impact { reached: usize, budget: u32 },
    /// The plan emits `observer` before a derivation it waits for, so following the plan would answer from an
    /// input one step stale.
    Sequence {
        observer: Observer,
        waits_for: Observer,
    },
    /// The closure reaches `observer`, but the plan emits no instruction for it.
    Unlisted { observer: Observer },
}

impl Refusal {
    /// One sentence naming what was refused and why, at the identities involved.
    ///
    /// Owned here rather than written by each caller, because a [`Refusal::Sequence`] reported by the runtime as a
    /// trap and by a coordinator as a report line is the same fact about the same two symbols, and two copies of
    /// the sentence is two chances for them to disagree about what the plan did.
    pub fn describe(&self, ir: &ApplicationIr) -> String {
        match self {
            Refusal::Impact { reached, budget } => format!(
                "rebuilding what this write reached means {reached} answer(s), past the {budget} allowed"
            ),
            Refusal::Sequence {
                observer,
                waits_for,
            } => format!(
                "the plan rebuilds '{}' before '{}', which it reads",
                ir.symbol_path(observer.symbol()),
                ir.symbol_path(waits_for.symbol())
            ),
            Refusal::Unlisted { observer } => format!(
                "this write reaches '{}', which the plan never asks to {}",
                ir.symbol_path(observer.symbol()),
                // A binding is not rebuilt: it is painted, from answers somebody else rebuilt. Saying "rebuild"
                // about a screen would send a reader to the wrong half of the plan.
                match observer {
                    Observer::Element(_) => "repaint",
                    Observer::Derived(_) | Observer::Constraint(_) => "rebuild",
                }
            ),
        }
    }
}

/// The minimal ordered recomputation one [`Delta`](crate::dependency::Delta) obliges, with every subject set resolved to instances.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Schedule {
    entries: Vec<Entry>,
    paints: Vec<Paint>,
    changes: usize,
    reached: usize,
}

impl Schedule {
    /// Entries in the graph's recompute order, producers before their consumers.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Bindings in the graph's order, each naming the rows a repaint has to show.
    pub fn paints(&self) -> &[Paint] {
        &self.paints
    }

    pub fn find(&self, observer: Observer) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.observer == observer)
    }

    pub fn paint(&self, observer: Observer) -> Option<&Paint> {
        self.paints.iter().find(|paint| paint.observer == observer)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// How many answers the write set reached, across every entry. This is what `--max-impact` bounds.
    pub fn reached(&self) -> usize {
        self.reached
    }

    /// How many rows the reached bindings have to show, which is reported and never budgeted.
    pub fn shown(&self) -> usize {
        self.paints.iter().map(|paint| paint.subjects.len()).sum()
    }

    /// How many distinct facts changed, which is a different number: one write can reach a chain.
    pub fn changes(&self) -> usize {
        self.changes
    }

    /// Entries the narrowing could not avoid sweeping, in schedule order.
    pub fn swept(&self) -> Vec<Observer> {
        self.entries
            .iter()
            .filter(|entry| entry.is_swept())
            .map(|entry| entry.observer)
            .collect()
    }

    /// Every instance the schedule touched, deduplicated â€” the set whose cached answers die with it.
    pub fn objects(&self) -> Vec<ObjId> {
        let mut objs: Vec<ObjId> = self
            .entries
            .iter()
            .flat_map(|entry| entry.subjects.objects())
            .collect();
        objs.sort_unstable();
        objs.dedup();
        objs
    }

    /// Every answer the write set reached, which is exactly what a cache must drop.
    ///
    /// Kept as a list of `(observer, answer)` rather than a walk this type performs, so the cache and the
    /// schedule cannot grow different ideas of what invalidation means: the schedule decides, the cache obeys.
    pub fn answers(&self) -> Vec<(Observer, Held)> {
        let mut answers: Vec<(Observer, Held)> = self
            .entries
            .iter()
            .flat_map(|entry| {
                entry
                    .subjects
                    .holds()
                    .into_iter()
                    .map(move |held| (entry.observer, held))
            })
            .collect();
        answers.sort_unstable();
        answers.dedup();
        answers
    }

    /// One line per recomputation, in schedule order.
    ///
    /// Paints are absent on purpose. A line here answers "what did this write oblige the runtime to compute?",
    /// and a binding computes nothing â€” it shows what was computed. Those rows are [`Schedule::shown`], and the
    /// experience engine is where they are read.
    pub fn describe(&self, ir: &ApplicationIr) -> Vec<String> {
        self.entries
            .iter()
            .map(|entry| {
                let subjects = match &entry.subjects {
                    Subjects::Instances(objs) => objs
                        .iter()
                        .map(|obj| row(ir, *obj))
                        .collect::<Vec<_>>()
                        .join(", "),
                    Subjects::Edges { ends, .. } => ends
                        .iter()
                        .map(|(from, to)| format!("{}->{}", row(ir, *from), row(ir, *to)))
                        .collect::<Vec<_>>()
                        .join(", "),
                };
                format!(
                    "{} '{}' for {subjects} {}",
                    entry.observer.role(),
                    ir.symbol_path(entry.observer.symbol()),
                    entry.because.describe(ir)
                )
            })
            .collect()
    }
}
