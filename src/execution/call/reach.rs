//! The read-only view a [`Schedule`](crate::dependency::Schedule) uses to narrow a write set,
//! answered against the live graph the activation stands on.

use crate::dependency::schedule::Reach;
use crate::identity::{ObjId, SymbolId};

use super::Frame;

/// The state a [`Schedule`](crate::dependency::Schedule) may ask about while it narrows a write set.
///
/// The frame is the right thing to answer these four questions, because it is where the *declared* reach of a
/// derivation is being turned into instances, and it already routes every read through the [`Host`](crate::execution::Host) the call
/// was given. Nothing is recorded here: a schedule deciding which rows exist is not a fact the activation
/// reasoned from for its answer, and the transcript belongs to the reads that produced a value.
impl Reach for Frame<'_> {
    fn members(&self, unit: SymbolId) -> Vec<ObjId> {
        self.state.members(unit)
    }

    fn targets(&self, relation: SymbolId, from: ObjId) -> Vec<ObjId> {
        self.state.reach(Some(from), relation)
    }

    fn sources(&self, relation: SymbolId, to: ObjId) -> Vec<ObjId> {
        self.state
            .edges(relation)
            .into_iter()
            .filter(|(_, far)| *far == to)
            .map(|(near, _)| near)
            .collect()
    }

    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)> {
        self.state.edges(relation)
    }
}
