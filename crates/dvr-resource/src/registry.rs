//! The central logical resource registry.
//!
//! One arena, every kind: each registered resource owns a [`Slot`] holding a [`ResourceEntry`] — its identity,
//! kind, lifecycle state, content `version`, CPU and estimated-GPU byte accounting, reference count and
//! last-use clock. This is the *only* place DVR answers "is this resource id live, what is it, what state is
//! it in, who is using it", so nothing else needs a parallel book of the same facts (Milestone 6 forbids a
//! second registry, and a second one is how a resource ends up drawn after it was freed).
//!
//! Three properties are enforced structurally rather than by convention:
//! * **Stale references are detected, never followed.** A lookup compares the handle's generation against the
//!   slot's. A removed resource's slot is recycled with a bumped generation, so an id kept from before removal
//!   resolves to `None` (and is counted in [`ResourceRegistry::stats`]) instead of addressing its replacement.
//! * **Internal storage is never exposed mutably.** Callers get immutable views
//!   ([`ResourceRegistry::entry`], [`ResourceRegistry::iter`]) and narrow setters that keep accounting and the
//!   state machine consistent; there is no `&mut Vec<ResourceEntry>` and no `entries_mut()`.
//! * **Registration is deterministic.** Slots are handed out lowest-free-first and generations only ever
//!   increase, so the same sequence of operations always mints the same handles — which is what makes a
//!   registry reproducible across runs and therefore benchmarkable.
//!
//! The registry owns *metadata only*. Asset bytes belong to [`crate::asset::CpuAssetStore`] and device objects
//! belong to `dvr-render`; they are keyed by the same handle and reconciled by [`crate::host::ResourceHost`],
//! which is why removing an entry here returns it to the caller rather than dropping anything.

use std::collections::BinaryHeap;
use std::fmt;

use crate::error::{ResourceError, ResourceResult};
use crate::fingerprint::ContentFingerprint;
use crate::id::ResourceHandle;
use crate::state::{ResourceKind, ResourceState};

/// Everything the registry knows about one logical resource.
#[derive(Clone, Debug)]
pub struct ResourceEntry {
    /// The generational handle that addresses this entry.
    pub id: ResourceHandle,
    pub kind: ResourceKind,
    pub state: ResourceState,
    /// Bumped whenever the logical content changes, so a consumer (the Milestone-5 cache fingerprint, the GPU
    /// store) can tell a replaced asset from an untouched one without re-reading bytes.
    pub version: u64,
    /// Retained CPU bytes attributed to this resource (decoded pixels, font source). Exact, not estimated: it
    /// is the allocation the CPU store holds.
    pub cpu_bytes: u64,
    /// Estimated device bytes (texture extent x format block size, plus the bind group's share). An estimate,
    /// reported as one — see [`crate::stats`].
    pub gpu_bytes: u64,
    /// How many consumers hold this resource. Eviction and removal consult it.
    pub reference_count: u32,
    /// Value of [`ResourceRegistry::clock`] at the resource's last use — the LRU key.
    pub last_used: u64,
    /// Content fingerprint once the asset is decoded, used for deduplication and cheap equality.
    pub content: Option<ContentFingerprint>,
}

/// One arena cell.
#[derive(Debug)]
enum Slot {
    Occupied(ResourceEntry),
    /// Freed at generation `generation`; the next registration here mints `generation + 1`, so every handle to
    /// the previous occupant becomes stale by construction.
    Vacant {
        generation: u32,
    },
}

/// Per-state live counts, the raw material of [`crate::stats::ResourceStats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StateCounts {
    pub unregistered: usize,
    pub loading: usize,
    pub decoded: usize,
    pub upload_pending: usize,
    pub ready: usize,
    pub eviction_pending: usize,
    pub failed: usize,
}

/// Cumulative registry counters — the difference between claiming lifecycle work happened and showing it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegistryCounters {
    pub registrations: u64,
    pub removals: u64,
    pub version_bumps: u64,
    pub references: u64,
    pub releases: u64,
    /// Lookups that named a freed or recycled slot. Non-zero is a caller bug worth surfacing, not an error.
    pub stale_lookups: u64,
    /// State changes refused by the transition table.
    pub illegal_transitions: u64,
    /// References released below zero (refused, counted, never silently wrapped).
    pub unbalanced_releases: u64,
}

/// The arena of logical resources.
#[derive(Debug)]
pub struct ResourceRegistry {
    slots: Vec<Slot>,
    /// Lowest-free-first, so handle minting is deterministic and slot reuse compacts the arena.
    free: BinaryHeap<std::cmp::Reverse<u32>>,
    clock: u64,
    live: usize,
    cpu_bytes: u64,
    gpu_bytes: u64,
    counters: RegistryCounters,
    /// Lookups on the immutable path that named a freed or recycled slot. A `Cell` so a `&self` lookup can
    /// still count them; merged into [`ResourceRegistry::stats`].
    stale_reads: std::cell::Cell<u64>,
}

impl Default for ResourceRegistry {
    fn default() -> Self {
        ResourceRegistry::new()
    }
}

impl ResourceRegistry {
    /// An empty registry. Nothing is read, decoded or allocated by construction.
    pub fn new() -> Self {
        ResourceRegistry {
            slots: Vec::new(),
            free: BinaryHeap::new(),
            clock: 0,
            live: 0,
            cpu_bytes: 0,
            gpu_bytes: 0,
            counters: RegistryCounters::default(),
            stale_reads: std::cell::Cell::new(0),
        }
    }

    // ---- Identity ----

    /// Mint a fresh entry of `kind` in [`ResourceState::Unregistered`].
    ///
    /// Takes the lowest free slot if one exists (bumping that slot's generation) or extends the arena, so the
    /// same call sequence always yields the same handles.
    pub fn register(&mut self, kind: ResourceKind) -> ResourceHandle {
        self.counters.registrations += 1;
        let id = if let Some(std::cmp::Reverse(slot)) = self.free.pop() {
            let generation = match self.slots[slot as usize] {
                Slot::Vacant { generation } => generation,
                Slot::Occupied(_) => unreachable!("free list named a live slot"),
            };
            ResourceHandle::new(slot, generation)
        } else {
            let slot = self.slots.len() as u32;
            self.slots.push(Slot::Vacant { generation: 0 });
            ResourceHandle::new(slot, 0)
        };
        self.slots[id.slot() as usize] = Slot::Occupied(ResourceEntry {
            id,
            kind,
            state: ResourceState::Unregistered,
            version: 1,
            cpu_bytes: 0,
            gpu_bytes: 0,
            reference_count: 0,
            last_used: self.clock,
            content: None,
        });
        self.live += 1;
        id
    }

    /// Remove a resource and return its entry so the caller can release what it owns (CPU bytes, a GPU
    /// realization). The slot's generation is bumped, so every outstanding handle to it is now stale.
    ///
    /// References are *not* a precondition: removal is the application's explicit decision. Any references the
    /// entry still had are reported through the returned entry's `reference_count` so a caller can see it cut
    /// use-count instead of reaching zero; the eviction policy, by contrast, refuses to touch a referenced
    /// resource at all ([`crate::cache`]).
    pub fn remove(&mut self, id: ResourceHandle) -> ResourceResult<ResourceEntry> {
        let idx = id.slot() as usize;
        // Decide staleness first, so the arena is only touched for a handle that still means this entry.
        if !matches!(self.slots.get(idx), Some(Slot::Occupied(e)) if e.id == id) {
            self.counters.stale_lookups += 1;
            return Err(ResourceError::Stale(id));
        }
        let mut entry = match std::mem::replace(
            &mut self.slots[idx],
            Slot::Vacant {
                generation: id.generation().wrapping_add(1),
            },
        ) {
            Slot::Occupied(e) => e,
            Slot::Vacant { .. } => unreachable!("liveness checked above"),
        };
        self.cpu_bytes = self.cpu_bytes.saturating_sub(entry.cpu_bytes);
        self.gpu_bytes = self.gpu_bytes.saturating_sub(entry.gpu_bytes);
        self.live -= 1;
        self.counters.removals += 1;
        // A resource that goes away is released first: `Released` is the state its entry reports, and the
        // generation bump is what makes that visible to any later lookup.
        entry.state = ResourceState::Released;
        self.free.push(std::cmp::Reverse(entry.id.slot()));
        Ok(entry)
    }

    /// Whether `id` addresses a live entry (right slot, right generation).
    pub fn is_live(&self, id: ResourceHandle) -> bool {
        matches!(
            self.slots.get(id.slot() as usize),
            Some(Slot::Occupied(e)) if e.id == id
        )
    }

    /// Immutable view of a live entry, or [`ResourceError::Stale`].
    pub fn entry(&self, id: ResourceHandle) -> ResourceResult<&ResourceEntry> {
        match self.slots.get(id.slot() as usize) {
            Some(Slot::Occupied(e)) if e.id == id => Ok(e),
            Some(Slot::Occupied(_)) | Some(Slot::Vacant { .. }) | None => {
                self.stale_reads.set(self.stale_reads.get() + 1);
                Err(ResourceError::Stale(id))
            }
        }
    }

    /// View of an entry that must also be of `kind`, so a handle of the wrong type is refused explicitly
    /// instead of resolving to an unrelated asset.
    pub fn entry_of_kind(
        &self,
        id: ResourceHandle,
        kind: ResourceKind,
    ) -> ResourceResult<&ResourceEntry> {
        let e = self.entry(id)?;
        if e.kind != kind {
            return Err(ResourceError::KindMismatch {
                id,
                wanted: kind,
                actual: e.kind,
            });
        }
        Ok(e)
    }

    pub fn state(&self, id: ResourceHandle) -> Option<ResourceState> {
        self.entry(id).ok().map(|e| e.state)
    }

    pub fn version(&self, id: ResourceHandle) -> Option<u64> {
        self.entry(id).ok().map(|e| e.version)
    }

    pub fn kind(&self, id: ResourceHandle) -> Option<ResourceKind> {
        self.entry(id).ok().map(|e| e.kind)
    }

    /// The packed scene-side `ResourceId` (`u64`), so a caller never has to remember the packing rule.
    pub fn scene_id(&self, id: ResourceHandle) -> Option<u64> {
        self.entry(id).ok().map(|_| id.pack())
    }

    /// Read every live entry, in slot order (deterministic).
    pub fn iter(&self) -> impl Iterator<Item = &ResourceEntry> + '_ {
        self.slots.iter().filter_map(|s| match s {
            Slot::Occupied(e) => Some(e),
            Slot::Vacant { .. } => None,
        })
    }

    /// Live handles in `state`, ordered least-recently-used first — the order an eviction policy wants.
    /// Ties break on slot so the candidate list is reproducible for one arena state.
    pub fn handles_in(&self, state: ResourceState) -> Vec<ResourceHandle> {
        let mut keyed: Vec<(u64, u32, ResourceHandle)> = self
            .iter()
            .filter(|e| e.state == state)
            .map(|e| (e.last_used, e.id.slot(), e.id))
            .collect();
        keyed.sort_unstable();
        keyed.into_iter().map(|(_, _, id)| id).collect()
    }

    // ---- Lifecycle ----

    /// Move a resource to `to`, rejecting anything the transition table does not allow.
    pub fn set_state(&mut self, id: ResourceHandle, to: ResourceState) -> ResourceResult<()> {
        let from = match self.slots.get(id.slot() as usize) {
            Some(Slot::Occupied(e)) if e.id == id => e.state,
            _ => {
                self.counters.stale_lookups += 1;
                return Err(ResourceError::Stale(id));
            }
        };
        if !from.can_transition(to) {
            self.counters.illegal_transitions += 1;
            return Err(ResourceError::IllegalTransition { id, from, to });
        }
        self.entry_mut(id)?.state = to;
        Ok(())
    }

    /// Move to `to` only if the resource is currently in one of `from`; returns whether it applied.
    ///
    /// Asynchronous completions use this: a worker's result may arrive after the application cancelled,
    /// evicted or replaced the resource, and the correct response is to drop the result, not to drag the
    /// resource back into `Decoded` from `Released`.
    pub fn try_set_state(
        &mut self,
        id: ResourceHandle,
        from: &[ResourceState],
        to: ResourceState,
    ) -> ResourceResult<bool> {
        let Some(current) = self.state(id) else {
            return Err(ResourceError::Stale(id));
        };
        if !from.contains(&current) {
            return Ok(false);
        }
        self.set_state(id, to)?;
        Ok(true)
    }

    /// Record that the logical content changed: returns the new [`ResourceEntry::version`].
    ///
    /// Callers bump a version *instead of* minting a new handle when an application replaces an asset in place
    /// (a re-rendered icon, a hot-swapped font). Version, not handle, is what the GPU store compares before it
    /// decides an existing texture may be reused, and what `dvr-render` folds into change detection so the
    /// pixels that showed the old content are damaged.
    pub fn bump_version(&mut self, id: ResourceHandle) -> ResourceResult<u64> {
        let version = {
            let e = self.entry_mut(id)?;
            e.version += 1;
            e.version
        };
        self.counters.version_bumps += 1;
        Ok(version)
    }

    /// Attach the content fingerprint of the resource's decoded bytes.
    pub fn set_content(
        &mut self,
        id: ResourceHandle,
        fp: ContentFingerprint,
    ) -> ResourceResult<()> {
        self.entry_mut(id)?.content = Some(fp);
        Ok(())
    }

    // ---- References ----

    /// Take a reference (a scene node began using the resource, a component pinned it). Returns the new count.
    pub fn reference(&mut self, id: ResourceHandle) -> ResourceResult<u32> {
        let count = {
            let e = self.entry_mut(id)?;
            e.reference_count = e.reference_count.saturating_add(1);
            e.reference_count
        };
        self.counters.references += 1;
        Ok(count)
    }

    /// Drop a reference. Refuses to go below zero rather than wrapping into a phantom huge count.
    pub fn release(&mut self, id: ResourceHandle) -> ResourceResult<u32> {
        // Peek before mutating so a refused release leaves the entry exactly as it found it.
        let underflow = match self.slots.get(id.slot() as usize) {
            Some(Slot::Occupied(e)) if e.id == id => e.reference_count == 0,
            _ => {
                self.counters.stale_lookups += 1;
                return Err(ResourceError::Stale(id));
            }
        };
        if underflow {
            self.counters.unbalanced_releases += 1;
            return Err(ResourceError::UnbalancedReference(id));
        }
        let count = {
            let e = self.entry_mut(id)?;
            e.reference_count -= 1;
            e.reference_count
        };
        self.counters.releases += 1;
        Ok(count)
    }

    pub fn references(&self, id: ResourceHandle) -> Option<u32> {
        self.entry(id).ok().map(|e| e.reference_count)
    }

    /// How many live resources have no consumer at all — the pool eviction may draw from.
    pub fn unreferenced(&self) -> usize {
        self.iter().filter(|e| e.reference_count == 0).count()
    }

    // ---- Accounting ----

    /// Set the resource's retained CPU bytes (absolute; the delta moves the registry total).
    pub fn set_cpu_bytes(&mut self, id: ResourceHandle, bytes: u64) -> ResourceResult<()> {
        let previous = self.entry(id)?.cpu_bytes;
        self.entry_mut(id)?.cpu_bytes = bytes;
        self.cpu_bytes = self.cpu_bytes.saturating_sub(previous) + bytes;
        Ok(())
    }

    /// Set the resource's estimated device bytes (absolute).
    pub fn set_gpu_bytes(&mut self, id: ResourceHandle, bytes: u64) -> ResourceResult<()> {
        let previous = self.entry(id)?.gpu_bytes;
        self.entry_mut(id)?.gpu_bytes = bytes;
        self.gpu_bytes = self.gpu_bytes.saturating_sub(previous) + bytes;
        Ok(())
    }

    /// Mark a resource used *now*: the LRU signal, and the reason the clock exists instead of a timestamp
    /// (a frame-relative order is all an eviction policy needs, and it is reproducible in a test).
    pub fn touch(&mut self, id: ResourceHandle) -> ResourceResult<()> {
        let now = self.clock;
        self.entry_mut(id)?.last_used = now;
        Ok(())
    }

    /// Advance the use clock (once per frame).
    pub fn tick(&mut self) {
        self.clock += 1;
    }

    pub fn clock(&self) -> u64 {
        self.clock
    }
    pub fn cpu_bytes(&self) -> u64 {
        self.cpu_bytes
    }
    pub fn gpu_bytes(&self) -> u64 {
        self.gpu_bytes
    }
    /// Live entries.
    pub fn len(&self) -> usize {
        self.live
    }
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }
    /// Arena high-water mark: `len()` live entries plus recycled-and-freed slots. Fragmentation is visible as
    /// the gap between the two, which matters because a handle's slot index is what `dvr-render`'s dense
    /// per-node slot table (see `crate::slots` in the renderer) would key off.
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }
    pub fn stats(&self) -> RegistryCounters {
        let mut c = self.counters;
        // Read-path staleness is counted in interior-mutable storage (a `&self` lookup cannot reach the
        // `Copy` counter block), so merge it here — every reported stale lookup, mutable or not.
        c.stale_lookups += self.stale_reads.get();
        c
    }
    pub fn counts(&self) -> StateCounts {
        let mut c = StateCounts::default();
        for e in self.iter() {
            match e.state {
                ResourceState::Unregistered => c.unregistered += 1,
                ResourceState::Loading => c.loading += 1,
                ResourceState::Decoded => c.decoded += 1,
                ResourceState::UploadPending => c.upload_pending += 1,
                ResourceState::Ready => c.ready += 1,
                ResourceState::EvictionPending => c.eviction_pending += 1,
                ResourceState::Failed => c.failed += 1,
                ResourceState::Released => {}
            }
        }
        c
    }

    fn entry_mut(&mut self, id: ResourceHandle) -> ResourceResult<&mut ResourceEntry> {
        match self.slots.get_mut(id.slot() as usize) {
            Some(Slot::Occupied(e)) if e.id == id => Ok(e),
            _ => {
                self.counters.stale_lookups += 1;
                Err(ResourceError::Stale(id))
            }
        }
    }
}

impl fmt::Display for StateCounts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "load {} dec {} up {} ready {} evict {} fail {}",
            self.loading,
            self.decoded,
            self.upload_pending,
            self.ready,
            self.eviction_pending,
            self.failed
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_is_deterministic_and_starts_unregistered() {
        let mut r = ResourceRegistry::new();
        let a = r.register(ResourceKind::Image);
        let b = r.register(ResourceKind::Font);
        assert_eq!((a.slot(), a.generation()), (0, 0));
        assert_eq!((b.slot(), b.generation()), (1, 0));
        assert_eq!(r.state(a), Some(ResourceState::Unregistered));
        assert_eq!(r.entry(a).unwrap().kind, ResourceKind::Image);
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn a_second_registry_mints_the_same_handles() {
        let build = || {
            let mut r = ResourceRegistry::new();
            let a = r.register(ResourceKind::Image);
            let b = r.register(ResourceKind::Image);
            r.remove(a).unwrap();
            let c = r.register(ResourceKind::Image);
            (a, b, c)
        };
        assert_eq!(build(), build());
    }

    #[test]
    fn slot_reuse_increments_the_generation() {
        let mut r = ResourceRegistry::new();
        let a = r.register(ResourceKind::Image);
        r.remove(a).unwrap();
        let b = r.register(ResourceKind::Image);
        assert_eq!(a.slot(), b.slot(), "the freed slot was handed back out");
        assert_eq!(b.generation(), 1);
        assert_ne!(a, b);
        assert_ne!(a.pack(), b.pack(), "and the scene id changed with it");
    }

    #[test]
    fn removal_invalidates_old_handles() {
        let mut r = ResourceRegistry::new();
        let a = r.register(ResourceKind::Image);
        let b = r.register(ResourceKind::Image);
        let removed = r.remove(a).unwrap();
        assert_eq!(removed.state, ResourceState::Released);
        assert!(!r.is_live(a));
        assert!(r.is_live(b));
        assert!(matches!(r.entry(a), Err(ResourceError::Stale(_))));
        // The neighbour is untouched, so a stale id can only ever mean the resource it named.
        assert!(r.entry(b).is_ok());
        assert_eq!(r.stats().removals, 1);
    }

    #[test]
    fn removing_twice_and_removing_never_minted_are_both_stale() {
        let mut r = ResourceRegistry::new();
        let a = r.register(ResourceKind::Image);
        assert!(r.remove(a).is_ok());
        assert!(matches!(
            r.remove(a),
            Err(ResourceError::Stale(id)) if id == a
        ));
        assert!(matches!(
            r.entry(ResourceHandle::new(99, 0)),
            Err(ResourceError::Stale(_))
        ));
    }

    #[test]
    fn lowest_free_slot_is_reused_first() {
        let mut r = ResourceRegistry::new();
        let ids: Vec<_> = (0..4).map(|_| r.register(ResourceKind::Image)).collect();
        r.remove(ids[0]).unwrap();
        r.remove(ids[2]).unwrap();
        assert_eq!(r.register(ResourceKind::Image).slot(), 0);
        assert_eq!(r.register(ResourceKind::Image).slot(), 2);
        assert_eq!(
            r.register(ResourceKind::Image).slot(),
            4,
            "then the arena grows"
        );
    }

    #[test]
    fn wrong_kind_is_refused_not_misread() {
        let mut r = ResourceRegistry::new();
        let font = r.register(ResourceKind::Font);
        assert!(
            r.entry_of_kind(font, ResourceKind::Image).is_err(),
            "a font is not an image"
        );
        let e = r.entry_of_kind(font, ResourceKind::Font).unwrap();
        assert_eq!(e.kind, ResourceKind::Font);
    }

    #[test]
    fn state_machine_gates_the_lifecycle() {
        let mut r = ResourceRegistry::new();
        let id = r.register(ResourceKind::Image);
        // Skipping the load and the upload is exactly the bug an explicit state machine prevents.
        assert!(matches!(
            r.set_state(id, ResourceState::Ready),
            Err(ResourceError::IllegalTransition { .. })
        ));
        for s in [
            ResourceState::Loading,
            ResourceState::Decoded,
            ResourceState::UploadPending,
            ResourceState::Ready,
        ] {
            r.set_state(id, s).unwrap();
        }
        assert_eq!(r.state(id), Some(ResourceState::Ready));
        assert_eq!(r.stats().illegal_transitions, 1);
        // A refused transition left the entry where it was, so re-running the check is meaningful.
        let other = r.register(ResourceKind::Image);
        assert_eq!(r.state(other), Some(ResourceState::Unregistered));
        assert!(matches!(
            r.set_state(other, ResourceState::UploadPending),
            Err(ResourceError::IllegalTransition { .. })
        ));
        assert_eq!(r.stats().illegal_transitions, 2);
    }

    #[test]
    fn try_set_state_drops_a_late_completion_instead_of_resurrecting() {
        let mut r = ResourceRegistry::new();
        let id = r.register(ResourceKind::Image);
        r.set_state(id, ResourceState::Loading).unwrap();
        // The application removed the resource while its decode was in flight.
        let gone = r.remove(id).unwrap().id;
        let fresh = r.register(ResourceKind::Image);
        assert_eq!(gone.slot(), fresh.slot(), "same slot, new generation");
        let applied = r
            .try_set_state(gone, &[ResourceState::Loading], ResourceState::Decoded)
            .expect_err("the handle is stale, so the result cannot apply");
        assert!(applied.is_stale());
        // And on a live entry whose state moved on, the same call reports "not applied" rather than failing.
        r.set_state(fresh, ResourceState::Loading).unwrap();
        r.set_state(fresh, ResourceState::Decoded).unwrap();
        assert!(
            !r.try_set_state(fresh, &[ResourceState::Loading], ResourceState::Decoded)
                .unwrap()
        );
    }

    #[test]
    fn versions_increase_only_when_content_changes() {
        let mut r = ResourceRegistry::new();
        let a = r.register(ResourceKind::Image);
        let b = r.register(ResourceKind::Image);
        assert_eq!((r.version(a), r.version(b)), (Some(1), Some(1)));
        assert_eq!(r.bump_version(a).unwrap(), 2);
        assert_eq!(r.bump_version(a).unwrap(), 3);
        assert_eq!(r.version(b), Some(1), "a sibling is unaffected");
        assert_eq!(r.stats().version_bumps, 2);
    }

    #[test]
    fn references_balance_and_refuse_underflow() {
        let mut r = ResourceRegistry::new();
        let id = r.register(ResourceKind::Image);
        assert_eq!(r.reference(id).unwrap(), 1);
        assert_eq!(r.reference(id).unwrap(), 2);
        assert_eq!(r.references(id), Some(2));
        assert_eq!(r.release(id).unwrap(), 1);
        assert_eq!(r.release(id).unwrap(), 0);
        assert!(matches!(
            r.release(id),
            Err(ResourceError::UnbalancedReference(_))
        ));
        assert_eq!(r.stats().unbalanced_releases, 1);
        assert_eq!(
            r.references(id),
            Some(0),
            "the refused release changed nothing"
        );
    }

    #[test]
    fn byte_accounting_tracks_deltas_not_just_totals() {
        let mut r = ResourceRegistry::new();
        let a = r.register(ResourceKind::Image);
        let b = r.register(ResourceKind::Image);
        r.set_cpu_bytes(a, 1000).unwrap();
        r.set_gpu_bytes(a, 4096).unwrap();
        r.set_cpu_bytes(b, 500).unwrap();
        assert_eq!((r.cpu_bytes(), r.gpu_bytes()), (1500, 4096));
        // Replacing content with a differently sized one adjusts rather than adds.
        r.set_cpu_bytes(a, 400).unwrap();
        assert_eq!(r.cpu_bytes(), 900);
        assert_eq!(r.entry(a).unwrap().cpu_bytes, 400);
        // Removal releases the dead entry's contribution.
        r.remove(b).unwrap();
        assert_eq!((r.cpu_bytes(), r.gpu_bytes()), (400, 4096));
    }

    #[test]
    fn accounting_survives_stale_handles() {
        let mut r = ResourceRegistry::new();
        let a = r.register(ResourceKind::Image);
        r.set_cpu_bytes(a, 10).unwrap();
        r.remove(a).unwrap();
        assert!(r.set_cpu_bytes(a, 99).is_err());
        assert_eq!(r.cpu_bytes(), 0);
    }

    #[test]
    fn lru_clock_orders_candidates() {
        let mut r = ResourceRegistry::new();
        let a = r.register(ResourceKind::Image);
        let b = r.register(ResourceKind::Image);
        // Both go through the legal path to `Ready`; the transition table will not let a test shortcut it.
        for id in [a, b] {
            r.set_state(id, ResourceState::Decoded).unwrap();
            r.set_state(id, ResourceState::UploadPending).unwrap();
            r.set_state(id, ResourceState::Ready).unwrap();
        }
        r.tick();
        r.touch(b).unwrap();
        let ready = r.handles_in(ResourceState::Ready);
        assert_eq!(
            ready,
            vec![a, b],
            "`a` was used earlier, so it is evicted first"
        );
        assert_eq!(r.iter().count(), 2);
        // A candidate list exists per state, so the policy can ask for exactly the pool it may reclaim.
        assert!(r.handles_in(ResourceState::Loading).is_empty());
    }

    #[test]
    fn state_counts_and_counters_report_the_arena() {
        let mut r = ResourceRegistry::new();
        let a = r.register(ResourceKind::Image);
        let b = r.register(ResourceKind::Font);
        let c = r.register(ResourceKind::Image);
        r.set_state(a, ResourceState::Loading).unwrap();
        r.set_state(b, ResourceState::Loading).unwrap();
        r.set_state(b, ResourceState::Decoded).unwrap();
        let counts = r.counts();
        assert_eq!(
            (counts.unregistered, counts.loading, counts.decoded),
            (1, 1, 1)
        );
        assert_eq!(counts.ready, 0);
        // `c` was never looked up, so no staleness yet; a bad handle records one.
        assert_eq!(r.stats().stale_lookups, 0);
        assert!(r.entry(c).is_ok());
        assert!(r.entry(ResourceHandle::new(c.slot(), 7)).is_err());
        assert!(
            r.stats().stale_lookups >= 1,
            "a wrong generation is a stale lookup"
        );
        assert_eq!(r.capacity(), 3);
        assert_eq!(r.len(), 3);
    }

    #[test]
    fn scene_ids_are_the_packed_handle() {
        let mut r = ResourceRegistry::new();
        let a = r.register(ResourceKind::Image);
        assert_eq!(r.scene_id(a), Some(a.pack()));
        assert_eq!(ResourceHandle::unpack(a.pack()), a);
        assert_eq!(r.scene_id(ResourceHandle::new(50, 0)), None);
    }
}
