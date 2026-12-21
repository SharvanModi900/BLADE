//! The Milestone-5 bridge: a resource *version* is what tells the renderer something changed.
//!
//! Milestone 5 made DVR render incrementally: a subtree whose fingerprint is unchanged is not re-recorded, and
//! only damaged screen regions are repainted. That machinery asks one question — "is this input the same as the
//! input I cached?" — and a resource version answers it. A handle says *which* asset a node refers to; a version
//! says *which content* that reference currently means. Both are needed, and neither replaces the other:
//!
//! * A node keeps referring to the same handle across a hot-swapped icon, so scene structure, layout and M5
//!   subtree fingerprints stay stable while the pixels change.
//! * The version changes exactly when the content does ([`crate::ResourceRegistry::bump_version`]), so an
//!   unchanged version is proof that no repaint is owed — and a changed version is the damage signal, not a hint.
//!
//! [`ResourceVersions`] is the observer side: it remembers the version it last accounted for each resource, and
//! reports which resources have moved since. It is a *bridge*, not a second change-tracking system — the render
//! cache and damage tracker in `dvr-render` remain authoritative about what is dirty; this type only answers
//! "which resource versions differ from the ones already baked into those caches", which is exactly the input
//! they need.

use std::collections::HashMap;

use crate::id::ResourceHandle;
use crate::registry::ResourceRegistry;

/// A record of the resource versions already accounted for.
///
/// Keys are the scene-side `u64` (`dvr_scene::ResourceId`), which is a lossless packing of a
/// [`ResourceHandle`]: the same value a scene node stores and the same value an M5 subtree fingerprint hashes. So
/// a version lookup at paint time costs one hash, and a stale reference (same slot, older generation) is a
/// different key from the live resource it used to be — the two can never be confused in the record.
#[derive(Clone, Debug, Default)]
pub struct ResourceVersions {
    seen: HashMap<u64, u64>,
    /// How many times a version was observed to have moved, across the tracker's whole life.
    changed: u64,
}

impl ResourceVersions {
    pub fn new() -> Self {
        ResourceVersions::default()
    }

    /// Record that `scene_id` was accounted for at `version`. Returns whether that was a *change* — a new
    /// resource, or a version different from the one already recorded.
    ///
    /// The call site uses the return value to decide whether to damage pixels; the tracker does not decide that
    /// itself, because only the renderer knows what a change costs.
    pub fn observe(&mut self, scene_id: u64, version: u64) -> bool {
        match self.seen.insert(scene_id, version) {
            Some(previous) if previous == version => false,
            Some(_) => {
                self.changed += 1;
                true
            }
            None => {
                // First sight still counts as a change: nothing has ever accounted for this resource, so its
                // consumers owe it a draw.
                self.changed += 1;
                true
            }
        }
    }

    /// Compare every live resource against the record, returning the packed ids whose version moved — or which
    /// appeared — since the last call, plus the ids of resources that were removed.
    ///
    /// Removal is reported as a change on purpose: a scene node still holding a reference to a deleted resource
    /// must damage whatever it was drawing rather than keep a cached image of something that no longer exists.
    /// The vanished ids are dropped from the record afterwards, so a later re-registration of the same slot
    /// (a new generation, therefore a different packed id) is reported fresh.
    ///
    /// Output is sorted, so a caller's damage order — and therefore its repaint pattern — is reproducible.
    pub fn sync(&mut self, registry: &ResourceRegistry) -> Vec<u64> {
        let mut changed = Vec::new();
        for entry in registry.iter() {
            if self.observe(entry.id.pack(), entry.version) {
                changed.push(entry.id.pack());
            }
        }
        let mut gone: Vec<u64> = self
            .seen
            .keys()
            .copied()
            .filter(|packed| !registry.is_live(ResourceHandle::unpack(*packed)))
            .collect();
        gone.sort_unstable();
        for packed in &gone {
            // A removed resource is a change for its consumers, counted once.
            if self.seen.remove(packed).is_some() {
                self.changed += 1;
                changed.push(*packed);
            }
        }
        changed.sort_unstable();
        changed
    }

    /// The version last recorded for a resource, if it ever was.
    pub fn version_of(&self, scene_id: u64) -> Option<u64> {
        self.seen.get(&scene_id).copied()
    }

    /// Whether the tracker thinks this resource is current with `version` — the question a cache entry asks
    /// before it trusts itself.
    pub fn is_current(&self, scene_id: u64, version: u64) -> bool {
        self.seen.get(&scene_id) == Some(&version)
    }

    /// Drop one resource from the record without reporting it, e.g. after the host removed it deliberately and
    /// already damaged the affected region itself.
    pub fn forget(&mut self, scene_id: u64) -> bool {
        self.seen.remove(&scene_id).is_some()
    }

    /// Drop every entry the registry no longer holds. Returns how many were removed.
    pub fn retain(&mut self, registry: &ResourceRegistry) -> usize {
        let dead: Vec<u64> = self
            .seen
            .keys()
            .copied()
            .filter(|packed| !registry.is_live(ResourceHandle::unpack(*packed)))
            .collect();
        for packed in &dead {
            self.seen.remove(packed);
        }
        dead.len()
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    /// Cumulative change count, including first sightings.
    pub fn changes(&self) -> u64 {
        self.changed
    }

    /// Forget everything. The next [`ResourceVersions::sync`] reports every live resource as changed, which is the
    /// correct behaviour after a GPU device loss: every cached realization of every resource is suspect.
    pub fn clear(&mut self) {
        self.seen.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ResourceKind, ResourceState};

    #[test]
    fn a_new_resource_is_a_change_and_a_repeat_is_not() {
        let mut v = ResourceVersions::new();
        assert!(v.observe(7, 1), "never accounted for: a change");
        assert!(!v.observe(7, 1), "same version: nothing owed");
        assert!(v.observe(7, 2), "content replaced");
        assert_eq!(v.changes(), 2);
        assert_eq!(v.version_of(7), Some(2));
        assert!(v.is_current(7, 2) && !v.is_current(7, 1));
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn sync_reports_versions_from_the_registry() {
        let mut registry = ResourceRegistry::new();
        let a = registry.register(ResourceKind::Image);
        let b = registry.register(ResourceKind::Font);
        let mut v = ResourceVersions::new();
        let mut both = vec![a.pack(), b.pack()];
        both.sort_unstable();
        assert_eq!(v.sync(&registry), both, "both are new");
        assert!(v.sync(&registry).is_empty(), "nothing moved in between");
        registry.bump_version(b).unwrap();
        assert_eq!(v.sync(&registry), vec![b.pack()]);
        assert_eq!(v.changes(), 3);
    }

    #[test]
    fn sync_output_is_sorted_and_therefore_reproducible() {
        let mut registry = ResourceRegistry::new();
        let ids: Vec<u64> = (0..6)
            .map(|_| registry.register(ResourceKind::Image).pack())
            .collect();
        let mut v = ResourceVersions::new();
        let changed = v.sync(&registry);
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(
            changed, sorted,
            "damage order cannot depend on HashMap iteration"
        );
    }

    #[test]
    fn a_removed_resource_is_reported_once_and_then_forgotten() {
        let mut registry = ResourceRegistry::new();
        let id = registry.register(ResourceKind::Image);
        let mut v = ResourceVersions::new();
        assert_eq!(v.sync(&registry), vec![id.pack()]);
        registry.remove(id).unwrap();
        assert_eq!(
            v.sync(&registry),
            vec![id.pack()],
            "consumers must stop drawing it"
        );
        assert_eq!(v.len(), 0, "and the record no longer holds it");
        assert!(
            v.sync(&registry).is_empty(),
            "the removal was reported once, not every frame"
        );
        assert_eq!(v.changes(), 2);
    }

    #[test]
    fn a_recycled_slot_is_a_different_resource() {
        let mut registry = ResourceRegistry::new();
        let first = registry.register(ResourceKind::Image);
        registry.remove(first).unwrap();
        let second = registry.register(ResourceKind::Image);
        // The registry hands back the same slot with a newer generation, so the packed ids differ.
        assert_eq!(first.slot(), second.slot());
        assert_ne!(first.pack(), second.pack());
        let mut v = ResourceVersions::new();
        v.observe(first.pack(), 1);
        let changed = v.sync(&registry);
        assert_eq!(changed.len(), 2, "one appeared, one vanished");
        assert!(
            changed.contains(&first.pack()) && changed.contains(&second.pack()),
            "both are reported: {changed:?}"
        );
        assert_eq!(v.len(), 1, "the vanished resource leaves the record");
        assert_eq!(v.version_of(first.pack()), None);
        assert_eq!(
            v.version_of(second.pack()),
            Some(1),
            "the replacement is recorded on its own terms"
        );
        assert!(
            !v.is_current(first.pack(), 1),
            "a stale handle is never current"
        );
        assert!(v.is_current(second.pack(), 1));
    }

    #[test]
    fn retain_sweeps_only_the_dead() {
        let mut registry = ResourceRegistry::new();
        let live = registry.register(ResourceKind::Image);
        let dead = registry.register(ResourceKind::Image);
        let mut v = ResourceVersions::new();
        v.observe(live.pack(), 1);
        v.observe(dead.pack(), 1);
        v.observe(ResourceHandle::new(999, 3).pack(), 1);
        registry.remove(dead).unwrap();
        assert_eq!(v.retain(&registry), 2);
        assert_eq!(v.len(), 1);
        assert!(v.version_of(live.pack()).is_some());
        assert!(v.forget(live.pack()));
        assert!(!v.forget(live.pack()));
        assert!(v.is_empty());
    }

    #[test]
    fn clearing_makes_everything_look_new() {
        // The device-loss behaviour: after the device is recreated, no cached realization can be trusted.
        let mut registry = ResourceRegistry::new();
        let id = registry.register(ResourceKind::Image);
        registry.set_state(id, ResourceState::Decoded).unwrap();
        let mut v = ResourceVersions::new();
        v.sync(&registry);
        assert!(v.sync(&registry).is_empty());
        v.clear();
        assert_eq!(v.sync(&registry), vec![id.pack()]);
        assert_eq!(v.changes(), 2);
    }
}
