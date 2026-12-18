//! The runtime half of reach: which *instances* a real write set obliges the engine to rebuild.
//!
//! # What [`DependencyGraph::impact`] cannot answer
//!
//! `impact` returns declarations, in order, and that is the whole of what a compiler can know: `purchase.total`
//! must be rebuilt before `customer.spent`. A call that changed one line of one order does not need every order's
//! total, and a runtime that asks "which derivations?" when it should ask "which *answers*?" has no way to be
//! minimal — it can only be conservative, and conservatism at the declaration level means recomputing a unit. A
//! [`Schedule`] is the same walk at instance granularity: the closure of one [`Delta`], narrowed to the rows the
//! change actually reached, in the graph's order, with the reason each entry is in it.
//!
//! # One graph, two granularities
//!
//! Nothing here re-derives what depends on what. The sequence comes from [`DependencyGraph::order`], the edges
//! from [`DependencyGraph::reads`] and [`DependencyGraph::waits_for`], and the closure rule is the same "walk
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
//! [`DependencyGraph::schedule`] stops when the subjects exceed `budget` and reports [`Refusal::Impact`] with the
//! count it reached. Truncating instead would produce a *partial* recomputation reported as success, which is the
//! one outcome worse than an expensive one: a stale value arriving with an exit code of zero.

use std::collections::HashMap;

use crate::definition::ir::{ApplicationIr, FieldOwner};
use crate::dependency::cache::Held;
use crate::dependency::change::{Change, Delta, row};
use crate::dependency::fact::{Observer, Source};
use crate::dependency::graph::DependencyGraph;
use crate::identity::{ObjId, SymbolId};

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
    /// a report needs *a* true reason, and [`Delta::changes_at`] gives the exhaustive list.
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
/// because the question is the same question — which rows did this change reach — asked of a declaration that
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

/// Work the plan cannot be told to do — the only way a disagreement between two artifacts can surface.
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

/// The minimal ordered recomputation one [`Delta`] obliges, with every subject set resolved to instances.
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

    /// Every instance the schedule touched, deduplicated — the set whose cached answers die with it.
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
    /// and a binding computes nothing — it shows what was computed. Those rows are [`Schedule::shown`], and the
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

/// What moved for one source, and the change and derivations that carry the blame.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Cause {
    moved: Moved,
    change: Change,
    through: Vec<Observer>,
}

/// Either the instances whose own cell or existence moved, or the edges whose attribute or presence moved.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Moved {
    Instances(Vec<ObjId>),
    Edges {
        relation: SymbolId,
        ends: Vec<(ObjId, ObjId)>,
    },
}

impl Moved {
    fn seed(change: Change) -> Self {
        match change {
            Change::Cell { obj, .. } | Change::Member { obj } => Moved::Instances(vec![obj]),
            Change::Attribute {
                relation, from, to, ..
            }
            | Change::Edge { relation, from, to } => Moved::Edges {
                relation,
                ends: vec![(from, to)],
            },
        }
    }

    /// Absorb a second change moving the same source. Two families cannot share one source: a cell write and a
    /// membership change project to different [`Source`]s by construction, so the only real merge is more rows of
    /// one family, and anything else is left alone rather than guessed at.
    fn absorb(&mut self, change: Change) {
        match (&mut *self, change) {
            (Moved::Instances(objs), Change::Cell { obj, .. })
            | (Moved::Instances(objs), Change::Member { obj }) => {
                if !objs.contains(&obj) {
                    objs.push(obj);
                }
            }
            (
                Moved::Edges { relation, ends },
                Change::Attribute {
                    relation: other,
                    from,
                    to,
                    ..
                },
            )
            | (
                Moved::Edges { relation, ends },
                Change::Edge {
                    relation: other,
                    from,
                    to,
                },
            ) if *relation == other => {
                // A different relation's edge is not this family's business: two relations may join the same
                // pair, and an end moved along one is no evidence about the other.
                if !ends.contains(&(from, to)) {
                    ends.push((from, to));
                }
            }
            _ => {}
        }
    }

    /// The unit every moved instance belongs to, when they share one.
    fn unit(&self) -> Option<SymbolId> {
        match self {
            Moved::Instances(objs) => {
                let first = objs.first()?.unit;
                objs.iter().all(|obj| obj.unit == first).then_some(first)
            }
            Moved::Edges { .. } => None,
        }
    }

    /// The rows of `unit` this movement names, when it names any: instances directly, or one end of an edge.
    fn of_unit(&self, ir: &ApplicationIr, unit: SymbolId) -> Option<Vec<ObjId>> {
        match self {
            Moved::Instances(objs) => {
                let mut kept: Vec<ObjId> = objs
                    .iter()
                    .copied()
                    .filter(|obj| obj.unit == unit)
                    .collect();
                kept.sort_unstable();
                kept.dedup();
                Some(kept)
            }
            Moved::Edges { relation, ends } => {
                let relation = ir.relation(*relation)?;
                let side = match unit {
                    _ if relation.from == unit => 0,
                    _ if relation.to == unit => 1,
                    _ => return None,
                };
                let mut objs: Vec<ObjId> = ends
                    .iter()
                    .map(|(from, to)| if side == 0 { *from } else { *to })
                    .collect();
                objs.sort_unstable();
                objs.dedup();
                Some(objs)
            }
        }
    }

    /// Every instance this movement names, either side included — the starting points of a hop.
    fn named(&self) -> Vec<ObjId> {
        let mut objs: Vec<ObjId> = match self {
            Moved::Instances(objs) => objs.clone(),
            Moved::Edges { ends, .. } => ends.iter().flat_map(|(from, to)| [*from, *to]).collect(),
        };
        objs.sort_unstable();
        objs.dedup();
        objs
    }
}

/// How strongly a route narrows, so a union of routes can report the weakest one it used.
///
/// `Named` is 0, `Over` 1, `Swept` 2. The rank decides which change a report blames (the narrowest reason) and
/// which claim the entry makes about its subject set (the widest route), and those are deliberately different
/// questions: a row reached both by a write to its own cell and by a sweep of its unit was reached by a sweep.
fn rank(via: &Via) -> u8 {
    match via {
        Via::Named => 0,
        Via::Over(_) => 1,
        Via::Swept(_) => 2,
    }
}

/// Sorted and deduplicated, because every set a schedule reports is a set and not a transcript.
fn tidy<T: Ord>(mut items: Vec<T>) -> Vec<T> {
    items.sort_unstable();
    items.dedup();
    items
}

impl DependencyGraph {
    /// The per-instance recomputation `delta` obliges, in graph order, resolved against `reach` and bounded by
    /// `budget` answers.
    ///
    /// `plan` is the recompute sequence the compiled image emits for this operation, which is the only way the
    /// runtime can notice that an image and the graph it carries came from different definitions: an entry the
    /// plan lists out of order, or does not list, is a disagreement rather than a choice the runtime gets to make.
    /// A caller with no plan — a bare derivation, or a test driving one instruction at a time — passes
    /// [`DependencyGraph::order`], which cannot disagree with itself.
    pub fn schedule(
        &self,
        ir: &ApplicationIr,
        delta: &Delta,
        plan: &[Observer],
        budget: u32,
        reach: &dyn Reach,
    ) -> Result<Schedule, Refusal> {
        self.agree_with(plan)?;
        let mut causes: HashMap<Source, Cause> = HashMap::new();
        for change in delta.changes() {
            causes
                .entry(change.source())
                .and_modify(|cause| cause.moved.absorb(*change))
                .or_insert_with(|| Cause {
                    moved: Moved::seed(*change),
                    change: *change,
                    through: Vec::new(),
                });
        }
        let mut schedule = Schedule {
            changes: delta.len(),
            ..Schedule::default()
        };
        // One pass in graph order. A derived field is itself a source others read, so a node queued here is
        // available to every consumer later in the same pass, which is what makes one pass a closure.
        for observer in self.order() {
            // A constraint is re-verified by its own instruction, so it belongs to neither list. Everything else
            // this walk meets is work the write set obliges: a derivation produces answers, and a binding shows
            // them. Both are narrowed by the same rules against the same closure, because "which rows did this
            // change reach?" is one question with two kinds of asker.
            let (Observer::Derived(_) | Observer::Element(_)) = *observer else {
                continue;
            };
            let mut reached: Vec<&Cause> = Vec::new();
            for source in self.reads(*observer) {
                if let Some(cause) = causes.get(source) {
                    reached.push(cause);
                }
            }
            if reached.is_empty() {
                continue;
            }
            let Some((subjects, via, at)) = self.subjects_of(ir, *observer, &reached, reach) else {
                continue;
            };
            if subjects.is_empty() {
                // A declared route that leads nowhere is no work: the change reached a row that no answer of
                // this observer aggregates, and no cell of this binding paints. Recording an empty entry would
                // inflate the report, and answering a repaint from it would blank a screen that never changed.
                continue;
            }
            let cause = reached[at];
            let because = Why {
                change: cause.change,
                through: cause.through.clone(),
                via,
            };
            match *observer {
                Observer::Derived(_) => {
                    if schedule.reached + subjects.len() > budget as usize {
                        return Err(Refusal::Impact {
                            reached: schedule.reached + subjects.len(),
                            budget,
                        });
                    }
                    schedule.reached += subjects.len();
                    schedule.entries.push(Entry {
                        observer: *observer,
                        because,
                        subjects,
                    });
                    if let Some(produced) = observer.produces() {
                        // What moved about a derived field is precisely the set of answers that had to be rebuilt here.
                        let moved = match &schedule.entries.last().expect("just pushed").subjects {
                            Subjects::Instances(objs) => Moved::Instances(objs.clone()),
                            Subjects::Edges { relation, ends } => Moved::Edges {
                                relation: *relation,
                                ends: ends.clone(),
                            },
                        };
                        let mut through = cause.through.clone();
                        through.push(*observer);
                        causes.insert(
                            produced,
                            Cause {
                                moved,
                                change: cause.change,
                                through,
                            },
                        );
                    }
                }
                // A repaint charges no budget and adds nothing to `reached`, because `--max-impact` bounds the
                // derived answers a write reaches and a screen is not one: charging it would let the size of a
                // view decide whether a write set may commit. The rows still have to be *named*, which is the
                // whole reason this arm exists. And an element `produces` no source, so the walk stops here
                // instead of leaking a change through a binding into whatever else reads the same cells.
                Observer::Element(_) => schedule.paints.push(Paint {
                    observer: *observer,
                    because,
                    subjects,
                }),
                // Met by the `else continue` above: a constraint was skipped, so it reaches no arm of this match.
                Observer::Constraint(_) => {}
            }
        }
        // Both lists are checked against the plan, because a plan and a graph can disagree about a binding just
        // as they can about a derivation: the instruction is missing, and the screen will show an answer the
        // runtime never decided to give.
        for entry in &schedule.entries {
            if !plan.contains(&entry.observer) {
                return Err(Refusal::Unlisted {
                    observer: entry.observer,
                });
            }
        }
        for paint in &schedule.paints {
            if !plan.contains(&paint.observer) {
                return Err(Refusal::Unlisted {
                    observer: paint.observer,
                });
            }
        }
        Ok(schedule)
    }

    /// Whether the plan's sequence is an order this graph can produce answers in.
    ///
    /// Checked before a single fact is read, because a mismatched artifact is a defect to report and not work to
    /// perform: following the plan's order would answer a consumer from an input one step stale, which is the
    /// failure Design G exists to prevent.
    fn agree_with(&self, plan: &[Observer]) -> Result<(), Refusal> {
        let mut positions: HashMap<Observer, usize> = HashMap::new();
        for (index, observer) in plan.iter().enumerate() {
            positions.entry(*observer).or_insert(index);
        }
        for (index, observer) in plan.iter().enumerate() {
            for producer in self.waits_for(*observer) {
                // Only a producer the plan also lists constrains the order: a derivation this operation never
                // reaches is not in the plan's closure, and refusing for its absence would reject correct plans.
                if let Some(at) = positions.get(producer) {
                    if *at >= index {
                        return Err(Refusal::Sequence {
                            observer: *observer,
                            waits_for: *producer,
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// Whose rows an observer's answers belong to.
    ///
    /// A derivation is narrowed to the rows of the unit or relation that declared it, which is a fact about the
    /// definition alone. A binding has no field of its own to ask — it *shows* somebody else's — so the answer
    /// comes from the view that declared it, and a heading or a button, which presents no rows, has no owner and
    /// is therefore never narrowed and never painted from here.
    fn owner_of(ir: &ApplicationIr, observer: Observer) -> Option<Owner> {
        Some(match observer {
            Observer::Derived(field) | Observer::Constraint(field) => {
                match ir.field_owner(field)? {
                    FieldOwner::Unit(index, _) => Owner::Unit(ir.units.get(index)?.id),
                    FieldOwner::Relation(index, _) => Owner::Relation(ir.relations.get(index)?.id),
                }
            }
            Observer::Element(id) => Owner::Unit(ir.element_unit(id)?),
        })
    }

    /// The answers of `observer` that the reached changes moved.
    ///
    /// Every route the declaration permits contributes to the union, because one observer can be reached through
    /// two sources at once and dropping either would answer from a partial closure. The union is reported with the
    /// *weakest* route that fed it and blamed on the *narrowest*: a row reached both by a write to its own cell and
    /// by a sweep of its unit was reached by a sweep, and the reader deserves to know that.
    fn subjects_of(
        &self,
        ir: &ApplicationIr,
        observer: Observer,
        reached: &[&Cause],
        reach: &dyn Reach,
    ) -> Option<(Subjects, Via, usize)> {
        let owner = Self::owner_of(ir, observer)?;
        let mut rows: Vec<ObjId> = Vec::new();
        let mut ends: Vec<(ObjId, ObjId)> = Vec::new();
        let mut hop: Option<SymbolId> = None;
        let mut swept: Option<SymbolId> = None;
        let mut chosen: Option<(usize, u8)> = None;
        for (index, cause) in reached.iter().enumerate() {
            let route = match owner {
                Owner::Unit(unit) => self
                    .for_unit(ir, observer, unit, cause, reach)
                    .map(|(objs, via)| (Found::Rows(objs), via)),
                Owner::Relation(relation) => self
                    .for_relation(ir, relation, cause, reach)
                    .map(|(pairs, via)| (Found::Ends(pairs), via)),
            };
            let Some((found, via)) = route else {
                continue;
            };
            if chosen.is_none_or(|(_, best)| rank(&via) < best) {
                chosen = Some((index, rank(&via)));
            }
            match &via {
                Via::Over(relation) => hop = hop.or(Some(*relation)),
                Via::Swept(unit) => swept = swept.or(Some(*unit)),
                Via::Named => {}
            }
            match found {
                Found::Rows(objs) => rows.extend(objs),
                Found::Ends(pairs) => ends.extend(pairs),
            }
        }
        let (index, _) = chosen?;
        let via = match (swept, hop) {
            (Some(unit), _) => Via::Swept(unit),
            (None, Some(relation)) => Via::Over(relation),
            (None, None) => Via::Named,
        };
        let subjects = match owner {
            Owner::Unit(_) => Subjects::Instances(tidy(rows)),
            Owner::Relation(relation) => Subjects::Edges {
                relation,
                ends: tidy(ends),
            },
        };
        Some((subjects, via, index))
    }

    /// Rows of `unit` whose answer `observer` computes moved with `cause`.
    ///
    /// Three rules, in order of how much they narrow, and the last one always answers: a change that names this
    /// unit's own rows, a declared link that carries the change to them, or the unit swept.
    fn for_unit(
        &self,
        ir: &ApplicationIr,
        observer: Observer,
        unit: SymbolId,
        cause: &Cause,
        reach: &dyn Reach,
    ) -> Option<(Vec<ObjId>, Via)> {
        if let Some(objs) = cause.moved.of_unit(ir, unit) {
            if !objs.is_empty() || cause.moved.unit() == Some(unit) {
                return Some((tidy(objs), Via::Named));
            }
        }
        if let Some((objs, relation)) = self.over(ir, observer, unit, cause, reach) {
            return Some((tidy(objs), Via::Over(relation)));
        }
        Some((tidy(reach.members(unit)), Via::Swept(unit)))
    }

    /// Is there a link this observer declares it reads that carries the change's rows to rows of `unit`?
    ///
    /// Only the observer's own reads are searched, which is what keeps the graph the single answer to
    /// what-depends-on-what: a traversal the derivation never performed cannot be the reason its answer changed.
    /// Every link that applies contributes, because taking only the first would be a closure with an arbitrary
    /// hole in it.
    fn over(
        &self,
        ir: &ApplicationIr,
        observer: Observer,
        unit: SymbolId,
        cause: &Cause,
        reach: &dyn Reach,
    ) -> Option<(Vec<ObjId>, SymbolId)> {
        let named = cause.moved.named();
        let mut objs: Vec<ObjId> = Vec::new();
        let mut first = None;
        for source in self.reads(observer) {
            let Source::Links(id) = *source else {
                continue;
            };
            let Some(relation) = ir.relation(id) else {
                continue;
            };
            // The change's rows sit on one end and this observer's answers on the other. Both on the same end
            // means there is nothing to hop over, and rule 1 already had the chance to say so.
            let arriving = match (relation.from == unit, relation.to == unit) {
                (true, false) => relation.to,
                (false, true) => relation.from,
                _ => continue,
            };
            let start: Vec<ObjId> = named
                .iter()
                .filter(|obj| obj.unit == arriving)
                .copied()
                .collect();
            if start.is_empty() {
                continue;
            }
            objs.extend(start.iter().flat_map(|obj| {
                if relation.from == unit {
                    reach.sources(relation.id, *obj)
                } else {
                    reach.targets(relation.id, *obj)
                }
            }));
            first = first.or(Some(relation.id));
        }
        Some((objs, first?))
    }

    /// Edges of `relation` whose attribute value moved. The answers of a relation attribute belong to a pair, so
    /// they are resolved as pairs and never as instances of either end — the same distinction [`Focus`](
    /// crate::execution::Focus) draws when a rule reads an attribute off an edge.
    fn for_relation(
        &self,
        ir: &ApplicationIr,
        relation: SymbolId,
        cause: &Cause,
        reach: &dyn Reach,
    ) -> Option<(Vec<(ObjId, ObjId)>, Via)> {
        let owner = ir.relation(relation)?;
        if let Moved::Edges {
            relation: moved,
            ends,
        } = &cause.moved
        {
            if *moved == relation {
                return Some((tidy(ends.clone()), Via::Named));
            }
        }
        let named = cause.moved.named();
        let either = |obj: &ObjId| obj.unit == owner.from || obj.unit == owner.to;
        if named.iter().any(either) {
            let ends = reach
                .edges(relation)
                .into_iter()
                .filter(|(from, to)| named.contains(from) || named.contains(to))
                .collect();
            return Some((ends, Via::Over(relation)));
        }
        Some((tidy(reach.edges(relation)), Via::Swept(relation)))
    }
}

/// Which declaration owns an observer's answers.
enum Owner {
    Unit(SymbolId),
    Relation(SymbolId),
}

/// One route's subject set, in the shape the observer's own declaration needs.
enum Found {
    Rows(Vec<ObjId>),
    Ends(Vec<(ObjId, ObjId)>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dependency::fact::Fact;
    use crate::diagnostic::{Diagnostics, Loc};

    /// The scheduler's whole view of state: which instances exist, and which edges link them. A real `Reach`
    /// answers from an index or a live graph; this proves the algorithm needs nothing beyond the four questions.
    struct Fixture {
        units: Vec<(SymbolId, Vec<ObjId>)>,
        edges: Vec<(SymbolId, Vec<(ObjId, ObjId)>)>,
    }

    impl Fixture {
        fn new(
            units: Vec<(SymbolId, Vec<ObjId>)>,
            edges: Vec<(SymbolId, Vec<(ObjId, ObjId)>)>,
        ) -> Self {
            let mut edges = edges;
            for (_, ends) in &mut edges {
                ends.sort_unstable();
            }
            Fixture { units, edges }
        }

        fn of(&self, relation: SymbolId) -> &[(ObjId, ObjId)] {
            self.edges
                .iter()
                .find(|(id, _)| *id == relation)
                .map(|(_, ends)| ends.as_slice())
                .unwrap_or_default()
        }
    }

    impl Reach for Fixture {
        fn members(&self, unit: SymbolId) -> Vec<ObjId> {
            self.units
                .iter()
                .find(|(id, _)| *id == unit)
                .map(|(_, objs)| objs.clone())
                .unwrap_or_default()
        }

        fn targets(&self, relation: SymbolId, from: ObjId) -> Vec<ObjId> {
            self.of(relation)
                .iter()
                .filter(|(start, _)| *start == from)
                .map(|(_, to)| *to)
                .collect()
        }

        fn sources(&self, relation: SymbolId, to: ObjId) -> Vec<ObjId> {
            self.of(relation)
                .iter()
                .filter(|(_, end)| *end == to)
                .map(|(from, _)| *from)
                .collect()
        }

        fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)> {
            self.of(relation).to_vec()
        }
    }

    /// A chain shaped like shop: a line's quantity feeds a purchase's total, which feeds a customer's spend,
    /// each across a different relation, plus a derivation declared on the link itself.
    struct Chain {
        ir: ApplicationIr,
        graph: DependencyGraph,
        quantity: SymbolId,
        total: SymbolId,
        spent: SymbolId,
        discount: SymbolId,
        line: SymbolId,
        purchase: SymbolId,
        customer: SymbolId,
        purchase_line: SymbolId,
        bought: SymbolId,
        lines: Vec<ObjId>,
        purchases: Vec<ObjId>,
        customers: Vec<ObjId>,
    }

    fn chain() -> Chain {
        let source = r#"{"format":"uar/1","app":{"name":"shop","version":"0.1.0"},
            "units":[
                {"name":"customer","properties":[{"name":"spent","type":"int","derived":"1"}]},
                {"name":"purchase","properties":[{"name":"total","type":"int","derived":"1"}]},
                {"name":"line","properties":[
                    {"name":"quantity","type":"int","required":true},
                    {"name":"unit_price","type":"int","required":true}]}],
            "relations":[{"name":"purchase_line","from":"purchase","to":"line"},
                         {"name":"bought","from":"customer","to":"purchase","attributes":[
                             {"name":"discount","type":"int","derived":"1"}]}]}"#;
        let mut lowered = Diagnostics::new();
        let ir = crate::compiler::lower::build(source, &mut lowered).expect("fixture lowers");
        let quantity = ir
            .unit_by_name("line")
            .and_then(|unit| unit.property("quantity"))
            .expect("quantity")
            .id;
        let total = ir
            .unit_by_name("purchase")
            .and_then(|unit| unit.property("total"))
            .expect("total")
            .id;
        let spent = ir
            .unit_by_name("customer")
            .and_then(|unit| unit.property("spent"))
            .expect("spent")
            .id;
        let line = ir.unit_by_name("line").expect("line").id;
        let purchase = ir.unit_by_name("purchase").expect("purchase").id;
        let customer = ir.unit_by_name("customer").expect("customer").id;
        let purchase_line = ir.relation_by_name("purchase_line").expect("pl").id;
        let bought = ir.relation_by_name("bought").expect("bought").id;
        let discount = ir
            .relation_by_name("bought")
            .and_then(|relation| relation.attribute("discount"))
            .expect("discount")
            .id;
        let lines: Vec<ObjId> = (1..=6).map(|seq| ObjId::new(line, seq)).collect();
        let purchases: Vec<ObjId> = (1..=3).map(|seq| ObjId::new(purchase, seq)).collect();
        let customers: Vec<ObjId> = (1..=3).map(|seq| ObjId::new(customer, seq)).collect();
        // The facts are what the checker would have proved. `total` is given a read of the customers' membership
        // as well — a second, unrelated input — so the sweep path has a real declaration to fall back on.
        let reads = |field| {
            vec![
                Fact {
                    observer: Observer::Derived(field),
                    source: Source::Field(quantity),
                    location: Loc::Whole,
                },
                Fact {
                    observer: Observer::Derived(field),
                    source: Source::Links(purchase_line),
                    location: Loc::Whole,
                },
                Fact {
                    observer: Observer::Derived(field),
                    source: Source::Members(line),
                    location: Loc::Whole,
                },
                Fact {
                    observer: Observer::Derived(field),
                    source: Source::Members(customer),
                    location: Loc::Whole,
                },
            ]
        };
        let facts = reads(total)
            .into_iter()
            .chain([
                Fact {
                    observer: Observer::Derived(spent),
                    source: Source::Field(total),
                    location: Loc::Whole,
                },
                Fact {
                    observer: Observer::Derived(spent),
                    source: Source::Links(bought),
                    location: Loc::Whole,
                },
                Fact {
                    observer: Observer::Derived(spent),
                    source: Source::Members(purchase),
                    location: Loc::Whole,
                },
                Fact {
                    observer: Observer::Derived(discount),
                    source: Source::Links(bought),
                    location: Loc::Whole,
                },
                Fact {
                    observer: Observer::Derived(discount),
                    source: Source::Members(purchase),
                    location: Loc::Whole,
                },
            ])
            .collect();
        let mut diagnostics = Diagnostics::new();
        let graph = DependencyGraph::analyze(&ir, facts, &mut diagnostics);
        assert!(
            !diagnostics
                .items()
                .iter()
                .any(|item| item.severity == crate::diagnostic::Severity::Error),
            "{:?}",
            diagnostics.items()
        );
        Chain {
            ir,
            graph,
            quantity,
            total,
            spent,
            discount,
            line,
            purchase,
            customer,
            purchase_line,
            bought,
            lines,
            purchases,
            customers,
        }
    }

    /// One purchase per customer, two lines per purchase, so every hop has exactly one answer.
    fn linked(chain: &Chain) -> Fixture {
        let mut purchase_line: Vec<(ObjId, ObjId)> = Vec::new();
        let mut bought: Vec<(ObjId, ObjId)> = Vec::new();
        for (index, purchase) in chain.purchases.iter().enumerate() {
            purchase_line.push((*purchase, chain.lines[index * 2]));
            purchase_line.push((*purchase, chain.lines[index * 2 + 1]));
            bought.push((chain.customers[index], *purchase));
        }
        Fixture::new(
            vec![
                (chain.customer, chain.customers.clone()),
                (chain.purchase, chain.purchases.clone()),
                (chain.line, chain.lines.clone()),
            ],
            vec![(chain.purchase_line, purchase_line), (chain.bought, bought)],
        )
    }

    #[test]
    fn a_change_two_relations_away_is_reached_and_not_swept() {
        // The headline claim of the whole milestone: writing one line's quantity must reach the one customer
        // whose spend aggregates the one purchase that line belongs to, and it must do it by walking the two
        // links the definitions already read — never by sweeping a unit.
        let chain = chain();
        let reach = linked(&chain);
        let mut delta = Delta::new();
        delta.push(Change::Cell {
            field: chain.quantity,
            obj: chain.lines[0],
        });
        let plan = chain.graph.order().to_vec();
        let schedule = chain
            .graph
            .schedule(&chain.ir, &delta, &plan, 100, &reach)
            .expect("the closure fits");
        let total = schedule
            .find(Observer::Derived(chain.total))
            .expect("total");
        assert_eq!(
            total.subjects,
            Subjects::Instances(vec![chain.purchases[0]]),
            "{:?}",
            total.because
        );
        assert_eq!(total.because.via, Via::Over(chain.purchase_line));
        assert!(
            total.because.through.is_empty(),
            "one hop from the write, so nothing carried it"
        );
        let spent = schedule
            .find(Observer::Derived(chain.spent))
            .expect("spent");
        assert_eq!(
            spent.subjects,
            Subjects::Instances(vec![chain.customers[0]]),
            "{:?}",
            spent.because
        );
        assert_eq!(spent.because.via, Via::Over(chain.bought));
        assert_eq!(spent.because.through, vec![Observer::Derived(chain.total)]);
        assert_eq!(
            schedule.len(),
            2,
            "no derivation of a line's own is declared"
        );
        assert_eq!(schedule.reached(), 2);
        assert_eq!(schedule.changes(), 1);
        assert!(schedule.swept().is_empty());
        assert_eq!(
            schedule.describe(&chain.ir).len(),
            2,
            "every entry has a reason a report can print"
        );
        assert_eq!(
            spent.because.change,
            Change::Cell {
                field: chain.quantity,
                obj: chain.lines[0]
            },
            "the blame stays on the write and not on the hop that carried it"
        );
        let reason = spent.because.describe(&chain.ir);
        assert!(reason.contains("line #1"), "{reason}");
        assert!(reason.contains("shop.prop.line.quantity"), "{reason}");
        assert!(reason.contains("carried through"), "{reason}");
        assert!(reason.contains("bought"), "{reason}");
        assert!(!reason.contains("swept"), "{reason}");
        assert!(
            schedule.find(Observer::Derived(chain.discount)).is_none(),
            "a link attribute reads no quantity, so it is no work"
        );
    }

    #[test]
    fn entries_come_out_in_the_graphs_order_producers_first() {
        let chain = chain();
        let reach = linked(&chain);
        // Every line moves, so every purchase's total and every customer's spend is reached: an ordering claim
        // only means something once both entries are actually in the schedule.
        let mut delta = Delta::new();
        for line in &chain.lines {
            delta.push(Change::Cell {
                field: chain.quantity,
                obj: *line,
            });
        }
        let order = chain.graph.order().to_vec();
        let schedule = chain
            .graph
            .schedule(&chain.ir, &delta, &order, 100, &reach)
            .expect("the closure fits");
        let sequence: Vec<Observer> = schedule
            .entries()
            .iter()
            .map(|entry| entry.observer)
            .collect();
        assert_eq!(
            sequence,
            vec![
                Observer::Derived(chain.total),
                Observer::Derived(chain.spent)
            ],
            "a consumer is never scheduled before the derivation it waits for"
        );
    }

    #[test]
    fn an_unnarrowable_reach_sweeps_and_says_so() {
        // `total` also reads the customers' membership, which none of the links it declares carries to a
        // purchase. A change naming a customer therefore has no route but sweeping the purchase unit, and the
        // schedule has to admit that rather than pretend the answer stayed narrow.
        let chain = chain();
        let reach = linked(&chain);
        let mut delta = Delta::new();
        delta.push(Change::Member {
            obj: chain.customers[0],
        });
        let order = chain.graph.order().to_vec();
        let schedule = chain
            .graph
            .schedule(&chain.ir, &delta, &order, 100, &reach)
            .expect("a sweep still fits the budget");
        let total = schedule
            .find(Observer::Derived(chain.total))
            .expect("a customer's membership is one total reads");
        assert!(total.is_swept());
        assert_eq!(total.because.via, Via::Swept(chain.purchase));
        assert_eq!(
            total.subjects,
            Subjects::Instances(chain.purchases.clone()),
            "a sweep is every row of the unit, and says so by counting them"
        );
        assert_eq!(schedule.swept(), vec![Observer::Derived(chain.total)]);
        assert!(
            total.because.describe(&chain.ir).contains("swept"),
            "{:?}",
            total.because
        );
        // The sweep carries forward honestly: every purchase moved, so every customer's spend moved with it.
        let spent = schedule
            .find(Observer::Derived(chain.spent))
            .expect("spent");
        assert_eq!(spent.because.via, Via::Over(chain.bought));
        assert_eq!(spent.subjects, Subjects::Instances(chain.customers.clone()));
        assert_eq!(
            schedule.reached(),
            6,
            "three swept, then three reached over the link"
        );
    }

    #[test]
    fn a_closure_past_the_budget_is_refused_with_its_count() {
        let chain = chain();
        let reach = linked(&chain);
        let mut delta = Delta::new();
        for line in &chain.lines {
            delta.push(Change::Cell {
                field: chain.quantity,
                obj: *line,
            });
        }
        let order = chain.graph.order().to_vec();
        let refused = chain
            .graph
            .schedule(&chain.ir, &delta, &order, 3, &reach)
            .expect_err("six lines reach more answers than three");
        match refused {
            Refusal::Impact { reached, budget } => {
                assert_eq!(budget, 3);
                assert_eq!(
                    reached, 6,
                    "the count is where the budget ran out, not a guess at how far past it goes"
                );
            }
            other => panic!("expected an impact refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_plan_that_orders_the_closure_wrongly_is_not_run() {
        let chain = chain();
        let reach = linked(&chain);
        let mut delta = Delta::new();
        delta.push(Change::Cell {
            field: chain.quantity,
            obj: chain.lines[0],
        });
        // The reordered sequence a mismatched artifact produces: spend before the total it sums.
        let backwards = vec![
            Observer::Derived(chain.spent),
            Observer::Derived(chain.total),
            Observer::Derived(chain.discount),
        ];
        let refused = chain
            .graph
            .schedule(&chain.ir, &delta, &backwards, 100, &reach)
            .expect_err("this plan cannot produce the answer it orders");
        assert_eq!(
            refused,
            Refusal::Sequence {
                observer: Observer::Derived(chain.spent),
                waits_for: Observer::Derived(chain.total),
            }
        );
        // And a plan that never lists the derivation the closure reached.
        let missing = vec![Observer::Derived(chain.total)];
        assert_eq!(
            chain
                .graph
                .schedule(&chain.ir, &delta, &missing, 100, &reach)
                .expect_err("spend was reached and no instruction emits it"),
            Refusal::Unlisted {
                observer: Observer::Derived(chain.spent),
            }
        );
    }

    #[test]
    fn an_edge_change_reaches_both_ends_and_the_attribute_on_the_edge() {
        let chain = chain();
        let reach = linked(&chain);
        let mut delta = Delta::new();
        delta.push(Change::Edge {
            relation: chain.bought,
            from: chain.customers[1],
            to: chain.purchases[1],
        });
        let order = chain.graph.order().to_vec();
        let schedule = chain
            .graph
            .schedule(&chain.ir, &delta, &order, 100, &reach)
            .expect("the closure fits");
        let spent = schedule
            .find(Observer::Derived(chain.spent))
            .expect("spent");
        assert_eq!(
            spent.because.via,
            Via::Named,
            "the edge names the customer itself"
        );
        assert_eq!(
            spent.subjects,
            Subjects::Instances(vec![chain.customers[1]]),
            "and no other customer's spend died with it"
        );
        let discount = schedule
            .find(Observer::Derived(chain.discount))
            .expect("the attribute belongs to the edge that moved");
        assert_eq!(discount.because.via, Via::Named);
        assert_eq!(
            discount.subjects,
            Subjects::Edges {
                relation: chain.bought,
                ends: vec![(chain.customers[1], chain.purchases[1])],
            },
            "a relation attribute's answer is an edge and not a row of either end"
        );
        let mut died = vec![chain.customers[1], chain.purchases[1]];
        died.sort_unstable();
        assert_eq!(schedule.objects(), died, "the two ends and nothing else");
        assert_eq!(schedule.reached(), 2, "one aggregation, one edge answer");
        // What dies in a cache is keyed by the answer and not by the instance, which is the only way the edge
        // attribute's entry can be dropped without dropping a row of either end.
        let mut want = vec![
            (
                Observer::Derived(chain.spent),
                Held::Instance(chain.customers[1]),
            ),
            (
                Observer::Derived(chain.discount),
                Held::edge(chain.bought, chain.customers[1], chain.purchases[1]),
            ),
        ];
        want.sort_unstable();
        assert_eq!(schedule.answers(), want);
    }

    #[test]
    fn a_membership_change_reaches_the_aggregations_over_a_link() {
        // No cell moved: a row arrived. The aggregation spanning the relation must still be rebuilt, which is
        // the promise `fact` makes about `Members` and `Fields` being different sources rather than one.
        let chain = chain();
        let reach = linked(&chain);
        let order = chain.graph.order().to_vec();
        let mut delta = Delta::new();
        delta.push(Change::Member {
            obj: chain.lines[0],
        });
        let schedule = chain
            .graph
            .schedule(&chain.ir, &delta, &order, 100, &reach)
            .expect("the closure fits");
        let total = schedule
            .find(Observer::Derived(chain.total))
            .expect("the line arrived inside a purchase");
        assert_eq!(
            total.because.change,
            Change::Member {
                obj: chain.lines[0]
            }
        );
        assert_eq!(total.because.via, Via::Over(chain.purchase_line));
        assert_eq!(
            total.subjects,
            Subjects::Instances(vec![chain.purchases[0]]),
            "{:?}",
            total.because
        );
        assert_eq!(
            schedule.reached(),
            2,
            "and the one customer who sums that purchase"
        );

        // The other direction: a purchase arriving dirties the link's own attribute and the spend over it,
        // and changes nothing about a line, whose unit no derivation of the purchase's is declared against.
        let mut delta = Delta::new();
        delta.push(Change::Member {
            obj: chain.purchases[1],
        });
        let schedule = chain
            .graph
            .schedule(&chain.ir, &delta, &order, 100, &reach)
            .expect("the closure fits");
        let discount = schedule
            .find(Observer::Derived(chain.discount))
            .expect("an edge of the relation exists now");
        assert_eq!(
            discount.because.via,
            Via::Over(chain.bought),
            "the attribute is reached over the link, not swept"
        );
        assert_eq!(
            discount.subjects,
            Subjects::Edges {
                relation: chain.bought,
                ends: vec![(chain.customers[1], chain.purchases[1])],
            }
        );
        assert_eq!(schedule.len(), 2);
        assert!(
            schedule.find(Observer::Derived(chain.total)).is_none(),
            "a purchase arriving writes no line's cells"
        );
    }

    #[test]
    fn no_change_means_no_work() {
        let chain = chain();
        let reach = linked(&chain);
        let order = chain.graph.order().to_vec();
        let schedule = chain
            .graph
            .schedule(&chain.ir, &Delta::new(), &order, 0, &reach)
            .expect("an empty write set cannot exceed a budget of zero");
        assert!(schedule.is_empty() && schedule.reached() == 0);
    }

    /// A screen over one unit, so the paint half of the walk has declarations to narrow. `distant` reads a field
    /// of *another* unit, which is the case no declared link can justify and the sweep path therefore has to own.
    struct Screen {
        ir: ApplicationIr,
        graph: DependencyGraph,
        count: SymbolId,
        other: SymbolId,
        deep: SymbolId,
        shown: SymbolId,
        widget: SymbolId,
        gadget: SymbolId,
        far: SymbolId,
        widgets: Vec<ObjId>,
        gadgets: Vec<ObjId>,
        fars: Vec<ObjId>,
        title: SymbolId,
        shown_binding: SymbolId,
        grid_binding: SymbolId,
        push: SymbolId,
        across_binding: SymbolId,
    }

    fn element(ir: &ApplicationIr, view: &str, name: &str) -> SymbolId {
        ir.views
            .iter()
            .find(|item| &*item.name == view)
            .and_then(|item| {
                // An element keeps no name of its own once lowered: its identity path ends with the
                // declaration's name, which is also what a dump and a repaint line print.
                item.elements
                    .iter()
                    .find(|node| ir.symbol_path(node.id).rsplit('.').next() == Some(name))
            })
            .map(|node| node.id)
            .unwrap_or_else(|| panic!("{view}.{name} is a declared element"))
    }

    fn screen() -> Screen {
        let source = r#"{"format":"uar/1","app":{"name":"shop","version":"0.1.0"},
            "units":[
                {"name":"widget","properties":[
                    {"name":"count","type":"int","required":true},
                    {"name":"shown","type":"int","derived":"1"}]},
                {"name":"gadget","properties":[{"name":"other","type":"int","required":true}]},
                {"name":"far","properties":[{"name":"deep","type":"int","required":true}]}],
            "views":[
                {"name":"board","unit":"widget","kind":"list","elements":[
                    {"kind":"heading","name":"title","label":"Widgets"},
                    {"kind":"status","name":"shown","bind":"shown"},
                    {"kind":"table","name":"grid","bind":"widget"},
                    {"kind":"button","name":"push","label":"Push"}]},
                {"name":"distant","unit":"gadget","kind":"list","elements":[
                    {"kind":"status","name":"across","bind":"other"}]}]}"#;
        let mut lowered = Diagnostics::new();
        let ir = crate::compiler::lower::build(source, &mut lowered).expect("fixture lowers");
        let field = |unit, name| {
            ir.unit_by_name(unit)
                .and_then(|owner| owner.property(name))
                .unwrap_or_else(|| panic!("{unit}.{name} is a declared property"))
                .id
        };
        let (count, shown, other, deep) = (
            field("widget", "count"),
            field("widget", "shown"),
            field("gadget", "other"),
            field("far", "deep"),
        );
        let widget = ir.unit_by_name("widget").expect("widget").id;
        let gadget = ir.unit_by_name("gadget").expect("gadget").id;
        let far = ir.unit_by_name("far").expect("far").id;
        // The facts are what the checker would have proved of each binding's own expression.
        let facts = vec![
            Fact {
                observer: Observer::Derived(shown),
                source: Source::Field(count),
                location: Loc::Whole,
            },
            Fact {
                observer: Observer::Derived(shown),
                source: Source::Members(widget),
                location: Loc::Whole,
            },
            Fact {
                observer: Observer::Element(element(&ir, "board", "shown")),
                source: Source::Field(shown),
                location: Loc::Whole,
            },
            Fact {
                observer: Observer::Element(element(&ir, "board", "grid")),
                source: Source::Members(widget),
                location: Loc::Whole,
            },
            Fact {
                observer: Observer::Element(element(&ir, "distant", "across")),
                source: Source::Field(deep),
                location: Loc::Whole,
            },
        ];
        let mut diagnostics = Diagnostics::new();
        let graph = DependencyGraph::analyze(&ir, facts, &mut diagnostics);
        assert!(
            !diagnostics
                .items()
                .iter()
                .any(|item| item.severity == crate::diagnostic::Severity::Error),
            "{:?}",
            diagnostics.items()
        );
        let widgets: Vec<ObjId> = (1..=3).map(|seq| ObjId::new(widget, seq)).collect();
        let gadgets: Vec<ObjId> = (1..=2).map(|seq| ObjId::new(gadget, seq)).collect();
        let fars: Vec<ObjId> = (1..=2).map(|seq| ObjId::new(far, seq)).collect();
        Screen {
            title: element(&ir, "board", "title"),
            shown_binding: element(&ir, "board", "shown"),
            grid_binding: element(&ir, "board", "grid"),
            push: element(&ir, "board", "push"),
            across_binding: element(&ir, "distant", "across"),
            ir,
            graph,
            count,
            other,
            deep,
            shown,
            widget,
            gadget,
            far,
            widgets,
            gadgets,
            fars,
        }
    }

    fn standing(screen: &Screen) -> Fixture {
        Fixture::new(
            vec![
                (screen.widget, screen.widgets.clone()),
                (screen.gadget, screen.gadgets.clone()),
                (screen.far, screen.fars.clone()),
            ],
            Vec::new(),
        )
    }

    #[test]
    fn a_binding_paints_the_rows_its_derivation_reached() {
        // The milestone's claim in one line: writing one widget's count repaints that widget's row and no other,
        // by the same narrowing that rebuilt its answer, and blamed on the same change.
        let screen = screen();
        let reach = standing(&screen);
        let moved = screen.widgets[1];
        let mut delta = Delta::new();
        delta.push(Change::Cell {
            field: screen.count,
            obj: moved,
        });
        let order = screen.graph.order().to_vec();
        let schedule = screen
            .graph
            .schedule(&screen.ir, &delta, &order, 100, &reach)
            .expect("one row of one derivation");
        let paint = schedule
            .paint(Observer::Element(screen.shown_binding))
            .expect("the binding shows the answer this write moved");
        assert_eq!(paint.subjects, Subjects::Instances(vec![moved]));
        assert_eq!(paint.because.via, Via::Named);
        assert_eq!(
            paint.because.change,
            Change::Cell {
                field: screen.count,
                obj: moved,
            }
        );
        assert_eq!(schedule.reached(), 1, "the recomputation of `shown`");
        assert_eq!(schedule.shown(), 1, "and one row to paint");
        assert_eq!(schedule.paints().len(), 1);
        assert!(
            schedule
                .paint(Observer::Element(screen.grid_binding))
                .is_none(),
            "a table shows membership, which a write to one cell of one row did not move"
        );
    }

    #[test]
    fn a_repaint_charges_no_impact_budget() {
        // `--max-impact` bounds derived answers, and a binding produces none. Were a row to paint charged, the
        // size of a view would decide whether a write set may commit.
        let screen = screen();
        let reach = standing(&screen);
        let mut delta = Delta::new();
        delta.push(Change::Cell {
            field: screen.count,
            obj: screen.widgets[0],
        });
        let order = screen.graph.order().to_vec();
        let fits = screen
            .graph
            .schedule(&screen.ir, &delta, &order, 1, &reach)
            .expect("one recomputation, and the paint beside it costs nothing");
        assert_eq!((fits.reached(), fits.shown()), (1, 1));
        let refused = screen
            .graph
            .schedule(&screen.ir, &delta, &order, 0, &reach)
            .expect_err("the derivation alone does not fit");
        match refused {
            Refusal::Impact { reached, budget } => {
                assert_eq!(reached, 1, "counted from the recomputation only");
                assert_eq!(budget, 0);
            }
            other => panic!("a budget question answered with {other:?}"),
        }
    }

    #[test]
    fn a_plan_that_omits_a_reached_repaint_is_refused() {
        // The same disagreement `UAR061` reports for a derivation, reported for a screen: the write reaches the
        // binding and the program has no instruction for it, so the user sees an answer the runtime never gave.
        let screen = screen();
        let reach = standing(&screen);
        let mut delta = Delta::new();
        delta.push(Change::Cell {
            field: screen.count,
            obj: screen.widgets[0],
        });
        let blind = vec![Observer::Derived(screen.shown)];
        let refused = screen
            .graph
            .schedule(&screen.ir, &delta, &blind, 100, &reach)
            .expect_err("a plan that paints nothing");
        assert_eq!(
            refused,
            Refusal::Unlisted {
                observer: Observer::Element(screen.shown_binding),
            }
        );
        let said = refused.describe(&screen.ir);
        assert!(said.contains("repaint"), "{said}");
        assert!(!said.contains("rebuild"), "{said}");
    }

    #[test]
    fn a_binding_reached_without_a_link_sweeps_and_says_so() {
        // `distant.across` reads another unit's field and declares no link joining them, so nothing narrows which
        // of its rows moved. Sweeping is the honest answer, and it is recorded as one instead of being called
        // incremental: this is the case Design G refuses to hide.
        let screen = screen();
        let reach = standing(&screen);
        let mut delta = Delta::new();
        delta.push(Change::Cell {
            field: screen.deep,
            obj: screen.fars[0],
        });
        let order = screen.graph.order().to_vec();
        let schedule = screen
            .graph
            .schedule(&screen.ir, &delta, &order, 100, &reach)
            .expect("a sweep is still work that fits");
        let paint = schedule
            .paint(Observer::Element(screen.across_binding))
            .expect("the field it reads moved");
        assert!(paint.is_swept());
        assert_eq!(paint.because.via, Via::Swept(screen.gadget));
        assert_eq!(paint.subjects, Subjects::Instances(screen.gadgets.clone()));
        assert_eq!(
            schedule.reached(),
            0,
            "nothing was recomputed to paint this"
        );
        assert!(
            schedule.swept().is_empty(),
            "the sweep belongs to a paint and not to a recomputation"
        );
    }

    #[test]
    fn a_change_the_view_never_reads_paints_nothing() {
        let screen = screen();
        let reach = standing(&screen);
        let mut delta = Delta::new();
        delta.push(Change::Cell {
            field: screen.other,
            obj: screen.gadgets[0],
        });
        let order = screen.graph.order().to_vec();
        let schedule = screen
            .graph
            .schedule(&screen.ir, &delta, &order, 100, &reach)
            .expect("a change nobody reads is no work at all");
        assert!(schedule.entries().is_empty() && schedule.paints().is_empty());
        assert_eq!((schedule.reached(), schedule.shown()), (0, 0));
    }

    #[test]
    fn a_heading_and_a_button_present_no_rows() {
        // The rule `Runtime::element` used to keep to itself, now stated once on the IR: an element with no
        // binding answers a label, and a button answers an operation. Neither stands on rows a write could reach.
        let screen = screen();
        let reach = standing(&screen);
        assert_eq!(screen.ir.element_unit(screen.title), None);
        assert_eq!(screen.ir.element_unit(screen.push), None);
        assert_eq!(
            screen.ir.element_unit(screen.shown_binding),
            Some(screen.widget)
        );
        let mut delta = Delta::new();
        delta.push(Change::Member {
            obj: screen.widgets[0],
        });
        let order = screen.graph.order().to_vec();
        let schedule = screen
            .graph
            .schedule(&screen.ir, &delta, &order, 100, &reach)
            .expect("a new row is a membership change");
        let painted: Vec<SymbolId> = schedule
            .paints()
            .iter()
            .map(|paint| paint.observer.symbol())
            .collect();
        assert_eq!(
            painted,
            vec![screen.grid_binding, screen.shown_binding],
            "the label and the button are absent; the table is reached by the membership change itself, while \
             the status waits for the derivation it shows"
        );
        assert_eq!(
            schedule
                .paint(Observer::Element(screen.grid_binding))
                .map(|paint| paint.because.via),
            Some(Via::Named),
            "the row the change named outright"
        );
    }
}
