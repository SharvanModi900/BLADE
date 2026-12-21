//! Bounded caches and eviction **policy**, kept apart from resource identity.
//!
//! The registry decides *what a resource is*; the asset store decides *what bytes are retained*; this module
//! decides only *what should be dropped next*. It owns nothing and destroys nothing: it reads, it ranks, and it
//! returns an [`EvictionPlan`] that the host ([`crate::host`]) applies. That separation is what makes eviction
//! safe to reason about — a policy bug can propose a bad victim list, and the worst case is that the host
//! declines it — and it is what lets the whole suite be tested without a device, a frame, or a clock.
//!
//! ## The guards, in order of precedence
//!
//! A candidate is only a victim if it passes every guard. Each guard exists against a specific failure that
//! would be visible to a user, and each is *counted* when it fires, so "the cache is not reclaiming" is a
//! diagnosable statement rather than a mystery:
//!
//! * [`Blocked::Referenced`] — a resource with live references is in use by something (a scene node, a render
//!   pass, a widget). Evicting it would break that owner. Reference counts, not cache cleverness, are the
//!   authority on lifetime: an unreferenced resource is what the cache is *for*.
//! * [`Blocked::InFlight`] — `Loading`/`UploadPending` means a worker or the upload queue is about to write the
//!   resource's state. Destroying it underneath that operation is the use-after-free class this milestone must
//!   not have, so in-flight work is left to finish (or be cancelled by the host) first.
//! * [`Blocked::SoleCopy`] — the CPU asset is the *only* representation and cannot be re-read from its origin.
//!   Dropping it would leave a resource that exists logically but can never be drawn again. A reloadable asset
//!   has no such problem: an eviction costs a file read and a decode, which is exactly the trade the budget
//!   exists to make.
//! * GPU releases additionally require [`EvictionCandidate::gpu_releasable`]: the device copy may only go if the
//!   bytes can come back, i.e. a CPU asset is retained or the origin is known.
//!
//! ## Policies
//!
//! [`EvictionPolicy::LeastRecentlyUsed`] is the default: recency is the only signal the registry genuinely
//! tracks, and it is the policy whose mistakes are cheapest to tolerate. [`EvictionPolicy::SizeAware`] reaches a
//! target with the fewest victims (useful when eviction *costs* something, e.g. a device release), and
//! [`EvictionPolicy::CostAware`] weights size by age, which favours a large, long-idle asset over a small
//! recently-used one. All three are ranked through one [`EvictionCandidate::priority`] function, so they are
//! comparable in the benchmark (`examples/resource_bench`) instead of being three unrelated code paths whose
//! quality nobody can state.
//!
//! Ordering is total and deterministic: priority, then `last_used`, then slot. Two runs over the same state
//! produce the same plan, which is what makes a policy regression show up as a test failure rather than as an
//! occasional frame hitch.
//!
//! ## Accounting honesty
//!
//! A plan reports `remaining_cpu`/`remaining_gpu`: the deficit it could *not* cover, because every remaining
//! candidate was guarded. A budget that cannot be met is reported, not silently exceeded — which is also the
//! signal the host uses to decide whether to refuse new registrations. GPU figures are descriptor-derived
//! estimates (see [`crate::validate::DecodedImage::gpu_bytes`]), never a claim about physical VRAM.

use crate::asset::CpuAssetStore;
use crate::id::ResourceHandle;
use crate::registry::ResourceRegistry;
use crate::state::{ResourceKind, ResourceState};

/// Configurable memory ceilings for the whole engine.
///
/// Three numbers, because three questions get asked: how much CPU retention, how much device memory, and how
/// large any *single* resource may be. A budget may be lowered at runtime (a window resize, a memory-pressure
/// notification); doing so does not evict anything by itself — the next [`Evictor::plan`] is what turns the new
/// ceiling into victims, so the decision always happens at a point where references are known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryBudget {
    /// Ceiling on retained CPU asset bytes across all resources.
    pub max_cpu_bytes: u64,
    /// Ceiling on estimated device bytes across all resources.
    pub max_gpu_bytes: u64,
    /// Largest total (CPU + GPU) footprint of one resource.
    pub max_resource_bytes: u64,
}

impl Default for MemoryBudget {
    fn default() -> Self {
        // 96 MiB retained on the CPU and 192 MiB estimated on the device, with no single resource over 48 MiB:
        // far above what the existing demos use, low enough that a runaway loop is refused rather than fatal.
        MemoryBudget {
            max_cpu_bytes: 96 * 1024 * 1024,
            max_gpu_bytes: 192 * 1024 * 1024,
            max_resource_bytes: 48 * 1024 * 1024,
        }
    }
}

impl MemoryBudget {
    /// No ceilings. For tests that need a deterministic, eviction-free baseline; never for a frame loop.
    pub const UNBOUNDED: MemoryBudget = MemoryBudget {
        max_cpu_bytes: u64::MAX,
        max_gpu_bytes: u64::MAX,
        max_resource_bytes: u64::MAX,
    };

    /// Bytes over the CPU ceiling, saturated so an unbounded budget always answers zero.
    pub fn cpu_deficit(self, used: u64) -> u64 {
        used.saturating_sub(self.max_cpu_bytes)
    }

    /// Bytes over the GPU ceiling.
    pub fn gpu_deficit(self, used: u64) -> u64 {
        used.saturating_sub(self.max_gpu_bytes)
    }

    /// Whether either side is already over its ceiling.
    pub fn is_exceeded(self, cpu_used: u64, gpu_used: u64) -> bool {
        self.cpu_deficit(cpu_used) > 0 || self.gpu_deficit(gpu_used) > 0
    }

    /// Whether one resource alone is larger than any resource may be.
    pub fn is_oversized(self, total: u64) -> bool {
        total > self.max_resource_bytes
    }
}

/// Why a candidate was not proposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// Something still holds a reference to it.
    Referenced { count: u32 },
    /// A worker or the upload queue is mid-operation on it.
    InFlight { state: ResourceState },
    /// Its CPU asset is the only copy and cannot be reloaded.
    SoleCopy,
    /// It holds no bytes, so evicting it would free nothing.
    Empty,
}

/// How victims are chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EvictionPolicy {
    /// Oldest `last_used` first: the signal the registry actually maintains.
    #[default]
    LeastRecentlyUsed,
    /// Largest first: meet the target with the fewest victims.
    SizeAware,
    /// Size weighted by age: reclaim what is big *and* idle.
    CostAware,
}

impl EvictionPolicy {
    pub const fn name(self) -> &'static str {
        match self {
            EvictionPolicy::LeastRecentlyUsed => "lru",
            EvictionPolicy::SizeAware => "size",
            EvictionPolicy::CostAware => "cost",
        }
    }
}

/// One resource as the policy sees it: bytes, recency, references, and whether the bytes can be got back.
///
/// This is deliberately a *value* type, not a borrow of the registry: the ranking code is then testable in
/// isolation, the host can build candidates from any source it likes, and the policy can never reach back into
/// identity and mutate it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvictionCandidate {
    pub id: ResourceHandle,
    pub kind: ResourceKind,
    pub state: ResourceState,
    /// Retained CPU bytes.
    pub cpu_bytes: u64,
    /// Estimated device bytes.
    pub gpu_bytes: u64,
    /// The registry's last-use stamp, for recency ranking.
    pub last_used: u64,
    /// Live references. Non-zero means untouchable.
    pub references: u32,
    /// Whether the CPU asset could be reconstructed from a recorded origin.
    pub reloadable: bool,
}

impl EvictionCandidate {
    /// What dropping this resource would reclaim.
    pub fn total_bytes(&self) -> u64 {
        self.cpu_bytes.saturating_add(self.gpu_bytes)
    }

    /// Whether the device realization may be released: the content must survive it, either as a retained CPU
    /// asset or as bytes that can be re-read and re-decoded.
    pub fn gpu_releasable(&self) -> bool {
        self.cpu_bytes > 0 || self.reloadable
    }

    /// The first guard that applies, if any.
    pub fn blocked(&self) -> Option<Blocked> {
        if self.references > 0 {
            return Some(Blocked::Referenced {
                count: self.references,
            });
        }
        if self.state.is_in_flight() {
            return Some(Blocked::InFlight { state: self.state });
        }
        // A drawable resource with device bytes can lose its CPU copy; a non-drawable one cannot lose both.
        let keeps_content = self.reloadable || self.state.is_drawable() || self.gpu_bytes > 0;
        if self.cpu_bytes > 0 && !keeps_content {
            return Some(Blocked::SoleCopy);
        }
        if self.total_bytes() == 0 {
            return Some(Blocked::Empty);
        }
        None
    }

    pub fn is_eligible(&self) -> bool {
        self.blocked().is_none()
    }

    /// Higher is evicted first. Saturating arithmetic: an overflow here would silently reorder victims.
    pub fn priority(&self, policy: EvictionPolicy, now: u64) -> u64 {
        let age = now.saturating_sub(self.last_used);
        match policy {
            // `+ 1` so a candidate touched "now" still ranks above nothing at all: age 0 means "just used",
            // and the tie-break on `last_used` then keeps the ordering total.
            EvictionPolicy::LeastRecentlyUsed => age.saturating_add(1),
            EvictionPolicy::SizeAware => self.total_bytes(),
            // Big and idle beats big-or-idle: the value of a reclaim is what it frees, and waiting longer to do
            // it costs nothing. Pure size ranking ignores recency (it can evict a large asset one frame before
            // it is shown); pure age ranking ignores cost (it can evict five small ones to free what one would
            // have covered).
            EvictionPolicy::CostAware => self.total_bytes().saturating_mul(age.saturating_add(1)),
        }
    }
}

/// Why one resource was proposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvictReason {
    /// CPU retention was over budget.
    CpuBudget,
    /// Device estimates were over budget.
    GpuBudget,
    /// The resource alone exceeded the per-resource ceiling.
    ResourceSize,
    /// The host asked for this resource specifically (explicit invalidation).
    Targeted,
}

/// One proposed eviction, with exactly what would be released.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Eviction {
    pub id: ResourceHandle,
    /// CPU asset bytes to drop.
    pub cpu_bytes: u64,
    /// Estimated device bytes to release. The device object itself is destroyed by `dvr-render`, never here.
    pub gpu_bytes: u64,
    /// Whether a `wgpu` texture/buffer must be released as part of this eviction.
    pub release_gpu: bool,
    /// Whether the resource can still be drawn afterwards: dropping only the CPU copy of a `Ready` resource
    /// leaves its texture intact, so the frame is unaffected.
    pub keeps_drawing: bool,
    /// Whether a later re-upload is possible from an origin, which decides the cost of being wrong.
    pub reloadable: bool,
    pub reason: EvictReason,
}

impl Eviction {
    pub fn freed(&self) -> u64 {
        self.cpu_bytes.saturating_add(self.gpu_bytes)
    }
}

/// How many candidates each guard removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkipCounts {
    pub referenced: usize,
    pub in_flight: usize,
    pub sole_copy: usize,
    pub empty: usize,
}

impl SkipCounts {
    pub fn total(&self) -> usize {
        self.referenced + self.in_flight + self.sole_copy + self.empty
    }
}

/// The result of one policy run: victims, what they free, and the deficit that could not be met.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EvictionPlan {
    pub victims: Vec<Eviction>,
    pub freed_cpu: u64,
    pub freed_gpu: u64,
    /// CPU bytes still over budget after every proposed victim is applied.
    pub remaining_cpu: u64,
    /// Device bytes still over budget after every proposed victim is applied.
    pub remaining_gpu: u64,
    pub skipped: SkipCounts,
    /// Candidates examined, including the ones that were proposed.
    pub considered: usize,
    pub policy: EvictionPolicy,
}

impl EvictionPlan {
    pub fn is_empty(&self) -> bool {
        self.victims.is_empty()
    }

    pub fn len(&self) -> usize {
        self.victims.len()
    }

    pub fn freed_total(&self) -> u64 {
        self.freed_cpu.saturating_add(self.freed_gpu)
    }

    /// Whether the budget can be met with what is currently evictable.
    pub fn meets_budget(&self) -> bool {
        self.remaining_cpu == 0 && self.remaining_gpu == 0
    }

    pub fn ids(&self) -> Vec<ResourceHandle> {
        self.victims.iter().map(|v| v.id).collect()
    }
}

/// Cumulative eviction accounting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub plans: u64,
    pub targeted_plans: u64,
    pub proposed: u64,
    pub gpu_releases: u64,
    /// CPU bytes the plans named. A proposal, not a release: planning changes nothing, so a caller that asks
    /// twice is charged twice here while the store gives up its bytes once. The applied totals live on the host
    /// ([`crate::HostCounters::evicted_cpu_bytes`]).
    pub bytes_freed_cpu: u64,
    pub bytes_freed_gpu: u64,
    pub skipped_referenced: u64,
    pub skipped_in_flight: u64,
    pub skipped_sole_copy: u64,
    pub skipped_empty: u64,
    /// Plans that could not reach their budget because everything left was guarded.
    pub unmet_plans: u64,
    pub unmet_bytes: u64,
    /// Candidates seen across all plans, so a hit rate can be computed from the report.
    pub considered: u64,
}

impl CacheStats {
    /// Fraction of examined candidates the policy was allowed to propose.
    pub fn eligibility_rate(&self) -> f64 {
        if self.considered == 0 {
            0.0
        } else {
            self.proposed as f64 / self.considered as f64
        }
    }
}

/// The evictor: a budget, a policy, and the statistics of both in action.
#[derive(Clone, Debug)]
pub struct Evictor {
    budget: MemoryBudget,
    policy: EvictionPolicy,
    stats: CacheStats,
}

impl Evictor {
    pub fn new(budget: MemoryBudget, policy: EvictionPolicy) -> Self {
        Evictor {
            budget,
            policy,
            stats: CacheStats::default(),
        }
    }

    /// The default engine: LRU under the standard budget.
    pub fn lru() -> Self {
        Evictor::new(MemoryBudget::default(), EvictionPolicy::LeastRecentlyUsed)
    }

    pub fn budget(&self) -> MemoryBudget {
        self.budget
    }

    pub fn set_budget(&mut self, budget: MemoryBudget) {
        self.budget = budget;
    }

    pub fn policy(&self) -> EvictionPolicy {
        self.policy
    }

    pub fn set_policy(&mut self, policy: EvictionPolicy) {
        self.policy = policy;
    }

    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Whether the registry's current totals exceed the budget, i.e. whether a frame should call
    /// [`Evictor::plan`] at all.
    pub fn needs_eviction(&self, registry: &ResourceRegistry) -> bool {
        self.budget
            .is_exceeded(registry.cpu_bytes(), registry.gpu_bytes())
    }

    /// Read the registry and the asset store into candidates. Pure read; nothing is proposed or changed.
    pub fn gather(registry: &ResourceRegistry, store: &CpuAssetStore) -> Vec<EvictionCandidate> {
        registry
            .iter()
            .map(|e| EvictionCandidate {
                id: e.id,
                kind: e.kind,
                state: e.state,
                cpu_bytes: e.cpu_bytes,
                gpu_bytes: e.gpu_bytes,
                last_used: e.last_used,
                references: e.reference_count,
                // Only an asset the store still holds *and* can re-read counts as recoverable; a resource with
                // no retained asset at all has nothing to lose on the CPU side.
                reloadable: store.get(e.id).is_some_and(|a| a.reloadable()),
            })
            .collect()
    }

    /// Plan against live engine state.
    pub fn plan(&mut self, registry: &ResourceRegistry, store: &CpuAssetStore) -> EvictionPlan {
        let candidates = Self::gather(registry, store);
        self.plan_over(
            &candidates,
            registry.cpu_bytes(),
            registry.gpu_bytes(),
            registry.clock(),
        )
    }

    /// Plan against `candidates`, given the totals currently in use.
    ///
    /// `now` is the registry clock, used for age; passing it explicitly keeps the ranking function free of any
    /// shared state and lets a test pin the clock to whatever it wants.
    pub fn plan_over(
        &mut self,
        candidates: &[EvictionCandidate],
        cpu_used: u64,
        gpu_used: u64,
        now: u64,
    ) -> EvictionPlan {
        self.stats.plans += 1;
        self.rank_and_take(
            candidates,
            self.budget.cpu_deficit(cpu_used),
            self.budget.gpu_deficit(gpu_used),
            now,
            false,
        )
    }

    /// Explicit invalidation: propose the named resources, budget or no budget.
    ///
    /// The guards still apply — an application asking to invalidate a referenced or in-flight resource gets a
    /// refusal in the plan's skip counts, not a broken frame. This is the entry point for "reload this texture
    /// now", for a device loss, and for a hot-swapped asset.
    pub fn plan_targeted(
        &mut self,
        candidates: &[EvictionCandidate],
        ids: &[ResourceHandle],
        now: u64,
    ) -> EvictionPlan {
        self.stats.plans += 1;
        self.stats.targeted_plans += 1;
        let chosen: Vec<EvictionCandidate> = candidates
            .iter()
            .copied()
            .filter(|c| ids.contains(&c.id))
            .collect();
        // `true` deficits: take everything the named resources hold, whatever the budget says. `rank_and_take`
        // reports no shortfall for a targeted plan — an explicit request has no target to miss — while the skip
        // counts still show what the guards refused.
        self.rank_and_take(&chosen, u64::MAX, u64::MAX, now, true)
    }

    /// The shared body of both planning modes.
    ///
    /// `targeted` means "release everything offered, ignoring the per-resource ceiling": an explicit request
    /// does not need a deficit to justify itself.
    fn rank_and_take(
        &mut self,
        candidates: &[EvictionCandidate],
        mut cpu_deficit: u64,
        mut gpu_deficit: u64,
        now: u64,
        targeted: bool,
    ) -> EvictionPlan {
        let mut plan = EvictionPlan {
            policy: self.policy,
            considered: candidates.len(),
            ..EvictionPlan::default()
        };
        let mut eligible: Vec<&EvictionCandidate> = Vec::with_capacity(candidates.len());
        for c in candidates {
            match c.blocked() {
                None => eligible.push(c),
                Some(Blocked::Referenced { .. }) => plan.skipped.referenced += 1,
                Some(Blocked::InFlight { .. }) => plan.skipped.in_flight += 1,
                Some(Blocked::SoleCopy) => plan.skipped.sole_copy += 1,
                Some(Blocked::Empty) => plan.skipped.empty += 1,
            }
        }
        eligible.sort_by(|a, b| {
            let (pa, pb) = (a.priority(self.policy, now), b.priority(self.policy, now));
            pb.cmp(&pa).then(
                a.last_used
                    .cmp(&b.last_used)
                    .then(a.id.slot().cmp(&b.id.slot())),
            )
        });
        // Oversized resources first, regardless of policy: a single resource bigger than any resource may be is
        // a problem in itself, and it cannot be fixed by evicting others.
        if !targeted {
            eligible.sort_by(|a, b| {
                let oa = self.budget.is_oversized(a.total_bytes()) as u8;
                let ob = self.budget.is_oversized(b.total_bytes()) as u8;
                ob.cmp(&oa)
            });
        }
        for c in eligible {
            if !targeted && cpu_deficit == 0 && gpu_deficit == 0 {
                break;
            }
            let oversized = !targeted && self.budget.is_oversized(c.total_bytes());
            let mut free_cpu = 0u64;
            let mut free_gpu = 0u64;
            let reason;
            if targeted {
                free_cpu = c.cpu_bytes;
                free_gpu = if c.gpu_releasable() { c.gpu_bytes } else { 0 };
                reason = EvictReason::Targeted;
            } else if oversized {
                // Trim the whole resource: the ceiling is about the resource's own footprint, so releasing one
                // side only may still leave it over.
                free_cpu = c.cpu_bytes;
                free_gpu = if c.gpu_releasable() { c.gpu_bytes } else { 0 };
                reason = EvictReason::ResourceSize;
            } else {
                if cpu_deficit > 0 {
                    free_cpu = c.cpu_bytes;
                }
                if gpu_deficit > 0 && c.gpu_releasable() {
                    free_gpu = c.gpu_bytes;
                }
                reason = if free_cpu > 0 {
                    EvictReason::CpuBudget
                } else {
                    EvictReason::GpuBudget
                };
            }
            if free_cpu == 0 && free_gpu == 0 {
                // Nothing to gain: a `Ready` resource whose only bytes are on the device, with the CPU side
                // already gone and the deficit on the CPU side. Counting it as `empty` would be wrong — it is
                // eligible, just not useful for *this* deficit.
                plan.skipped.empty += 1;
                continue;
            }
            plan.victims.push(Eviction {
                id: c.id,
                cpu_bytes: free_cpu,
                gpu_bytes: free_gpu,
                release_gpu: free_gpu > 0,
                // A `Ready` resource that keeps its device bytes still draws.
                keeps_drawing: c.state.is_drawable() && free_gpu == 0,
                reloadable: c.reloadable,
                reason,
            });
            plan.freed_cpu += free_cpu;
            plan.freed_gpu += free_gpu;
            cpu_deficit = cpu_deficit.saturating_sub(free_cpu);
            gpu_deficit = gpu_deficit.saturating_sub(free_gpu);
            // The next iteration's opening check is what stops here: an oversized victim may have released more
            // than the deficit asked for, and releasing further victims would evict past a met budget.
        }
        plan.remaining_cpu = if targeted { 0 } else { cpu_deficit };
        plan.remaining_gpu = if targeted { 0 } else { gpu_deficit };

        self.stats.considered += plan.considered as u64;
        self.stats.proposed += plan.victims.len() as u64;
        self.stats.gpu_releases += plan.victims.iter().filter(|v| v.release_gpu).count() as u64;
        self.stats.bytes_freed_cpu += plan.freed_cpu;
        self.stats.bytes_freed_gpu += plan.freed_gpu;
        self.stats.skipped_referenced += plan.skipped.referenced as u64;
        self.stats.skipped_in_flight += plan.skipped.in_flight as u64;
        self.stats.skipped_sole_copy += plan.skipped.sole_copy as u64;
        self.stats.skipped_empty += plan.skipped.empty as u64;
        if !plan.meets_budget() && !targeted {
            self.stats.unmet_plans += 1;
            self.stats.unmet_bytes += plan.remaining_cpu + plan.remaining_gpu;
        }
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asset::{AssetBudget, AssetOrigin};
    use crate::validate::DecodedImage;

    fn h(slot: u32) -> ResourceHandle {
        ResourceHandle::new(slot, 0)
    }

    /// A candidate with the given identity: `cpu`/`gpu` bytes, touched at `last_used`, `refs` references.
    fn cand(slot: u32, cpu: u64, gpu: u64, last_used: u64, refs: u32) -> EvictionCandidate {
        EvictionCandidate {
            id: h(slot),
            kind: ResourceKind::Image,
            state: ResourceState::Ready,
            cpu_bytes: cpu,
            gpu_bytes: gpu,
            last_used,
            references: refs,
            // Local-origin assets stand in for "recoverable", which is what most of these tests are about.
            reloadable: true,
        }
    }

    fn budget(cpu: u64, gpu: u64, each: u64) -> MemoryBudget {
        MemoryBudget {
            max_cpu_bytes: cpu,
            max_gpu_bytes: gpu,
            max_resource_bytes: each,
        }
    }

    #[test]
    fn an_unbounded_budget_proposes_nothing() {
        let mut e = Evictor::new(MemoryBudget::UNBOUNDED, EvictionPolicy::LeastRecentlyUsed);
        let cands = vec![cand(0, 1 << 30, 1 << 30, 1, 0)];
        let plan = e.plan_over(&cands, 1 << 31, 1 << 31, 10);
        assert!(plan.is_empty());
        assert!(plan.meets_budget());
        assert_eq!(plan.considered, 1);
        assert_eq!(
            plan.skipped.total(),
            0,
            "nothing was blocked, there was simply no deficit"
        );
    }

    #[test]
    fn lru_evicts_the_oldest_first_and_stops_early() {
        let mut e = Evictor::new(
            budget(100, u64::MAX, u64::MAX),
            EvictionPolicy::LeastRecentlyUsed,
        );
        let cands = vec![
            cand(0, 60, 0, 50, 0), // newest
            cand(1, 50, 0, 10, 0), // oldest
            cand(2, 40, 0, 30, 0),
        ];
        // 150 used against 100 → a 50-byte deficit. The oldest victim (50 bytes) covers it exactly.
        let plan = e.plan_over(&cands, 150, 0, 60);
        assert_eq!(plan.ids(), vec![h(1)], "age 50 is the least recently used");
        assert_eq!((plan.freed_cpu, plan.remaining_cpu), (50, 0));
        assert_eq!(plan.victims[0].reason, EvictReason::CpuBudget);
        assert!(plan.victims[0].keeps_drawing, "only CPU bytes went");
        assert!(!plan.victims[0].release_gpu);
    }

    #[test]
    fn a_referenced_resource_is_never_proposed() {
        let mut e = Evictor::new(budget(0, u64::MAX, u64::MAX), EvictionPolicy::SizeAware);
        let cands = vec![
            cand(0, 1000, 0, 1, 3), // the biggest, but referenced
            cand(1, 10, 0, 2, 1),   // the newest, but referenced
            cand(2, 5, 0, 3, 0),    // small and unreferenced: the only victim available
        ];
        let plan = e.plan_over(&cands, 1015, 0, 10);
        assert_eq!(
            plan.ids(),
            vec![h(2)],
            "references outrank both size and recency"
        );
        assert_eq!(plan.skipped.referenced, 2);
        assert_eq!(
            plan.remaining_cpu, 1010,
            "the shortfall is reported, not hidden"
        );
        assert_eq!(e.stats().skipped_referenced, 2);
        assert_eq!(e.stats().unmet_plans, 1);
    }

    #[test]
    fn in_flight_work_is_left_alone() {
        let mut e = Evictor::new(
            budget(0, u64::MAX, u64::MAX),
            EvictionPolicy::LeastRecentlyUsed,
        );
        let loading = EvictionCandidate {
            state: ResourceState::Loading,
            ..cand(0, 100, 0, 1, 0)
        };
        let uploading = EvictionCandidate {
            state: ResourceState::UploadPending,
            ..cand(1, 100, 0, 2, 0)
        };
        let decoded = EvictionCandidate {
            state: ResourceState::Decoded,
            ..cand(2, 100, 0, 3, 0)
        };
        assert_eq!(
            loading.blocked(),
            Some(Blocked::InFlight {
                state: ResourceState::Loading
            })
        );
        assert!(uploading.blocked().is_some() && decoded.blocked().is_none());
        let plan = e.plan_over(&[loading, uploading, decoded], 300, 0, 10);
        assert_eq!(
            plan.ids(),
            vec![h(2)],
            "a decode or upload in progress is not interrupted"
        );
        assert_eq!(plan.skipped.in_flight, 2);
    }

    #[test]
    fn a_sole_copy_survives_and_a_reloadable_asset_does_not() {
        let mut e = Evictor::new(budget(0, 0, u64::MAX), EvictionPolicy::SizeAware);
        // The only representation, and no origin to re-read: dropping it would make the resource undrawable
        // forever, so no amount of budget pressure justifies it.
        let sole = EvictionCandidate {
            state: ResourceState::Decoded,
            reloadable: false,
            ..cand(0, 500, 0, 1, 0)
        };
        // Same situation but the origin is known: this one is a legitimate victim.
        let storable = EvictionCandidate {
            state: ResourceState::Decoded,
            reloadable: true,
            ..cand(1, 400, 0, 2, 0)
        };
        // A `Ready` resource may lose its CPU copy because its texture is still on the device.
        let resident = EvictionCandidate {
            reloadable: false,
            ..cand(2, 300, 900, 3, 0)
        };
        assert_eq!(sole.blocked(), Some(Blocked::SoleCopy));
        assert!(storable.blocked().is_none() && resident.blocked().is_none());
        let plan = e.plan_over(&[sole, storable, resident], 1200, 900, 10);
        assert_eq!(
            plan.ids(),
            vec![h(2), h(1)],
            "the 1200-byte resource leads under size-awareness"
        );
        assert_eq!(plan.skipped.sole_copy, 1);
        // The `Ready` victim's GPU bytes went too (gpu deficit 900 > 0), so it stops drawing until re-upload.
        let ready = plan.victims.iter().find(|v| v.id == h(2)).unwrap();
        assert_eq!((ready.cpu_bytes, ready.gpu_bytes), (300, 900));
        assert!(ready.release_gpu && !ready.keeps_drawing);
        // ...while the decoded one only lost CPU bytes and keeps its (nonexistent) device state untouched.
        let decoded = plan.victims.iter().find(|v| v.id == h(1)).unwrap();
        assert_eq!(decoded.gpu_bytes, 0);
        assert!(!decoded.release_gpu);
    }

    #[test]
    fn gpu_only_pressure_never_touches_cpu_retention() {
        let mut e = Evictor::new(
            budget(u64::MAX, 500, u64::MAX),
            EvictionPolicy::LeastRecentlyUsed,
        );
        let cands = vec![cand(0, 40, 600, 1, 0)];
        let plan = e.plan_over(&cands, 40, 600, 5);
        assert_eq!(plan.freed_cpu, 0, "the CPU side was not over budget");
        assert_eq!((plan.freed_gpu, plan.remaining_gpu), (600, 0));
        assert_eq!(plan.victims[0].reason, EvictReason::GpuBudget);
        assert!(plan.victims[0].release_gpu);
        assert!(!plan.victims[0].keeps_drawing);
    }

    #[test]
    fn size_aware_reaches_the_target_with_fewer_victims() {
        let cands = vec![
            cand(0, 10, 0, 5, 0),
            cand(1, 60, 0, 6, 0),
            cand(2, 20, 0, 7, 0),
            cand(3, 30, 0, 8, 0),
        ];
        let mut lru = Evictor::new(
            budget(100, u64::MAX, u64::MAX),
            EvictionPolicy::LeastRecentlyUsed,
        );
        let mut big = Evictor::new(budget(100, u64::MAX, u64::MAX), EvictionPolicy::SizeAware);
        // 120 used → 20 over. LRU takes the oldest (10) then the next (60): two victims.
        let lru_plan = lru.plan_over(&cands, 120, 0, 9);
        // Size-aware takes the 60-byte resource alone.
        let big_plan = big.plan_over(&cands, 120, 0, 9);
        assert_eq!(big_plan.ids(), vec![h(1)]);
        assert!(lru_plan.len() > big_plan.len());
        assert!(big_plan.freed_cpu >= lru_plan.freed_cpu.min(60));
        assert_eq!(big_plan.policy, EvictionPolicy::SizeAware);
        assert_eq!(lru_plan.ids()[0], h(0), "oldest first under LRU");
    }

    #[test]
    fn cost_aware_prefers_a_big_idle_asset_over_a_small_recent_one() {
        let mut e = Evictor::new(budget(100, u64::MAX, u64::MAX), EvictionPolicy::CostAware);
        let big_idle = cand(0, 90, 0, 1, 0); // 90 * 9
        let small_fresh = cand(1, 15, 0, 9, 0); // 15 * 1
        let plan = e.plan_over(&[small_fresh, big_idle], 105, 0, 10);
        assert_eq!(
            plan.ids(),
            vec![h(0)],
            "size x age ranks the big idle asset first"
        );
        assert_eq!(
            big_idle.priority(EvictionPolicy::CostAware, 10),
            90 * 10,
            "bytes x (age + 1): 90 bytes idle for 9 stamps"
        );
        assert_eq!(
            small_fresh.priority(EvictionPolicy::CostAware, 10),
            15 * 2,
            "15 bytes idle for 1 stamp"
        );
        // The three policies genuinely disagree — LRU would protect a large *recent* asset that cost-awareness
        // reclaims — which is why `resource_bench` has to choose between them with numbers.
        let mut lru = Evictor::new(
            budget(100, u64::MAX, u64::MAX),
            EvictionPolicy::LeastRecentlyUsed,
        );
        assert_eq!(
            lru.plan_over(&[small_fresh, big_idle], 105, 0, 10).ids(),
            vec![h(0)]
        );
    }

    #[test]
    fn an_oversized_resource_is_evicted_first() {
        let mut e = Evictor::new(budget(1000, 1000, 200), EvictionPolicy::LeastRecentlyUsed);
        let huge = cand(0, 500, 500, 99, 0); // 1000 total, over the 200-byte per-resource ceiling
        let small = cand(1, 50, 0, 1, 0); // the actual LRU victim
        // Both deficits are zero, so only the per-resource ceiling justifies anything.
        let plan = e.plan_over(&[huge, small], 550, 500, 100);
        assert!(
            plan.is_empty(),
            "no side is over budget, so the ceiling alone does not evict in this call: {plan:?}"
        );
        // Once CPU usage crosses the ceiling, the oversized resource is chosen over the older small one.
        let plan = e.plan_over(&[huge, small], 1050, 500, 100);
        assert_eq!(plan.ids()[0], h(0), "the oversized resource leads the list");
        assert_eq!(plan.victims[0].reason, EvictReason::ResourceSize);
        assert_eq!(
            (plan.victims[0].cpu_bytes, plan.victims[0].gpu_bytes),
            (500, 500),
            "one side alone would not have brought it under the ceiling"
        );
    }

    #[test]
    fn explicit_invalidation_names_its_victims() {
        let mut e = Evictor::new(MemoryBudget::UNBOUNDED, EvictionPolicy::LeastRecentlyUsed);
        let cands = vec![
            cand(0, 10, 20, 1, 0),
            cand(1, 10, 20, 2, 4), // referenced: refused even when asked for
            cand(2, 10, 20, 3, 0),
        ];
        let plan = e.plan_targeted(&cands, &[h(1), h(2)], 10);
        assert_eq!(plan.ids(), vec![h(2)]);
        assert_eq!(
            plan.skipped.referenced, 1,
            "a request is not a licence to break a reference"
        );
        assert_eq!(plan.victims[0].reason, EvictReason::Targeted);
        assert_eq!(
            (plan.victims[0].cpu_bytes, plan.victims[0].gpu_bytes),
            (10, 20),
            "an explicit invalidation releases both sides"
        );
        assert_eq!(e.stats().targeted_plans, 1);
        assert_eq!(e.stats().plans, 1);
        // Asking for something unknown is simply an empty plan.
        let plan = e.plan_targeted(&cands, &[h(9)], 10);
        assert!(plan.is_empty());
        assert_eq!(e.stats().targeted_plans, 2);
    }

    #[test]
    fn a_shortfall_is_reported_instead_of_claimed_away() {
        // Everything held is referenced: the budget cannot be met, and saying so is the useful behaviour.
        let mut e = Evictor::new(
            budget(10, u64::MAX, u64::MAX),
            EvictionPolicy::LeastRecentlyUsed,
        );
        let cands = vec![cand(0, 100, 0, 1, 1), cand(1, 100, 0, 2, 2)];
        let plan = e.plan_over(&cands, 200, 0, 5);
        assert!(plan.is_empty());
        assert!(!plan.meets_budget());
        assert_eq!(plan.remaining_cpu, 190);
        let stats = e.stats();
        assert_eq!(stats.unmet_plans, 1);
        assert_eq!(stats.unmet_bytes, 190);
        assert_eq!(stats.eligibility_rate(), 0.0);
    }

    #[test]
    fn plans_are_deterministic_and_ties_break_on_slot() {
        let cands = vec![
            cand(7, 10, 0, 1, 0),
            cand(3, 10, 0, 1, 0),
            cand(5, 10, 0, 1, 0),
        ];
        let mut a = Evictor::new(
            budget(0, u64::MAX, u64::MAX),
            EvictionPolicy::LeastRecentlyUsed,
        );
        let mut b = Evictor::new(
            budget(0, u64::MAX, u64::MAX),
            EvictionPolicy::LeastRecentlyUsed,
        );
        let first = a.plan_over(&cands, 30, 0, 10);
        let second = b.plan_over(&cands.iter().rev().copied().collect::<Vec<_>>(), 30, 0, 10);
        assert_eq!(
            first.ids(),
            vec![h(3), h(5), h(7)],
            "equal age → slot order"
        );
        assert_eq!(
            first.ids(),
            second.ids(),
            "input order cannot change the plan"
        );
        assert_eq!(first, second, "and neither can the evictor instance");
    }

    #[test]
    fn zero_byte_resources_are_skipped_as_useless() {
        let mut e = Evictor::new(budget(0, 0, u64::MAX), EvictionPolicy::LeastRecentlyUsed);
        let nothing = cand(0, 0, 0, 1, 0);
        assert_eq!(nothing.blocked(), Some(Blocked::Empty));
        let plan = e.plan_over(&[nothing, cand(1, 5, 0, 2, 0)], 5, 0, 4);
        assert_eq!(plan.ids(), vec![h(1)]);
        assert_eq!(plan.skipped.empty, 1);
    }

    #[test]
    fn lowering_the_budget_makes_the_next_plan_reclaim() {
        let mut e = Evictor::lru();
        let cands = vec![cand(0, 1000, 0, 1, 0), cand(1, 1000, 0, 2, 0)];
        assert!(
            e.plan_over(&cands, 2000, 0, 5).is_empty(),
            "the default budget fits"
        );
        e.set_budget(budget(1500, u64::MAX, u64::MAX));
        let plan = e.plan_over(&cands, 2000, 0, 5);
        assert_eq!(plan.ids(), vec![h(0)]);
        assert_eq!(e.stats().plans, 2);
        assert_eq!(e.stats().proposed, 1);
        assert_eq!(e.stats().bytes_freed_cpu, 1000);
        assert_eq!(e.stats().considered, 4, "both candidates, in both plans");
        assert!(e.stats().eligibility_rate() > 0.0);
    }

    #[test]
    fn needs_eviction_reads_the_registry() {
        let mut e = Evictor::new(
            budget(100, 100, u64::MAX),
            EvictionPolicy::LeastRecentlyUsed,
        );
        let mut registry = ResourceRegistry::new();
        let id = registry.register(ResourceKind::Image);
        registry.set_state(id, ResourceState::Decoded).unwrap();
        registry.set_cpu_bytes(id, 50).unwrap();
        assert!(!e.needs_eviction(&registry));
        registry.set_cpu_bytes(id, 150).unwrap();
        assert!(e.needs_eviction(&registry));
        let plan = e.plan(&registry, &CpuAssetStore::new(AssetBudget::default()));
        assert!(
            plan.is_empty(),
            "not reloadable and no device copy, so it is protected: {plan:?}"
        );
        assert_eq!(plan.skipped.sole_copy, 1);
    }

    #[test]
    fn gather_reads_bytes_and_origins_from_the_engine() {
        let mut registry = ResourceRegistry::new();
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let with_origin = registry.register(ResourceKind::Image);
        let embedded = registry.register(ResourceKind::Image);
        for (id, fill, path) in [(with_origin, 3u8, Some("a.png")), (embedded, 4u8, None)] {
            // Walk the lifecycle the way a real load does: the state machine refuses to be shortcut.
            registry.set_state(id, ResourceState::Decoded).unwrap();
            registry
                .set_state(id, ResourceState::UploadPending)
                .unwrap();
            registry.set_state(id, ResourceState::Ready).unwrap();
            store
                .insert_image(
                    id,
                    DecodedImage::new(2, 2, vec![fill; 16]).unwrap(),
                    path.map(AssetOrigin::path),
                    8,
                )
                .unwrap();
            registry.set_cpu_bytes(id, 16).unwrap();
            registry.set_gpu_bytes(id, 256).unwrap();
        }
        let cands = Evictor::gather(&registry, &store);
        assert_eq!(cands.len(), 2);
        // The registry iterates in slot order, which is what makes a gathered plan reproducible.
        assert_eq!(cands[0].id, with_origin);
        let a = &cands[0];
        assert_eq!(
            (a.cpu_bytes, a.gpu_bytes, a.state),
            (16, 256, ResourceState::Ready)
        );
        assert!(
            a.reloadable,
            "a recorded origin means the bytes can come back"
        );
        assert!(!cands[1].reloadable, "in-memory bytes cannot be re-read");
        assert_eq!(a.kind, ResourceKind::Image);
        assert_eq!(a.references, 0);
        assert!(a.is_eligible() && a.total_bytes() == 272);
        assert!(a.gpu_releasable());
    }

    #[test]
    fn a_ready_resource_is_never_a_sole_copy() {
        // The rule that makes eviction useful at all: dropping CPU bytes from a realized resource is free of
        // consequence, because the texture is what the frame reads.
        let resident = EvictionCandidate {
            reloadable: false,
            ..cand(0, 64, 256, 1, 0)
        };
        assert!(resident.blocked().is_none());
        assert_eq!(
            resident.priority(EvictionPolicy::LeastRecentlyUsed, 10),
            10,
            "age 9 plus the always-positive offset"
        );
        // Evicting it under a CPU-only deficit keeps the frame intact.
        let mut e = Evictor::new(
            budget(0, u64::MAX, u64::MAX),
            EvictionPolicy::LeastRecentlyUsed,
        );
        let plan = e.plan_over(&[resident], 64, 256, 10);
        assert_eq!(plan.freed_cpu, 64);
        assert_eq!(plan.freed_gpu, 0, "the device budget was never exceeded");
        assert!(plan.victims[0].keeps_drawing);
    }

    #[test]
    fn stats_accumulate_across_plans() {
        let mut e = Evictor::new(budget(0, 0, u64::MAX), EvictionPolicy::SizeAware);
        let cands = vec![
            cand(0, 10, 20, 1, 0),
            cand(1, 0, 0, 2, 1), // referenced and empty: referenced wins
            cand(2, 5, 5, 3, 0),
        ];
        let plan = e.plan_over(&cands, 15, 25, 4);
        assert_eq!(plan.ids(), vec![h(0), h(2)]);
        assert_eq!(plan.freed_cpu, 15);
        assert_eq!(plan.freed_gpu, 25);
        let stats = e.stats();
        assert_eq!((stats.plans, stats.considered, stats.proposed), (1, 3, 2));
        assert_eq!((stats.bytes_freed_cpu, stats.bytes_freed_gpu), (15, 25));
        assert_eq!(stats.gpu_releases, 2);
        assert_eq!(stats.skipped_referenced, 1);
        assert_eq!(stats.unmet_plans, 0, "the plan covered both deficits");
        assert_eq!(e.policy().name(), "size");
        assert_eq!(EvictionPolicy::default(), EvictionPolicy::LeastRecentlyUsed);
        assert_eq!(EvictionPolicy::LeastRecentlyUsed.name(), "lru");
        assert_eq!(EvictionPolicy::CostAware.name(), "cost");
    }
}
