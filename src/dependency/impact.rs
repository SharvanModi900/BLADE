//! Reach: what one write invalidates, and what a declaration is allowed to read.
//!
//! # The closure, not the neighbourhood
//!
//! Writing `line.quantity` changes `line.amount`, which changes `order.total`, which may fail a
//! constraint and repaint a binding. Only the transitive closure is a correct answer to "what changed
//!?", and it must be walked in the graph's recompute order so each node sees finished inputs. Design G
//! is satisfied exactly here: the set is minimal *and* complete, which a "recompute the unit" policy is
//! not.
//!
//! # The footprint is a grant, and a limit
//!
//! An operation declares `reads` and `writes`. Those declarations are what the execution engine may
//! touch — nothing more. This module decides whether a source is inside a declared footprint, which
//! turns "did the author declare the reachability they rely on" into a compile error instead of a
//! silently stale derived value.

use crate::definition::ir::{ApplicationIr, Effect, FieldOwner};
use crate::dependency::fact::{Observer, Source};
use crate::dependency::graph::DependencyGraph;

/// Everything one set of writes reaches, already in recompute order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Impact {
    /// Derived fields to recompute, producers before their consumers.
    pub recompute: Vec<Observer>,
    /// Constraints to re-verify.
    pub verify: Vec<Observer>,
    /// View bindings to re-render.
    pub render: Vec<Observer>,
    /// Every source the closure needed, sorted. The image compares this against the declaration.
    pub needs: Vec<Source>,
}

impl Impact {
    pub fn is_empty(&self) -> bool {
        self.recompute.is_empty() && self.verify.is_empty() && self.render.is_empty()
    }

    pub fn len(&self) -> usize {
        self.recompute.len() + self.verify.len() + self.render.len()
    }

    /// The observers the compiled program emits work for, in the order it emits them.
    ///
    /// Recomputations then repaints, which is exactly how the plan assembler lays the block out: recompute,
    /// verify, render. This is the sequence the runtime hands to
    /// [`DependencyGraph::schedule`](crate::dependency::DependencyGraph::schedule), because the question a
    /// [`Refusal::Sequence`](crate::dependency::Refusal::Sequence) or a
    /// [`Refusal::Unlisted`](crate::dependency::Refusal::Unlisted) asks is about *the plan*, not about the half
    /// of it that produces answers — a binding a write reaches and the program never repaints is a stale screen
    /// just as surely as an unrebuilt total is a stale value.
    pub fn scheduled(&self) -> Vec<Observer> {
        self.recompute
            .iter()
            .chain(self.render.iter())
            .copied()
            .collect()
    }
}

impl DependencyGraph {
    /// The transitive invalidation set of `writes`, in recompute order.
    ///
    /// A derived field's own value is a source others read, so the walk continues *through* a node it
    /// has already queued; that is the difference between an invalidation engine and a one-level list.
    pub fn impact(&self, writes: &[Source]) -> Impact {
        let mut impact = Impact::default();
        let mut queued: Vec<Observer> = Vec::new();
        let mut pending: Vec<Source> = writes.to_vec();
        pending.sort_unstable();
        pending.dedup();
        while let Some(source) = pending.pop() {
            for &observer in self.triggered_by(source) {
                if queued.contains(&observer) {
                    continue;
                }
                queued.push(observer);
                if let Some(produced) = observer.produces() {
                    if !pending.contains(&produced) {
                        pending.push(produced);
                        pending.sort_unstable();
                    }
                }
            }
        }
        // `queued` was discovered source by source, so it is projected back through `order`, which is
        // the only sequence in which recomputation sees finished inputs.
        let ordered: Vec<Observer> = self
            .order()
            .iter()
            .copied()
            .filter(|observer| queued.contains(observer))
            .collect();
        for observer in &ordered {
            match observer {
                Observer::Derived(_) => impact.recompute.push(*observer),
                Observer::Constraint(_) => impact.verify.push(*observer),
                Observer::Element(_) => impact.render.push(*observer),
            }
        }
        let mut needs: Vec<Source> = queued
            .iter()
            .flat_map(|o| self.reads(*o))
            .copied()
            .collect();
        needs.sort_unstable();
        needs.dedup();
        impact.needs = needs;
        impact
    }
}

/// The access a set of declared effects grants.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Footprint {
    declared: Vec<Effect>,
}

impl Footprint {
    pub fn new(declared: impl IntoIterator<Item = Effect>) -> Self {
        let mut declared: Vec<Effect> = declared.into_iter().collect();
        declared.sort_by_key(|effect| (matches!(effect, Effect::Relation(_)), effect.symbol().0));
        declared.dedup();
        Footprint { declared }
    }

    pub fn declared(&self) -> &[Effect] {
        &self.declared
    }

    /// Whether `source` is inside the grant.
    ///
    /// Naming a unit grants its membership and every property it declares; naming a relation grants
    /// its links and its attributes. Nothing else is reachable, and that is the point: a grant that
    /// quietly included "and anything you can navigate to" would make the declaration decorative.
    pub fn allows(&self, ir: &ApplicationIr, source: Source) -> bool {
        self.declared.iter().any(|effect| match (effect, source) {
            (Effect::Unit(unit), Source::Members(candidate)) => *unit == candidate,
            (Effect::Relation(relation), Source::Links(candidate)) => *relation == candidate,
            (Effect::Unit(unit), Source::Field(field)) => match ir.field_owner(field) {
                Some(FieldOwner::Unit(index, _)) => {
                    ir.units.get(index).is_some_and(|owner| owner.id == *unit)
                }
                _ => false,
            },
            (Effect::Relation(relation), Source::Field(field)) => match ir.field_owner(field) {
                Some(FieldOwner::Relation(index, _)) => ir
                    .relations
                    .get(index)
                    .is_some_and(|item| item.id == *relation),
                _ => false,
            },
            _ => false,
        })
    }

    /// Sources the plan needs that the declaration never granted, in graph order.
    pub fn gaps(&self, ir: &ApplicationIr, needs: &[Source]) -> Vec<Source> {
        needs
            .iter()
            .copied()
            .filter(|source| !self.allows(ir, *source))
            .collect()
    }
}
