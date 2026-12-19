//! The dependency-driven instructions: what the activation's writes reach, rebuilt
//! (`TX.RECOMPUTE`), re-verified (`TX.VERIFY`) and re-painted (`UI.RENDER`).

use crate::definition::ir::Severity;
use crate::dependency::Observer;
use crate::dependency::change::Delta;
use crate::dependency::schedule::{Refusal, Schedule, Subjects};
use crate::diagnostic::Loc;
use crate::execution::host::Focus;
use crate::execution::kernel;
use crate::execution::regs::Cell;
use crate::execution::trace::Trace;
use crate::execution::trap::{Kind, Trap};
use crate::identity::{ObjId, SymbolId};

use super::{Frame, Repaint, Shows};

impl<'a> Frame<'a> {
    /// Every focus a constraint quantifies across, in the state graph's own order.
    ///
    /// It lives on the frame rather than the runtime because answering it needs the live graph: which
    /// instances a unit holds and which edges a relation has is state, not definition.
    fn subjects(&mut self, id: SymbolId, at: &Loc) -> Result<Vec<Focus>, Trap> {
        let constraint = self.runtime.constraint(id, at)?;
        let Some(subject) = constraint.on else {
            // An application-wide rule is evaluated once, standing on nothing. A path inside it that
            // needs an instance will refuse rather than pick one.
            return Ok(vec![Focus::Whole]);
        };
        let mut focuses = Vec::new();
        if self.runtime.ir.unit(subject).is_some() {
            let held = self.state.members(subject);
            self.record(Trace::members(subject, held.clone()));
            focuses.extend(held.into_iter().map(Focus::Instance));
        } else if self.runtime.ir.relation(subject).is_some() {
            let ends = self.state.edges(subject);
            self.record(Trace::Edges {
                relation: subject,
                ends: ends.clone(),
            });
            focuses.extend(ends.into_iter().map(|(from, to)| Focus::Edge {
                relation: subject,
                from,
                to,
            }));
        } else {
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "TX.VERIFY",
                format!(
                    "'{}' is declared on '{}', which is neither a unit nor a relation",
                    constraint.name,
                    self.runtime.ir.symbol_path(subject)
                ),
            ));
        }
        // A verification reads every subject, so it is bounded by the same budget as any other read.
        self.meter.charge_rows(focuses.len(), at, "TX.VERIFY")?;
        Ok(focuses)
    }

    /// `TX.RECOMPUTE` — rebuild exactly the answers this call's *writes* reached.
    ///
    /// Being precise about what changed here is the milestone. The instruction used to walk the instances the
    /// activation had read, which answered "what did the call look at?" where the question is "what did the call
    /// move?": a write no read touched rebuilt nothing, and a read of a thousand products rebuilt a thousand
    /// answers for a change to one. Now the write set becomes a [`Delta`], the
    /// [graph](crate::dependency::DependencyGraph::schedule) decides which instances' answers it reaches and in
    /// what order, and an observer the write set does not reach rebuilds no rows — which is the right answer
    /// rather than a missing one, so the instruction still counts as one observer handled.
    pub fn recompute(&mut self, observer: Observer, at: &Loc) -> Result<(), Trap> {
        match observer {
            Observer::Derived(field) => {
                let focuses = self.rebuild(observer, at)?;
                let property = self.runtime.property(field, at, "TX.RECOMPUTE")?;
                for focus in focuses {
                    let value = self.entry(observer, focus, at, "TX.RECOMPUTE")?;
                    if let Cell::Scalar(value) = value {
                        self.check_declared(field, property, &value, at, "TX.RECOMPUTE")?;
                    }
                }
                self.report.recomputed += 1;
                Ok(())
            }
            // A plan's recompute list comes from the dependency engine, which puts constraints in `verify`
            // and bindings in `render`. Meeting one here means the two lists were assembled wrongly.
            Observer::Constraint(_) => self.verify(observer, at),
            Observer::Element(_) => self.render(observer, at),
        }
    }

    /// Where `observer`'s reached answers stand: one instance each, or one edge each.
    ///
    /// Foci rather than the schedule's [`Subjects`], because rebuilding an answer means running its program
    /// standing somewhere, and a relation attribute's answer belongs to the pair rather than to either end.
    fn rebuild(&mut self, observer: Observer, at: &Loc) -> Result<Vec<Focus>, Trap> {
        self.scheduled(at, "TX.RECOMPUTE")?;
        let entry = self
            .report
            .scheduled
            .as_ref()
            .and_then(|(_, schedule)| schedule.find(observer));
        let Some(entry) = entry else {
            return Ok(Vec::new());
        };
        Ok(match &entry.subjects {
            Subjects::Instances(objs) => objs.iter().copied().map(Focus::Instance).collect(),
            Subjects::Edges { relation, ends } => ends
                .iter()
                .map(|(from, to)| Focus::Edge {
                    relation: *relation,
                    from: *from,
                    to: *to,
                })
                .collect(),
        })
    }

    /// Decide this write set's closure once, and keep the answer until the write set grows.
    ///
    /// One decision per write set rather than one per instruction: two `TX.RECOMPUTE`s planning separately
    /// would reach two conclusions about one call, and the second could be ordered against a graph the first
    /// had already answered from.
    fn scheduled(&mut self, at: &Loc, op: &'static str) -> Result<(), Trap> {
        let wrote = self.report.wrote.len();
        if self
            .report
            .scheduled
            .as_ref()
            .is_some_and(|(count, _)| *count >= wrote)
        {
            return Ok(());
        }
        if wrote == 0 {
            // Nothing was changed, so nothing needs rebuilding. A query's recompute instructions are the plan
            // being faithful about what a write *would* owe, and an empty closure is the honest answer for a
            // call that moved no fact — narrowing it to the rows the query read is precisely the mistake above.
            self.report.scheduled = Some((0, Schedule::default()));
            return Ok(());
        }
        let mut delta = Delta::new();
        delta.extend(self.report.wrote.iter().copied());
        // The sequence the compiled plan emits, which is the only way to notice that a plan and the graph it
        // carries were built from different definitions: every symbol still resolves, and only the order lies.
        // Since milestone 7 the sequence carries its repaints too — a write reaching a binding the plan never
        // paints is as stale a screen as an unrebuilt total is a stale answer.
        let declared = match self
            .operation
            .and_then(|operation| self.runtime.image.plan(operation))
        {
            Some(plan) => plan.impact.scheduled(),
            // A bare derivation, or a test driving one instruction at a time, has no plan to disagree with.
            None => self.runtime.image.graph.order().to_vec(),
        };
        let graph = &self.runtime.image.graph;
        let ir = &self.runtime.ir;
        let budget = self.meter.limits.max_impact;
        let decided = graph.schedule(ir, &delta, &declared, budget, self);
        let schedule = match decided {
            Ok(schedule) => schedule,
            Err(refusal) => return Err(self.refused(refusal, at, op)),
        };
        self.report.scheduled = Some((wrote, schedule));
        Ok(())
    }

    /// A schedule the runtime refuses, in the form a report prints.
    ///
    /// Refused rather than worked around, in both directions. Trimming a closure to fit a budget leaves a
    /// stale answer behind a call that reported success; silently re-ordering a plan would answer a consumer
    /// from an input one step stale. The reader has to be told either happened, and by how much.
    fn refused(&self, refusal: Refusal, at: &Loc, op: &'static str) -> Trap {
        // Which of the two codes the refusal carries is decided by the graph's verdict and not by this method's
        // opinion about it, and the sentence is the dependency engine's own
        // ([`Refusal::describe`](crate::dependency::Refusal::describe)), so that a report written from the
        // schedule and a trap raised here cannot drift into describing two different plans.
        let kind = match refusal {
            Refusal::Impact { .. } => Kind::Impact,
            Refusal::Sequence { .. } | Refusal::Unlisted { .. } => Kind::OrderDisagrees,
        };
        let detail = refusal.describe(&self.runtime.ir);
        Trap::new(kind, at.clone(), op, detail)
    }

    /// `TX.VERIFY` — prove one rule still holds, over everything it quantifies across.
    ///
    /// Unlike a recompute, a verification is not narrowed to what was read: a constraint is a claim about
    /// the whole state graph, and checking only the rows a call happened to touch would report a state as
    /// valid that the definition calls invalid. `max_rows` is what bounds the cost.
    pub fn verify(&mut self, observer: Observer, at: &Loc) -> Result<(), Trap> {
        let Observer::Constraint(id) = observer else {
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "TX.VERIFY",
                "verification was asked for something the dependency engine never records as a rule",
            ));
        };
        let constraint = self.runtime.constraint(id, at)?;
        let message = (*constraint.message).to_string();
        let warning = constraint.severity == Severity::Warning;
        for focus in self.subjects(id, at)? {
            let cell = self.entry(observer, focus, at, "TX.VERIFY")?;
            let value = match cell {
                Cell::Scalar(value) => value,
                other => {
                    return Err(Trap::new(
                        Kind::TypeMismatch,
                        at.clone(),
                        "TX.VERIFY",
                        format!("'{}' evaluates to {}", constraint.name, other.shape()),
                    ));
                }
            };
            let held = match kernel::decide(&value, at, "TX.VERIFY") {
                Ok(held) => held,
                // Absence means the rule could not be decided, which for a warning is a finding rather
                // than a refusal: the state is incomplete, and saying so must not block a call the
                // definition marked as tolerable.
                Err(trap) if warning => {
                    self.report
                        .violations
                        .push((id, format!("{message} ({})", trap.detail)));
                    continue;
                }
                Err(trap) => return Err(trap),
            };
            if !held {
                if warning {
                    self.report.violations.push((id, message.clone()));
                    continue;
                }
                return Err(Trap::new(
                    Kind::ConstraintViolated,
                    at.clone(),
                    "TX.VERIFY",
                    message,
                ));
            }
        }
        self.report.verified += 1;
        Ok(())
    }

    /// `UI.RENDER` — answer what one binding shows now, and stop there.
    ///
    /// This instruction used to hand back a formatted string, which put a view's presentation inside the engine
    /// that evaluates expressions. It now hands back [`Shows`]: the rows, in identity order, and the cell each one
    /// holds. Deciding *which* rows is the schedule's job since milestone 7 — see `Frame::repaint_rows`.
    pub fn render(&mut self, observer: Observer, at: &Loc) -> Result<(), Trap> {
        let Observer::Element(id) = observer else {
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "UI.RENDER",
                "a repaint was asked for something that is not an experience element",
            ));
        };
        // One element, one label, one unit: all three come from the declaration, which is where `experience`
        // reads them from too, so the rule cannot be stated twice and drift.
        let label = match self.runtime.ir.element(id) {
            Some((_, element)) => element.display(self.runtime.ir.symbol_path(id)),
            None => {
                return Err(Trap::new(
                    Kind::StaleImage,
                    at.clone(),
                    "UI.RENDER",
                    format!("no element named '{}'", self.runtime.ir.symbol_path(id)),
                ));
            }
        };
        let shows = match self.runtime.ir.element_unit(id) {
            // Nothing stands per row: a heading, a button, or an element that declares no binding shows its
            // label, once.
            None => Shows::Label(label),
            Some(unit) => {
                // Whether the binding shows one fact about the table or one value per row comes from its compiled
                // answer, not from the element's kind: a table bound to a unit answers a set, and running it once
                // per member would report the row count once per row.
                if self
                    .runtime
                    .entry(observer)
                    .is_some_and(|(_, program)| program.answers_set())
                {
                    Shows::Single(self.entry(observer, self.focus, at, "UI.RENDER")?)
                } else {
                    let reached = self.repaint_rows(observer, at, "UI.RENDER")?;
                    // The unit is still asked who it holds, and still recorded as answering: a commit is
                    // validated against membership as a set, so narrowing *which* rows get an answer may not
                    // narrow the runtime's belief about which rows exist.
                    let held = self.state.members(unit);
                    self.record(Trace::members(unit, held.clone()));
                    let mut rows = Vec::new();
                    for obj in held {
                        if reached.as_ref().is_some_and(|want| !want.contains(&obj)) {
                            // The write reached nowhere near this row, so this repaint has no answer for it —
                            // which the frame reads as "still showing what it showed", not as a blank.
                            continue;
                        }
                        rows.push((
                            obj,
                            self.entry(observer, Focus::Instance(obj), at, "UI.RENDER")?,
                        ));
                    }
                    Shows::Rows(rows)
                }
            }
        };
        self.report.rendered.push(Repaint { element: id, shows });
        Ok(())
    }

    /// Which rows of `observer`'s view this activation's own writes reached.
    ///
    /// `None` says the question has no answer, because the call changed nothing: with an empty write set the plan
    /// is being faithful about what a write *would* owe (the same reasoning as [`Frame::scheduled`]), and a frame
    /// for a call that moved no fact is the whole table. `Some(rows)` is the milestone's promise — these rows and
    /// no others, in identity order — including the empty case, which says the write reached this binding
    /// nowhere.
    fn repaint_rows(
        &mut self,
        observer: Observer,
        at: &Loc,
        op: &'static str,
    ) -> Result<Option<Vec<ObjId>>, Trap> {
        if self.report.wrote.is_empty() {
            return Ok(None);
        }
        self.scheduled(at, op)?;
        let painted = self
            .report
            .scheduled
            .as_ref()
            .and_then(|(_, schedule)| schedule.paint(observer))
            .map(|paint| match paint.subjects.clone() {
                Subjects::Instances(objs) => objs,
                // A binding's owner is always the unit that declared it (`owner_of`), so the scheduler never
                // narrows a repaint to edges. Nothing to paint is the only other answer available here, and it
                // is the safe one: sweeping rows this schedule cannot explain is how a screen ends up disagreeing
                // with the state it is showing.
                Subjects::Edges { .. } => Vec::new(),
            });
        Ok(Some(painted.unwrap_or_default()))
    }
}
