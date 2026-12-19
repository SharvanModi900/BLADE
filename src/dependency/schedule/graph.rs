//! The scheduler: the per-instance walk that turns a [`Delta`] into the [`Schedule`] a call must run.
//!
//! [`DependencyGraph::schedule`] is the whole of milestone 6's runtime promise, and it is kept apart from the
//! report types it fills because the two answer different questions — *what did this change reach, and in what
//! order* here, versus *what does a finished schedule say* beside it. Everything below is the closure: the
//! movement a change names, the routes that narrow it to rows, and the budget that refuses rather than truncates.

use std::collections::HashMap;

use crate::definition::ir::{ApplicationIr, FieldOwner};
use crate::dependency::change::{Change, Delta};
use crate::dependency::fact::{Observer, Source};
use crate::dependency::graph::DependencyGraph;
use crate::identity::{ObjId, SymbolId};

use super::{Entry, Paint, Reach, Refusal, Schedule, Subjects, Via, Why};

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
