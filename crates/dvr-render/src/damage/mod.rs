//! Damage tracking: which screen regions may have changed this frame.
//!
//! Three cooperating pieces, all GPU-free and unit-testable:
//! * [`DamageRegion`] — one damaged box in integer physical pixels, with the set-ops the rest builds on.
//! * [`merge`] — collapses a raw pile of boxes into a compact, cost-aware list under a [`MergeConfig`].
//! * [`DamageTracker`] — the per-frame accumulator a change analysis feeds, clipping to the viewport and
//!   reporting total area / coverage for the scheduler's full-vs-partial decision.

mod merge;
mod region;
mod tracker;

pub use merge::{MergeConfig, merge};
pub use region::DamageRegion;
pub use tracker::DamageTracker;
