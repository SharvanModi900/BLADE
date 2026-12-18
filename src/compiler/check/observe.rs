//! Recording what a declaration reads, while the checker is still deciding what it means.
//!
//! # Why the checker is the only author of dependency facts
//!
//! Resolution is the one place that knows whether a path denoted a stored field, a unit's membership
//! or a relation's links — and whether it denoted nothing at all. Anything downstream that re-walked
//! the expression to find out would be a second resolver, and the second resolver is always subtly
//! wrong: it disagrees about an optional, an aggregate or a traversal, and the disagreement appears as
//! a derived value that was never recomputed. So each resolution that *succeeds* reports itself here,
//! and dependency analysis is left with only ordering to decide.
//!
//! # Why a read keeps its spelling
//!
//! Two consumers, one record. [`Fact`] answers "who must wait for whom", which needs only the source;
//! the execution image answers "which instruction fetches this operand", which needs the source *plus*
//! the path it came from and whether the result was a single value or a set. Emitting the instruction
//! sequence from the recorded spelling is what lets the image compile derivations without resolving a
//! single name — the [access](super::Access) is the checker's own conclusion, handed over.
//!
//! # Why nothing is recorded on failure
//!
//! A reference that failed has already been reported at its own location. Recording it as a read would
//! turn a rejected definition into a graph edge that no declaration provides, which is exactly the
//! ungrounded fact `UAR802` exists to catch.

use super::*;
use crate::dependency::{Fact, Source};

impl Checker<'_> {
    /// Infer one expression on behalf of one declaration, so every read it proves is attributed.
    ///
    /// Nesting is preserved rather than assumed impossible: a rule that inspects another rule's
    /// projection must not leak its reads into the outer declaration. Answering `T` rather than a
    /// [type](Ty) because a *statement* is observed too, and a statement's business is the record it leaves
    /// behind rather than a value it returns.
    pub(super) fn observing<T>(&mut self, reader: Reader, run: impl FnOnce(&mut Self) -> T) -> T {
        let previous = self.reader.replace(reader);
        let inferred = run(self);
        self.reader = previous;
        inferred
    }

    /// Record one proved read, as written. A no-op while no declaration is being observed, which is
    /// how operation inputs and preconditions stay out of the graph without a special case anywhere
    /// else in resolution.
    ///
    /// `sources` is a list because one reference can genuinely read several things: traversing
    /// `purchases` reads the links of the relation *and* the membership of the unit it reaches. The
    /// order is the order the runtime needs them in, which is why it is kept rather than sorted.
    pub(super) fn read(&mut self, path: &str, sources: &[Source], set: bool, location: &Loc) {
        self.read_slot(path, sources, set, None, location);
    }

    /// As [`read`](Self::read), for a reference a body reached through one of its own names.
    ///
    /// The slot is the difference between the two: an access rooted at `this` is answered by the instance the
    /// plan already stands on, and one rooted at `row` has to say which instance the machine means — the
    /// binding to fetch it from and the unit to stand on it by.
    pub(super) fn read_slot(
        &mut self,
        path: &str,
        sources: &[Source],
        set: bool,
        slot: Option<Slot>,
        location: &Loc,
    ) {
        let Some(reader) = self.reader else {
            return;
        };
        let known = self
            .accesses
            .iter()
            .any(|access| access.reader == reader && &*access.path == path && access.set == set);
        if !known {
            self.accesses.push(Access {
                reader,
                path: path.into(),
                sources: sources.to_vec(),
                set,
                slot,
                location: location.clone(),
            });
        }
        // A guard is compiled, not ordered: nothing it reads can go stale, so it earns no edge.
        let Reader::State(observer) = reader else {
            return;
        };
        for &source in sources {
            let fact = Fact {
                observer,
                source,
                location: location.clone(),
            };
            if !self.facts.contains(&fact) {
                self.facts.push(fact);
            }
        }
    }
}
