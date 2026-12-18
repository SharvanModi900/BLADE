//! Dependency Engine — what must change when something else did.
//!
//! # Why this is its own subsystem and not a section of the checker
//!
//! The type checker knows which name a path denoted; the memory engine knows which cells a write
//! touched; the experience engine knows which bindings are on screen. None of them may answer "what
//! else is affected?", because each would answer it from its own corner and the union of three partial
//! answers is a stale value nobody can point at. One graph, owned here, is what makes Design G —
//! recompute only what is necessary, and everything that is necessary — decidable.
//!
//! # What is present, and what is designed
//!
//! * **Milestone 2 (now)**: the *static* graph. Facts the checker proved become edges, edges become a
//!   recompute order, and an order either exists or the definition is rejected (`UAR800`). The
//!   execution image consumes this, so the compiled plan and the runtime's invalidation agree by
//!   construction.
//! * **Milestone 6 (now)**: the *incremental* use. [`DependencyGraph::impact`] was already the primitive the
//!   memory engine would call after a write set, and what landed with it is the instance half it was always
//!   missing: a committed write set becomes a [`Delta`] of pinned [`Change`]s,
//!   [`DependencyGraph::schedule`] turns that into the minimal ordered [`Schedule`] of answers the write actually
//!   reached — with the reason each entry is in it, and a budget that refuses instead of truncating — and
//!   [`Cache`] holds a derived answer in the Reactive region until either that schedule or the answer's own
//!   [`Basis`] says it is no longer true. What is *not* here is a second model of what depends on what: the
//!   order, the edges and the closure rule are the milestone-2 graph's, reused at one-row granularity.
//!
//! # The one new subsystem edge
//!
//! `memory → dependency`. A store translates its own [`Record`](crate::memory::Record) alphabet into a [`Delta`]
//! and holds the cache, because it is the only thing that knows which instances it just changed. Dependency still
//! imports `definition::ir`, `diagnostic`, `identity` and `value` and nothing else: never `memory`, never
//! `execution`. That is why the mapping between a journal record and a change is written in
//! [`store`](crate::memory::store) rather than on these types, and why the scheduler is handed a [`Reach`] to ask
//! four questions of instead of a graph it would have to understand — which also keeps the promise this file was
//! written against, that nothing here knows what a file is.
//!
//! # Where a dependency decision is reported
//!
//! Two owners, and the split is deliberate. A decision taken *inside* an activation — a closure too large to pay
//! for, a plan whose order this graph cannot produce answers in — is a [`Trap`](crate::execution::Trap), because
//! there is an instruction to blame (`UAR060`, `UAR061`). A judgement about whether an answer can be trusted runs
//! where no instruction exists: an integrity check on a store, a question asked long after the activation that
//! computed the value. Those are carried by this subsystem's own [`Error`] (`UAR062`–`UAR064`), exactly as
//! [`memory`](crate::memory) has its own for the same reason.
//!
//! # The two facts this model insists on
//!
//! **A field write is not a membership change.** [`Source`] separates the value of a property from the
//! existence of an instance and from the presence of a link. Collapsing them is what makes
//! "recompute the whole unit" feel acceptable, and that approximation costs the runtime its claim to
//! minimal work.
//!
//! **Only declared reach counts.** The graph is built from what the checker resolved, and the checker
//! resolved only what the author declared reachable. So the graph is complete by construction: there is
//! no hidden edge for the runtime to discover while a user is waiting. At instance level this becomes a
//! stronger promise, because narrowing is what makes the work minimal: a [`Schedule`] entry is either named by
//! the change, or reached over a link the observer itself declared it reads, or it is a [`Via::Swept`] entry that
//! says out loud that nothing the definition declares narrows the reach. A silent sweep would be the
//! "recompute the unit" approximation dressed up as an incremental answer.
//!
//! # Files
//!
//! | file | owns |
//! |---|---|
//! | [`fact`] | the vocabulary: what a declaration reads, and who must react |
//! | [`graph`] | the static graph, and the one order every other structure is walked in |
//! | [`impact`] | the declaration-level closure of a write set |
//! | [`change`] | the same closure pinned to instances: [`Change`], [`Delta`] |
//! | [`schedule`] | the runtime closure: which answers, in what order, reached how |
//! | [`cache`] | derived answers, their basis, and the two ways an answer is refused |
//! | [`error`] | what the engine says when an answer cannot be trusted, and under which code |
//! | `dump`, `order` | the `uar dependency` text format, and the topological sort |

pub mod cache;
pub mod change;
pub mod error;
pub mod fact;
pub mod graph;
pub mod impact;
pub mod schedule;

mod dump;
mod order;

pub use cache::{Answer, Basis, Cache, Entry, Held, Moved, Observed, Part};
pub use change::{Change, Delta};
pub use dump::DEPENDENCY_FORMAT;
pub use error::{Error, Kind};
pub use fact::{Fact, Observer, Source};
pub use graph::{DependencyGraph, MAX_DERIVATION_DEPTH, Node};
pub use impact::{Footprint, Impact};
pub use schedule::{Reach, Refusal, Schedule, Subjects, Via, Why};

// `schedule::Entry` is deliberately not re-exported: a schedule entry and a cached answer would collide on the
// one name, and the cached answer is the type a caller constructs while a schedule entry is only ever read out of
// a `Schedule`. It stays reachable as `schedule::Entry`, which is also where its documentation lives.
// `schedule::Paint` follows the same rule for the same reason: it is read out of a `Schedule` next to its
// sibling entry, and never handed to a constructor.
