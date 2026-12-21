//! Render caching: content-addressed subtree fingerprints and a bounded, dependency-aware command cache.
//!
//! * [`fingerprint`] hashes each node's whole subtree (content, geometry, opacity and child *order*), so an
//!   ancestor is invalidated whenever anything beneath it changes — never trusting the hash alone.
//! * [`layer`] is the [`RenderCache`]: a byte-bounded map of subtree→commands, validated by id, version,
//!   fingerprint and subtree size together, with least-recently-used eviction.

mod fingerprint;
mod layer;

pub use fingerprint::{Fingerprint, subtree_fingerprints};
pub use layer::{CacheStats, RenderCache, RenderCacheEntry};
