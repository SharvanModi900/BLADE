//! A bounded, dependency-aware render cache.
//!
//! What this cache reuses is *planning work*: the ordered [`SceneCommand`] list a subtree projects to. On a
//! frame where a subtree's fingerprint, version, generational id and node count all still match what was
//! cached, the projection it produced last time is still correct and can be handed straight back instead of
//! re-walking the snapshot — the CPU-side win incremental rendering is measured by (see
//! [`crate::composition::Scheduler`]). Reusing rendered *pixels* is the GPU compositor's job
//! ([`crate::composition::Compositor`]), backed by a single viewport-sized render target, so GPU memory is
//! bounded by construction.
//!
//! Correctness rules the cache enforces:
//! * A hit requires **all four** guards to agree (id, version, fingerprint, subtree size) — never hash alone.
//! * A recycled generational slot (same index, new generation) is a different node, so it never hits the old
//!   entry.
//! * `budget_bytes` caps retained planning memory; over the cap the least-recently-used entries are evicted,
//!   keeping the footprint bounded whatever the scene size.

use std::collections::HashMap;

use dvr_core::Rect;
use dvr_scene::NodeId;

use crate::cache::fingerprint::Fingerprint;
use crate::scene::SceneCommand;

/// One node's cached planning result plus every guard needed to prove it is still valid.
#[derive(Clone, Debug)]
pub struct RenderCacheEntry {
    /// The full generational id the entry was captured for.
    pub id: NodeId,
    /// The node's scene version at capture.
    pub version: u64,
    /// Fingerprint over the node's whole subtree (see [`crate::cache::fingerprint`]).
    pub fingerprint: Fingerprint,
    /// Node count in the subtree — a cheap independent check against fingerprint collisions.
    pub subtree_size: u32,
    /// Logical world bounds of the node (for damage intersection and debugging).
    pub bounds: Rect,
    /// The commands the subtree projects to, in draw order.
    pub commands: Vec<SceneCommand>,
    /// Estimated retained memory, used for budget accounting and eviction.
    pub cost_bytes: u64,
    /// Frame index of the most recent use (the LRU key).
    pub last_used: u64,
}

/// Cumulative cache counters, so a benchmark can prove reuse actually happened rather than trusting a claim.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub insertions: u64,
    pub evictions: u64,
    pub invalidations: u64,
    pub entries: usize,
    pub bytes_held: u64,
}

/// A `NodeId`-indexed, byte-bounded, LRU-evicting cache of subtree command lists.
#[derive(Debug)]
pub struct RenderCache {
    entries: HashMap<u32, RenderCacheEntry>,
    budget_bytes: u64,
    bytes_held: u64,
    frame: u64,
    hits: u64,
    misses: u64,
    insertions: u64,
    evictions: u64,
    invalidations: u64,
}

impl RenderCache {
    /// A cache capped at `budget_bytes` of retained planning memory. `0` means "hold nothing useful" (every
    /// insert is immediately evicted) rather than unbounded.
    pub fn new(budget_bytes: u64) -> Self {
        RenderCache {
            entries: HashMap::new(),
            budget_bytes,
            bytes_held: 0,
            frame: 0,
            hits: 0,
            misses: 0,
            insertions: 0,
            evictions: 0,
            invalidations: 0,
        }
    }

    /// Rough retained-memory estimate for a command list: a fixed per-command overhead plus text payload.
    pub fn estimate_cost(commands: &[SceneCommand]) -> u64 {
        let mut bytes = (commands.len() as u64) * 64;
        for cmd in commands {
            if let SceneCommand::Text { text, .. } = cmd {
                bytes += text.len() as u64;
            }
        }
        bytes
    }

    /// Advance the internal clock; call once per frame so LRU recency reflects real use.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
    }

    pub fn frame(&self) -> u64 {
        self.frame
    }

    /// Whether a valid entry exists for `id` — and, if so, mark it used and count a hit. All four guards must
    /// agree; a stale entry (any guard mismatched) is dropped and reported as a miss.
    pub fn is_valid(
        &mut self,
        id: NodeId,
        version: u64,
        fingerprint: Fingerprint,
        subtree_size: u32,
    ) -> bool {
        let hit = match self.entries.get(&id.index()) {
            Some(e) => {
                e.id == id
                    && e.version == version
                    && e.fingerprint == fingerprint
                    && e.subtree_size == subtree_size
            }
            None => false,
        };
        if hit {
            if let Some(e) = self.entries.get_mut(&id.index()) {
                e.last_used = self.frame;
            }
            self.hits += 1;
        } else {
            // A stale occupant must not linger to mis-satisfy a later probe.
            if self.entries.contains_key(&id.index()) {
                self.remove_index(id.index());
            }
            self.misses += 1;
        }
        hit
    }

    /// Borrow the cached command list for `id` (call after [`RenderCache::is_valid`] returns true).
    pub fn commands(&self, id: NodeId) -> Option<&[SceneCommand]> {
        self.entries
            .get(&id.index())
            .filter(|e| e.id == id)
            .map(|e| e.commands.as_slice())
    }

    /// Insert (or replace) the entry for a node, then enforce the memory budget.
    pub fn insert(&mut self, mut entry: RenderCacheEntry) {
        entry.last_used = self.frame;
        let cost = entry.cost_bytes;
        let key = entry.id.index();
        if let Some(old) = self.entries.insert(key, entry) {
            self.bytes_held = self.bytes_held.saturating_sub(old.cost_bytes);
        }
        self.bytes_held += cost;
        self.insertions += 1;
        self.evict_to_budget();
    }

    /// Drop the entry for one node (its subtree fingerprint changed, or it was removed).
    pub fn invalidate(&mut self, id: NodeId) -> bool {
        if self.remove_index(id.index()) {
            self.invalidations += 1;
            true
        } else {
            false
        }
    }

    /// Drop every entry — the correct response to a viewport/DPI change, where cached geometry is no longer
    /// meaningful.
    pub fn invalidate_all(&mut self) {
        self.invalidations += self.entries.len() as u64;
        self.entries.clear();
        self.bytes_held = 0;
    }

    fn remove_index(&mut self, index: u32) -> bool {
        if let Some(e) = self.entries.remove(&index) {
            self.bytes_held = self.bytes_held.saturating_sub(e.cost_bytes);
            return true;
        }
        false
    }

    /// Evict least-recently-used entries until held memory fits the budget.
    fn evict_to_budget(&mut self) {
        while self.bytes_held > self.budget_bytes {
            // Pick the oldest-used entry; ties resolved by index for determinism.
            let victim = self
                .entries
                .iter()
                .min_by(|a, b| (a.1.last_used, a.0).cmp(&(b.1.last_used, b.0)))
                .map(|(&k, _)| k);
            let Some(key) = victim else { break };
            if let Some(e) = self.entries.remove(&key) {
                self.bytes_held = self.bytes_held.saturating_sub(e.cost_bytes);
                self.evictions += 1;
            } else {
                break;
            }
        }
    }

    pub fn bytes_held(&self) -> u64 {
        self.bytes_held
    }
    pub fn budget(&self) -> u64 {
        self.budget_bytes
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits,
            misses: self.misses,
            insertions: self.insertions,
            evictions: self.evictions,
            invalidations: self.invalidations,
            entries: self.entries.len(),
            bytes_held: self.bytes_held,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::Rect;

    fn entry(id: NodeId, version: u64, fp: u64, size: u32, cost: u64) -> RenderCacheEntry {
        RenderCacheEntry {
            id,
            version,
            fingerprint: Fingerprint(fp),
            subtree_size: size,
            bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
            commands: vec![SceneCommand::Rect {
                rect: Rect::new(0.0, 0.0, 10.0, 10.0),
                color: dvr_core::Color::BLACK,
            }],
            cost_bytes: cost,
            last_used: 0,
        }
    }

    #[test]
    fn insert_then_hit() {
        let mut c = RenderCache::new(1_000_000);
        let id = NodeId::new(3, 0);
        c.insert(entry(id, 1, 99, 1, 64));
        assert!(c.is_valid(id, 1, Fingerprint(99), 1));
        let s = c.stats();
        assert_eq!((s.hits, s.misses), (1, 0));
        assert_eq!(s.entries, 1);
    }

    #[test]
    fn version_mismatch_is_a_miss() {
        let mut c = RenderCache::new(1_000_000);
        let id = NodeId::new(3, 0);
        c.insert(entry(id, 1, 99, 1, 64));
        assert!(!c.is_valid(id, 2, Fingerprint(99), 1), "version advanced");
        assert_eq!(c.stats().misses, 1);
    }

    #[test]
    fn generational_reuse_never_hits_the_old_entry() {
        let mut c = RenderCache::new(1_000_000);
        c.insert(entry(NodeId::new(5, 0), 1, 99, 1, 64));
        // Same slot, new generation: a different node despite the identical fingerprint/version.
        assert!(!c.is_valid(NodeId::new(5, 1), 1, Fingerprint(99), 1));
    }

    #[test]
    fn fingerprint_or_size_mismatch_is_a_miss() {
        let mut c = RenderCache::new(1_000_000);
        let id = NodeId::new(1, 0);
        c.insert(entry(id, 1, 99, 4, 64));
        assert!(
            !c.is_valid(id, 1, Fingerprint(100), 4),
            "fingerprint differs"
        );
        c.insert(entry(id, 1, 99, 4, 64));
        assert!(
            !c.is_valid(id, 1, Fingerprint(99), 5),
            "subtree size differs"
        );
    }

    #[test]
    fn invalidate_drops_one_entry() {
        let mut c = RenderCache::new(1_000_000);
        let id = NodeId::new(2, 0);
        c.insert(entry(id, 1, 7, 1, 64));
        assert!(c.invalidate(id));
        assert!(!c.is_valid(id, 1, Fingerprint(7), 1));
        assert_eq!(c.stats().invalidations, 1);
    }

    #[test]
    fn invalidate_all_clears_everything() {
        let mut c = RenderCache::new(1_000_000);
        for i in 0..5 {
            c.insert(entry(NodeId::new(i, 0), 1, i as u64, 1, 64));
        }
        assert_eq!(c.len(), 5);
        c.invalidate_all();
        assert!(c.is_empty());
        assert_eq!(c.bytes_held(), 0);
    }

    #[test]
    fn budget_evicts_least_recently_used() {
        let mut c = RenderCache::new(150); // holds two 64-byte entries, not three comfortably
        let a = NodeId::new(0, 0);
        let b = NodeId::new(1, 0);
        let d = NodeId::new(2, 0);
        c.insert(entry(a, 1, 1, 1, 64)); // frame 0
        c.begin_frame(); // frame 1
        c.insert(entry(b, 1, 2, 1, 64));
        c.begin_frame(); // frame 2
        // Touch `a` so it becomes the most-recently-used of the two; `b` is now LRU.
        assert!(c.is_valid(a, 1, Fingerprint(1), 1));
        c.insert(entry(d, 1, 3, 1, 64)); // pushes to 192 > 150 → evict LRU (`b`)
        assert!(c.bytes_held() <= 150);
        assert!(c.stats().evictions >= 1);
        assert!(
            c.is_valid(a, 1, Fingerprint(1), 1),
            "recently-used survivor stays"
        );
        assert!(!c.entries.contains_key(&b.index()), "LRU victim evicted");
    }

    #[test]
    fn replace_updates_byte_accounting() {
        let mut c = RenderCache::new(1000);
        let id = NodeId::new(1, 0);
        c.insert(entry(id, 1, 5, 1, 100));
        assert_eq!(c.bytes_held(), 100);
        c.insert(entry(id, 2, 6, 1, 30)); // replaces the same index
        assert_eq!(c.bytes_held(), 30, "old cost released on replace");
        assert_eq!(c.len(), 1);
    }
}
