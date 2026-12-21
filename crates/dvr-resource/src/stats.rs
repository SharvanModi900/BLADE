//! Diagnostics: one read-only snapshot of everything the engine knows about itself.
//!
//! A frame loop cannot debug what it cannot see, and the failure modes of a resource engine are precisely the
//! ones that look fine on screen: retention that never frees, deduplication that quietly stopped matching,
//! budgets that no eviction can satisfy, stale handles being retried every frame. Every number here is a count of
//! something that already happened, aggregated from the components that recorded it — nothing is measured on
//! demand, and nothing is estimated after the fact.
//!
//! Two rules shape the type:
//! * **Read-only by construction.** [`ResourceStats::snapshot`] takes `&` references to every component, so a
//!   diagnostics call provably cannot change lifecycle state, ordering, or accounting. An application may call it
//!   every frame.
//! * **Estimated values are labelled as estimates.** [`ResourceStats::estimated_gpu_bytes`] is derived from
//!   resource descriptors and formats (see [`crate::validate::DecodedImage::gpu_bytes`]), which is what wgpu
//!   makes available without a device-level memory counter. It is *not* a measurement of physical VRAM and is
//!   named accordingly rather than being reported as `gpu_bytes`.

use crate::asset::CpuAssetStore;
use crate::cache::Evictor;
use crate::dedup::DedupIndex;
use crate::registry::{ResourceRegistry, StateCounts};

/// What the device side contributes to the report.
///
/// `dvr-resource` cannot see a `wgpu` device, so the renderer passes this in. The default (all zero) is what the
/// host's own [`crate::host`] diagnostics use, and a zero here means "not reported by the renderer", never "no GPU
/// work exists".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceStats {
    /// Live device objects (textures, buffers, atlas pages) the renderer is holding.
    pub gpu_resources: usize,
    /// Uploads queued but not yet submitted.
    pub pending_uploads: usize,
    /// Uploads completed since startup.
    pub uploads: u64,
    /// Device objects released since startup, by eviction or device loss.
    pub releases: u64,
}

/// Engine-level events the host records because no single component would see them.
///
/// Each counter answers a question a user would otherwise report as a symptom:
/// * [`HostCounters::deferred_decodes`] — "why is loading slow when the file is cached?"
/// * [`HostCounters::dropped_completions`] — "did a cancelled load come back?"
/// * [`HostCounters::retention_refusals`] — "why did this asset never appear?" (budget, not decode failure)
/// * [`HostCounters::orphaned_followers`] — "why did a shared asset disappear?" (the canonical was removed)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostCounters {
    /// Loads handed to the worker pool.
    pub loads_submitted: u64,
    /// Completions applied to a still-live resource.
    pub loads_applied: u64,
    /// Loads that failed (corrupt asset, oversize, missing file).
    pub loads_failed: u64,
    /// Requests answered by an in-flight or already-retained identical source, so no decode was scheduled.
    pub deferred_decodes: u64,
    /// Requests answered from content already in the store.
    pub retention_hits: u64,
    /// Completions discarded because the resource was released or cancelled meanwhile.
    pub dropped_completions: u64,
    /// Decoded assets that the CPU budget refused.
    pub retention_refusals: u64,
    /// Records the host itself found stale, with no registry or store lookup that counted the same event: the
    /// sharing hints and origin records left behind by a handle that has been recycled.
    pub stale_requests: u64,
    /// Content replacements.
    pub updates: u64,
    /// Evictions applied.
    pub evictions: u64,
    /// CPU bytes those evictions actually took out of the asset store. The evictor's own totals
    /// ([`ResourceStats::proposed_cpu_bytes`]) count what its plans *named*; these count what left.
    pub evicted_cpu_bytes: u64,
    /// Device bytes those evictions queued for the renderer to destroy.
    pub evicted_gpu_bytes: u64,
    /// Device releases the evictor queued for the renderer.
    pub gpu_releases_queued: u64,
    /// Device charges handed from a released resource to a group mate that still draws the same object. Non-zero
    /// means a shared texture outlived the resource that created it, which is exactly what the accounting has to
    /// follow.
    pub device_charges_moved: u64,
    /// Assets re-requested from their origin after a drop.
    pub reloads: u64,
    /// Followers left without a retained canonical.
    pub orphaned_followers: u64,
    pub references_taken: u64,
    pub references_released: u64,
}

/// The whole engine, in one immutable value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceStats {
    // ---- Identity and lifecycle ----
    /// Live logical resources.
    pub logical_resources: usize,
    /// Arena high-water mark: live entries plus recycled-and-free slots. The gap is fragmentation.
    pub arena_slots: usize,
    pub unregistered_resources: usize,
    pub loading_resources: usize,
    pub decoded_resources: usize,
    pub upload_pending_resources: usize,
    pub ready_resources: usize,
    pub eviction_pending_resources: usize,
    pub failed_resources: usize,
    /// Live resources nothing refers to — the pool eviction may draw from.
    pub unreferenced_resources: usize,

    // ---- Memory ----
    /// CPU bytes attributed to resources by the registry.
    pub cpu_bytes: u64,
    /// Bytes the asset store is actually holding (allocator capacities), which is what a budget guards.
    pub retained_asset_bytes: u64,
    /// Descriptor-derived device estimate, not a VRAM measurement.
    pub estimated_gpu_bytes: u64,
    pub budget_cpu_bytes: u64,
    pub budget_gpu_bytes: u64,
    pub max_resource_bytes: u64,

    // ---- Work ----
    pub loads_submitted: u64,
    pub loads_applied: u64,
    pub failed_loads: u64,
    pub pending_uploads: usize,
    pub gpu_resource_count: usize,
    pub uploads: u64,
    /// Device objects the renderer has actually destroyed.
    pub gpu_releases: u64,
    /// Device objects the eviction policy has handed to the renderer to destroy, not yet performed. Kept apart
    /// from [`ResourceStats::gpu_releases`] because a proposal and a completion are different facts, and adding
    /// them would count one eviction twice.
    pub gpu_releases_queued: u64,
    /// Device charges the renderer moved to another member of a sharing group instead of freeing the object.
    pub device_charges_moved: u64,

    // ---- Reuse ----
    /// Requests answered without decoding: already-retained content or an identical source in flight.
    pub cache_hits: u64,
    /// Requests that needed a decode.
    pub cache_misses: u64,
    pub deduplication_hits: u64,
    pub deduplication_groups: usize,
    pub deduplication_saved_bytes: u64,
    /// Fingerprint matches that the byte comparison rejected. Any non-zero value is a real collision, and the
    /// assets stayed separate.
    pub hash_collisions: u64,

    // ---- Cache ----
    /// Evictions applied — a plan the host carried out, as opposed to one it was merely shown.
    pub evictions: u64,
    /// CPU bytes those evictions released.
    pub evicted_cpu_bytes: u64,
    /// Device bytes those evictions queued for release.
    pub evicted_gpu_bytes: u64,
    /// Bytes the evictor's plans proposed, applied or not. Planning is repeatable and reads nothing away, so two
    /// `plan()` calls name the same victims twice: these are the numbers to compare against
    /// [`EvictionPlan::freed_cpu`], never against what the store actually gave up.
    pub proposed_cpu_bytes: u64,
    pub proposed_gpu_bytes: u64,
    /// Plans that could not reach their budget because every remaining candidate was guarded.
    pub unmet_budgets: u64,

    // ---- Integrity ----
    /// Stale-handle lookups across the registry, the asset store and the host.
    pub stale_references: u64,
    pub illegal_transitions: u64,
    pub unbalanced_releases: u64,
    pub version_bumps: u64,
    pub dropped_completions: u64,
    pub orphaned_followers: u64,
}

impl ResourceStats {
    /// Aggregate every component's own counters. Takes shared references only: producing a report cannot change
    /// what it reports.
    pub fn snapshot(
        registry: &ResourceRegistry,
        store: &CpuAssetStore,
        dedup: &DedupIndex,
        evictor: &Evictor,
        host: &HostCounters,
        device: DeviceStats,
    ) -> Self {
        let counts: StateCounts = registry.counts();
        let registry_counters = registry.stats();
        let asset_counters = store.stats();
        let dedup_stats = dedup.stats();
        let cache_stats = evictor.stats();
        let budget = evictor.budget();
        ResourceStats {
            logical_resources: registry.len(),
            arena_slots: registry.capacity(),
            unregistered_resources: counts.unregistered,
            loading_resources: counts.loading,
            decoded_resources: counts.decoded,
            upload_pending_resources: counts.upload_pending,
            ready_resources: counts.ready,
            eviction_pending_resources: counts.eviction_pending,
            failed_resources: counts.failed,
            unreferenced_resources: registry.unreferenced(),

            cpu_bytes: registry.cpu_bytes(),
            retained_asset_bytes: store.used_bytes(),
            estimated_gpu_bytes: registry.gpu_bytes(),
            budget_cpu_bytes: budget.max_cpu_bytes,
            budget_gpu_bytes: budget.max_gpu_bytes,
            max_resource_bytes: budget.max_resource_bytes,

            loads_submitted: host.loads_submitted,
            loads_applied: host.loads_applied,
            failed_loads: host.loads_failed,
            pending_uploads: device.pending_uploads,
            gpu_resource_count: device.gpu_resources,
            uploads: device.uploads,
            gpu_releases: device.releases,
            gpu_releases_queued: host.gpu_releases_queued,
            device_charges_moved: host.device_charges_moved,

            cache_hits: host.retention_hits + host.deferred_decodes,
            cache_misses: host.loads_submitted,
            deduplication_hits: dedup_stats.counters.hits,
            deduplication_groups: dedup_stats.groups,
            deduplication_saved_bytes: dedup_stats.saved_bytes,
            hash_collisions: dedup_stats.counters.collisions,

            evictions: host.evictions,
            evicted_cpu_bytes: host.evicted_cpu_bytes,
            evicted_gpu_bytes: host.evicted_gpu_bytes,
            proposed_cpu_bytes: cache_stats.bytes_freed_cpu,
            proposed_gpu_bytes: cache_stats.bytes_freed_gpu,
            unmet_budgets: cache_stats.unmet_plans,

            stale_references: registry_counters.stale_lookups
                + asset_counters.stale_lookups
                + host.stale_requests,
            illegal_transitions: registry_counters.illegal_transitions,
            unbalanced_releases: registry_counters.unbalanced_releases,
            version_bumps: registry_counters.version_bumps,
            dropped_completions: host.dropped_completions,
            orphaned_followers: host.orphaned_followers,
        }
    }

    /// Whether the engine has nothing outstanding: no decode, no upload, nothing awaiting eviction.
    pub fn is_quiet(&self) -> bool {
        self.loading_resources == 0
            && self.upload_pending_resources == 0
            && self.eviction_pending_resources == 0
            && self.pending_uploads == 0
    }

    /// Whether every budget is currently satisfied.
    pub fn within_budget(&self) -> bool {
        self.cpu_bytes <= self.budget_cpu_bytes
            && self.retained_asset_bytes <= self.budget_cpu_bytes
            && self.estimated_gpu_bytes <= self.budget_gpu_bytes
    }

    /// One line per group, for a demo overlay or a benchmark footer. Deliberately allocation-light and stable in
    /// ordering, so two runs diff cleanly.
    pub fn summary(&self) -> String {
        let mut out = String::with_capacity(512);
        out.push_str(&format!(
            "resources: {} live / {} slots | unregistered {} loading {} decoded {} uploading {} ready {} evicting {} failed {}\n",
            self.logical_resources,
            self.arena_slots,
            self.unregistered_resources,
            self.loading_resources,
            self.decoded_resources,
            self.upload_pending_resources,
            self.ready_resources,
            self.eviction_pending_resources,
            self.failed_resources
        ));
        out.push_str(&format!(
            "memory: cpu {} retained {} estimated gpu {} (budgets {} / {}, max resource {})\n",
            self.cpu_bytes,
            self.retained_asset_bytes,
            self.estimated_gpu_bytes,
            self.budget_cpu_bytes,
            self.budget_gpu_bytes,
            self.max_resource_bytes
        ));
        out.push_str(&format!(
            "loads: {} submitted, {} applied, {} failed | reuse: {} hits, {} decodes needed\n",
            self.loads_submitted,
            self.loads_applied,
            self.failed_loads,
            self.cache_hits,
            self.cache_misses
        ));
        out.push_str(&format!(
            "dedup: {} groups, {} hits, {} bytes saved, {} hash collisions\n",
            self.deduplication_groups,
            self.deduplication_hits,
            self.deduplication_saved_bytes,
            self.hash_collisions
        ));
        out.push_str(&format!(
            "cache: {} evictions, {} cpu + {} gpu bytes freed ({} + {} proposed), {} unmet budgets\n",
            self.evictions,
            self.evicted_cpu_bytes,
            self.evicted_gpu_bytes,
            self.proposed_cpu_bytes,
            self.proposed_gpu_bytes,
            self.unmet_budgets
        ));
        out.push_str(&format!(
            "device: {} objects, {} uploads, {} pending, {} released, {} releases queued\n",
            self.gpu_resource_count,
            self.uploads,
            self.pending_uploads,
            self.gpu_releases,
            self.gpu_releases_queued
        ));
        out.push_str(&format!(
            "integrity: {} stale references, {} illegal transitions, {} unbalanced releases, {} dropped completions, {} version bumps, {} orphaned followers",
            self.stale_references,
            self.illegal_transitions,
            self.unbalanced_releases,
            self.dropped_completions,
            self.version_bumps,
            self.orphaned_followers
        ));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asset::AssetBudget;
    use crate::cache::{EvictionCandidate, EvictionPolicy, MemoryBudget};
    use crate::id::ResourceHandle;
    use crate::state::{ResourceKind, ResourceState};
    use crate::validate::DecodedImage;

    fn engine() -> (ResourceRegistry, CpuAssetStore, DedupIndex, Evictor) {
        (
            ResourceRegistry::new(),
            CpuAssetStore::new(AssetBudget::UNBOUNDED),
            DedupIndex::new(),
            Evictor::new(MemoryBudget::default(), EvictionPolicy::LeastRecentlyUsed),
        )
    }

    #[test]
    fn an_empty_engine_reports_zeros() {
        let (r, s, d, e) = engine();
        let stats = ResourceStats::snapshot(
            &r,
            &s,
            &d,
            &e,
            &HostCounters::default(),
            DeviceStats::default(),
        );
        assert_eq!(stats.logical_resources, 0);
        assert_eq!(stats.arena_slots, 0);
        assert!(stats.is_quiet());
        assert!(stats.within_budget());
        assert_eq!(stats.cache_hits, 0);
        assert_eq!(stats.stale_references, 0);
    }

    #[test]
    fn snapshot_adds_the_stale_counts_from_every_component() {
        let (mut r, mut s, d, e) = engine();
        let id = r.register(ResourceKind::Image);
        // Stale in the registry: a handle the registry never minted.
        assert!(r.entry(ResourceHandle::new(77, 9)).is_err());
        // Stale in the store: a different generation of a retained slot.
        s.insert_image(id, DecodedImage::new(2, 2, vec![1; 16]).unwrap(), None, 4)
            .unwrap();
        r.set_cpu_bytes(id, 16).unwrap();
        assert!(s.get(ResourceHandle::new(id.slot(), 42)).is_none());
        let host = HostCounters {
            stale_requests: 3,
            ..HostCounters::default()
        };
        let stats = ResourceStats::snapshot(&r, &s, &d, &e, &host, DeviceStats::default());
        assert_eq!(
            stats.stale_references, 5,
            "1 registry + 1 asset store + 3 host"
        );
        assert_eq!(stats.cpu_bytes, 16);
        assert_eq!(stats.retained_asset_bytes, 16);
    }

    #[test]
    fn snapshot_never_mutates_what_it_reads() {
        let (mut r, mut s, mut d, mut e) = engine();
        let a = r.register(ResourceKind::Image);
        let b = r.register(ResourceKind::Image);
        for id in [a, b] {
            r.set_state(id, ResourceState::Decoded).unwrap();
            s.insert_image(id, DecodedImage::new(2, 2, vec![7; 16]).unwrap(), None, 4)
                .unwrap();
            r.set_cpu_bytes(id, 16).unwrap();
            d.register(id, &s);
        }
        let host = HostCounters::default();
        let first = ResourceStats::snapshot(&r, &s, &d, &e, &host, DeviceStats::default());
        let second = ResourceStats::snapshot(&r, &s, &d, &e, &host, DeviceStats::default());
        assert_eq!(first, second, "two identical reports, taken back to back");
        assert_eq!(first.deduplication_groups, 1);
        assert_eq!(first.deduplication_saved_bytes, 16);
        assert_eq!(first.evictions, 0);
        // And the plan machinery still needs an explicit call to do anything.
        assert!(e.plan(&r, &s).is_empty());
        assert_eq!(
            ResourceStats::snapshot(&r, &s, &d, &e, &host, DeviceStats::default())
                .evicted_cpu_bytes,
            0
        );
    }

    #[test]
    fn device_and_cache_numbers_arrive_from_outside() {
        let (r, s, d, mut e) = engine();
        // One eviction plan that frees both tiers, so the cache and device columns have real numbers to show.
        e.set_budget(MemoryBudget {
            max_cpu_bytes: 0,
            max_gpu_bytes: 0,
            max_resource_bytes: u64::MAX,
        });
        e.plan_over(
            &[EvictionCandidate {
                id: ResourceHandle::new(0, 0),
                kind: ResourceKind::Image,
                state: ResourceState::Ready,
                cpu_bytes: 100,
                gpu_bytes: 64,
                last_used: 0,
                references: 0,
                reloadable: true,
            }],
            100,
            64,
            1,
        );
        let device = DeviceStats {
            gpu_resources: 4,
            pending_uploads: 2,
            uploads: 9,
            releases: 1,
        };
        // The applied bytes arrive from the host, which is the only component that knows a plan was carried out.
        let host = HostCounters {
            evictions: 1,
            evicted_cpu_bytes: 100,
            evicted_gpu_bytes: 64,
            ..HostCounters::default()
        };
        let stats = ResourceStats::snapshot(&r, &s, &d, &e, &host, device);
        assert_eq!(stats.gpu_resource_count, 4);
        assert_eq!(stats.pending_uploads, 2);
        assert_eq!(stats.uploads, 9);
        assert_eq!(
            (stats.evicted_cpu_bytes, stats.evicted_gpu_bytes),
            (100, 64),
            "what the host applied",
        );
        assert_eq!(
            (stats.proposed_cpu_bytes, stats.proposed_gpu_bytes),
            (100, 64),
            "the evictor's own accounting of what it named",
        );
        assert_eq!(
            stats.gpu_releases, 1,
            "what the renderer reported destroying"
        );
        assert_eq!(
            stats.gpu_releases_queued, 0,
            "a plan alone queues nothing; the host applies it"
        );
        assert!(!stats.is_quiet(), "the renderer says work is pending");
    }

    #[test]
    fn summary_is_readable_and_stable() {
        let (r, s, d, e) = engine();
        let stats = ResourceStats::snapshot(
            &r,
            &s,
            &d,
            &e,
            &HostCounters::default(),
            DeviceStats::default(),
        );
        let text = stats.summary();
        for label in [
            "resources:",
            "memory:",
            "loads:",
            "dedup:",
            "cache:",
            "device:",
            "integrity:",
        ] {
            assert!(text.contains(label), "missing {label} in\n{text}");
        }
        assert_eq!(text.lines().count(), 7);
        assert_eq!(stats.summary(), text, "deterministic formatting");
    }

    #[test]
    fn a_report_shows_a_budget_that_cannot_be_met() {
        let (mut r, s, d, mut e) = engine();
        let id = r.register(ResourceKind::Image);
        r.set_state(id, ResourceState::Decoded).unwrap();
        r.set_cpu_bytes(id, 5000).unwrap();
        e.set_budget(MemoryBudget {
            max_cpu_bytes: 0,
            max_gpu_bytes: 0,
            max_resource_bytes: 0,
        });
        let host = HostCounters::default();
        assert!(
            !ResourceStats::snapshot(&r, &s, &d, &e, &host, DeviceStats::default()).within_budget(),
            "5000 bytes against a zero budget"
        );
        // Everything the engine holds is referenced, so no plan can satisfy the budget.
        r.reference(id).unwrap();
        let plan = e.plan(&r, &s);
        assert!(plan.is_empty() && !plan.meets_budget());
        let after = ResourceStats::snapshot(&r, &s, &d, &e, &host, DeviceStats::default());
        assert_eq!(after.unmet_budgets, 1);
        assert_eq!(after.unreferenced_resources, 0);
        assert!(!after.within_budget());
    }
}
