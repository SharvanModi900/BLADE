//! Content-based deduplication, verified against the bytes rather than against a hash.
//!
//! Three separate wastes are collapsed by one index: decoding the same image twice, retaining the same pixels
//! twice, and uploading the same content to the device twice. All three are decided by the same question — *is
//! there already a resource whose content is identical, in a shape that can be reused?* — and answered here.
//!
//! ## Identity is content, never a name
//!
//! The key is a [`ShareKey`]: a [`ContentFingerprint`] plus a [`ShareCompat`]. Filenames appear nowhere, because
//! two different files routinely share a name (and the same file reached by two paths is one asset), so
//! name-based sharing would merge different images into one — the worst possible failure, since it renders
//! *something* and looks correct. Origins are recorded in the CPU asset store for reloading, and are never read
//! by this module.
//!
//! ## Collisions are refused, not trusted
//!
//! A fingerprint is a 64-bit hash over attacker-influenced bytes. Two distinct assets can therefore share one,
//! whether by accident or by construction, so **every hit is verified byte-for-byte** against the group's
//! canonical asset in the [`crate::CpuAssetStore`] ([`Asset::same_content`](crate::Asset::same_content)) before
//! sharing is granted. If the bytes differ, the group is *not* merged: the newcomer opens its own group, the
//! event is counted in [`DedupCounters::collisions`], and both assets stay individually correct. A collision
//! costs a duplicate entry; it never costs correctness.
//!
//! When the canonical asset is no longer retained (it was evicted, or the index outlived the store entry) its
//! content cannot be checked, so sharing is *not* granted either — counted as an
//! [`DedupCounters::unverified_groups`] rather than assumed. Being unable to prove equality and being equal are
//! different statements.
//!
//! ## Shapes must match, not just bytes
//!
//! [`ShareCompat::format`] carries the realization shape — the device format and usage a texture was created
//! with, or `CPU_ONLY` for retention. Identical RGBA bytes uploaded for `Rgba8UnormSrgb` must not be handed to a
//! caller expecting `Rgba8Unorm` (different sampled values), nor to a texture with different usage flags (the
//! device would reject the bind group at draw time). Keying on the shape as well as the content is what keeps
//! format-incompatible resources from sharing, and it is why the same index serves both the CPU store and the
//! GPU store in `dvr-render`: the renderer passes the format bits it is about to create.
//!
//! ## What this module does not own
//!
//! Nothing. It records *who shares with whom* and how much could be released; the resource identity stays in
//! [`crate::ResourceRegistry`], the bytes stay in [`crate::CpuAssetStore`]. In particular a follower is not an
//! owner: dropping the canonical promotes the oldest remaining member ([`DedupIndex::detach`]) rather than
//! destroying anything, and no resource is ever removed because of what this index believes.

use std::collections::HashMap;

use crate::asset::{Asset, CpuAssetStore};
use crate::fingerprint::ContentFingerprint;
use crate::id::ResourceHandle;
use crate::state::ResourceKind;

/// The shape a shared realization must have, beyond its content.
///
/// Two resources may hold identical bytes and still be unable to share: one may be retained as CPU pixels only,
/// the other uploaded as a texture of a specific format and usage. `format` is the signature of that shape, and
/// `0` ([`ShareCompat::CPU_ONLY`]) means "no device object exists yet".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ShareCompat {
    /// The kind of resource, so an image and a font can never be merged however alike their bytes are.
    pub kind: ResourceKind,
    /// Realization-shape signature. Opaque to this crate by design: `dvr-render` builds it from its own
    /// `wgpu` format and usage bits, and the dedup index only ever compares it.
    pub format: u64,
}

impl ShareCompat {
    /// The `format` value for content retained on the CPU with no device realization.
    pub const CPU_ONLY: u64 = 0;

    /// CPU-side retention of `kind`: content identity alone decides sharing.
    pub const fn cpu(kind: ResourceKind) -> Self {
        ShareCompat {
            kind,
            format: Self::CPU_ONLY,
        }
    }

    /// A device realization of `kind` created with these format and usage bits.
    ///
    /// `format` and `usage` arrive as integers because this crate must not name a `wgpu` type; the renderer
    /// passes e.g. `format as u32` and `wgpu::ImageCopyTextureTagged`-relevant usage flags packed into `usage`.
    /// Anything that changes what the device object *is* belongs in the signature; anything that only changes
    /// when it was made does not.
    pub const fn device(kind: ResourceKind, format: u32, usage: u32) -> Self {
        ShareCompat {
            kind,
            format: ((format as u64) << 32) | usage as u64,
        }
    }

    /// Whether this describes CPU retention rather than a device object.
    pub const fn is_cpu_only(self) -> bool {
        self.format == Self::CPU_ONLY
    }
}

/// One deduplication key: content, plus the shape it is held in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ShareKey {
    pub fingerprint: ContentFingerprint,
    pub compat: ShareCompat,
}

impl ShareKey {
    /// The key for content retained on the CPU.
    pub fn cpu(fingerprint: ContentFingerprint, kind: ResourceKind) -> Self {
        ShareKey {
            fingerprint,
            compat: ShareCompat::cpu(kind),
        }
    }

    /// The key for a device realization.
    pub fn device(
        fingerprint: ContentFingerprint,
        kind: ResourceKind,
        format: u32,
        usage: u32,
    ) -> Self {
        ShareKey {
            fingerprint,
            compat: ShareCompat::device(kind, format, usage),
        }
    }
}

/// What registering one resource decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareOutcome {
    /// Nothing else had this content in this shape: `id` is the canonical holder.
    Unique,
    /// `id` joined `canonical`, which already holds the identical bytes. `bytes` is the size of the retained
    /// asset, which the caller may therefore release instead of storing a second copy.
    Shared {
        canonical: ResourceHandle,
        bytes: u64,
    },
    /// The fingerprint matched an existing group but the bytes did not: a hash collision. A separate group was
    /// opened, so both assets remain individually addressable.
    Distinct { colliding_with: ResourceHandle },
    /// No asset is retained under `id`, so its content cannot be established or verified. Nothing was recorded;
    /// a resource whose bytes are not in the store has no content to share.
    Absent,
}

impl ShareOutcome {
    pub fn is_shared(&self) -> bool {
        matches!(self, ShareOutcome::Shared { .. })
    }
}

/// The members of one shared content/shape group.
#[derive(Clone, Debug)]
struct Group {
    /// The resource whose retained asset defines the group. Members are compared against it, never against each
    /// other, so one verified comparison per join is enough.
    canonical: ResourceHandle,
    /// Later members, in join order (kept ordered so diagnostics and re-promotion are deterministic).
    followers: Vec<ResourceHandle>,
    /// The canonical asset's retained size at join time: what one follower saves.
    bytes: u64,
}

/// Cumulative deduplication events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DedupCounters {
    /// Successful placements ([`ShareOutcome::Unique`] or [`ShareOutcome::Shared`]).
    pub registrations: u64,
    pub hits: u64,
    pub misses: u64,
    /// Fingerprint matched, bytes did not.
    pub collisions: u64,
    /// A group's canonical asset was no longer retained, so the comparison could not be made.
    pub unverified_groups: u64,
    /// Placements refused because nothing was retained for the handle.
    pub absent: u64,
    pub detachments: u64,
    /// Times a follower inherited a group whose canonical left.
    pub promotions: u64,
    pub groups_closed: u64,
    /// Content-change re-pointings ([`DedupIndex::update`]).
    pub updates: u64,
    /// Repeat placements of an already-placed member for the same key, which changed nothing.
    pub redundant: u64,
    /// Joins granted on evidence other than a byte comparison — an identical *encoded* source, checked by the
    /// host before any decode was scheduled. Counted separately so a reader can see how much of the sharing was
    /// proven by content equality and how much by source equality.
    pub preverified: u64,
}

/// A snapshot of the live index, alongside the cumulative [`DedupCounters`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DedupStats {
    pub counters: DedupCounters,
    /// Groups with at least one member.
    pub groups: usize,
    /// Resources the index knows about.
    pub members: usize,
    /// Members that are not the canonical of their group — the ones actually saving memory.
    pub shared: usize,
    /// Retained bytes the sharing members do not hold because of this index.
    pub saved_bytes: u64,
    /// Biggest group, which is the practical measure of "one asset used everywhere".
    pub largest_group: usize,
}

/// The content-sharing index.
#[derive(Debug, Default)]
pub struct DedupIndex {
    /// Key → groups sharing that key. A bucket normally holds one group; more than one means a fingerprint
    /// collision (or an unverifiable canonical), which is exactly why the bucket is a list rather than a single
    /// entry, and why the counters expose it instead of hiding it.
    buckets: HashMap<ShareKey, Vec<Group>>,
    /// Reverse map, so leaving a group is O(group) rather than O(index) and every member is findable by handle.
    member_of: HashMap<ResourceHandle, ShareKey>,
    counters: DedupCounters,
}

impl DedupIndex {
    pub fn new() -> Self {
        DedupIndex::default()
    }

    // ---- Placement ----

    /// Place the asset retained under `id`, keyed by its own content and kind.
    ///
    /// This is the normal path: the caller has just stored a decoded asset and wants to know whether it can drop
    /// its copy.
    pub fn register(&mut self, id: ResourceHandle, store: &CpuAssetStore) -> ShareOutcome {
        match store.locate(id) {
            Some((asset, fingerprint)) => self.register_with(
                id,
                ShareKey {
                    fingerprint,
                    compat: ShareCompat::cpu(asset.kind()),
                },
                store,
            ),
            None => {
                self.counters.absent += 1;
                ShareOutcome::Absent
            }
        }
    }

    /// Place `id` under an explicit `key`, verified against stored bytes.
    ///
    /// Used for device realizations (where the shape comes from the renderer) and by tests that need to exercise
    /// the collision path, which cannot be reached by searching for two assets that genuinely hash alike.
    pub fn register_with(
        &mut self,
        id: ResourceHandle,
        key: ShareKey,
        store: &CpuAssetStore,
    ) -> ShareOutcome {
        if let Some(existing) = self.member_of.get(&id).copied() {
            if existing == key {
                // Already placed here. Report the existing decision without counting it again.
                self.counters.redundant += 1;
                return self.replay(id, key);
            }
            // Same resource, new content or new shape: the old placement is stale.
            self.detach(id);
        }
        let asset = match store.get(id) {
            Some(a) => a,
            None => {
                self.counters.absent += 1;
                return ShareOutcome::Absent;
            }
        };
        let size = asset.alloc_bytes();
        let groups = self.buckets.entry(key).or_default();
        let mut collided_with = None;
        for group in groups.iter_mut() {
            let canonical = match store.get(group.canonical) {
                Some(a) => a,
                None => {
                    // The group's definition is gone; its content can no longer be verified, so this bucket
                    // cannot accept a new member. The group is left alone (its members still share) rather than
                    // dissolved, because dissolving it would destroy tracking the host may still rely on.
                    self.counters.unverified_groups += 1;
                    continue;
                }
            };
            if canonical.same_content(asset) {
                group.followers.push(id);
                self.member_of.insert(id, key);
                self.counters.registrations += 1;
                self.counters.hits += 1;
                return ShareOutcome::Shared {
                    canonical: group.canonical,
                    bytes: group.bytes.max(size),
                };
            }
            // Same fingerprint, same shape, different bytes.
            self.counters.collisions += 1;
            if collided_with.is_none() {
                collided_with = Some(group.canonical);
            }
        }
        groups.push(Group {
            canonical: id,
            followers: Vec::new(),
            bytes: size,
        });
        self.member_of.insert(id, key);
        self.counters.registrations += 1;
        match collided_with {
            // A collision was found and a separate group opened: reported distinctly so the host can log it,
            // while `misses` still counts the group that was created.
            Some(other) => {
                self.counters.misses += 1;
                ShareOutcome::Distinct {
                    colliding_with: other,
                }
            }
            None => {
                self.counters.misses += 1;
                ShareOutcome::Unique
            }
        }
    }

    /// Re-place `id` after its content changed, so an update cannot leave it sharing stale bytes.
    pub fn update(&mut self, id: ResourceHandle, store: &CpuAssetStore) -> ShareOutcome {
        self.counters.updates += 1;
        self.detach(id);
        self.register(id, store)
    }

    /// Record that `id` shares `canonical` without comparing decoded bytes, because the caller proved the two
    /// assets came from *identical encoded content* (the host fingerprints the source blob before scheduling a
    /// decode, so two requests for the same file are one asset by construction).
    ///
    /// This is the one path that grants sharing without a byte comparison, so it is explicit at the call site and
    /// counted in [`DedupCounters::preverified`]. It still requires the canonical's group to exist under `key`:
    /// a join can never invent a group or point at a resource the index does not hold.
    pub fn join(&mut self, id: ResourceHandle, canonical: ResourceHandle, key: ShareKey) -> bool {
        if id == canonical || self.member_of.contains_key(&id) {
            return false;
        }
        let Some(groups) = self.buckets.get_mut(&key) else {
            return false;
        };
        let Some(group) = groups.iter_mut().find(|g| g.canonical == canonical) else {
            return false;
        };
        group.followers.push(id);
        self.member_of.insert(id, key);
        self.counters.registrations += 1;
        self.counters.hits += 1;
        self.counters.preverified += 1;
        true
    }

    /// The answer for an already-placed member, computed without touching counters.
    fn replay(&self, id: ResourceHandle, key: ShareKey) -> ShareOutcome {
        match self.buckets.get(&key).and_then(|gs| {
            gs.iter()
                .find(|g| g.canonical == id || g.followers.contains(&id))
        }) {
            Some(g) if g.canonical == id => ShareOutcome::Unique,
            Some(g) => ShareOutcome::Shared {
                canonical: g.canonical,
                bytes: g.bytes,
            },
            // Reachable only if the two maps ever disagree, which `detach` prevents. Absent is the honest
            // reading: the index is not holding this resource.
            None => ShareOutcome::Absent,
        }
    }

    // ---- Removal ----

    /// Remove `id` from its group. Returns whether it was placed at all.
    ///
    /// Leaving never destroys a resource: if `id` was the canonical, its oldest follower inherits the group (the
    /// content is identical, so the shape and size carry over), and only an emptied group is removed.
    pub fn detach(&mut self, id: ResourceHandle) -> bool {
        let Some(key) = self.member_of.remove(&id) else {
            return false;
        };
        let Some(groups) = self.buckets.get_mut(&key) else {
            return false;
        };
        let mut close = false;
        for group in groups.iter_mut() {
            if group.canonical == id {
                match group.followers.first().copied() {
                    Some(next) => {
                        group.followers.remove(0);
                        group.canonical = next;
                        self.counters.promotions += 1;
                    }
                    None => close = true,
                }
                break;
            }
            if let Some(at) = group.followers.iter().position(|f| *f == id) {
                group.followers.remove(at);
                break;
            }
        }
        if close {
            groups.retain(|g| g.canonical != id);
            self.counters.groups_closed += 1;
        }
        if groups.is_empty() {
            self.buckets.remove(&key);
        }
        self.counters.detachments += 1;
        true
    }

    /// Drop every member `live` rejects — the reconciliation sweep the host runs against the registry so a
    /// removed resource cannot keep holding a group open. Members are detached in handle order, so a group
    /// whose canonical is swept promotes the same follower on every run.
    pub fn retain(&mut self, mut live: impl FnMut(ResourceHandle) -> bool) -> usize {
        let mut dead: Vec<ResourceHandle> = self
            .member_of
            .keys()
            .copied()
            .filter(|h| !live(*h))
            .collect();
        dead.sort_unstable();
        let count = dead.len();
        for id in dead {
            self.detach(id);
        }
        count
    }

    /// Forget the whole index. The assets themselves are untouched.
    pub fn clear(&mut self) {
        self.buckets.clear();
        self.member_of.clear();
    }

    // ---- Queries ----

    /// The resource whose retained asset this one shares, or `id` itself when it defines a group.
    pub fn canonical(&self, id: ResourceHandle) -> Option<ResourceHandle> {
        let key = self.member_of.get(&id).copied()?;
        self.buckets
            .get(&key)?
            .iter()
            .find(|g| g.canonical == id || g.followers.contains(&id))
            .map(|g| g.canonical)
    }

    /// Every member of `id`'s group, canonical first.
    pub fn members(&self, id: ResourceHandle) -> Vec<ResourceHandle> {
        let Some(key) = self.member_of.get(&id).copied() else {
            return Vec::new();
        };
        match self.buckets.get(&key).and_then(|gs| {
            gs.iter()
                .find(|g| g.canonical == id || g.followers.contains(&id))
        }) {
            Some(g) => {
                let mut out = Vec::with_capacity(g.followers.len() + 1);
                out.push(g.canonical);
                out.extend(g.followers.iter().copied());
                out
            }
            None => Vec::new(),
        }
    }

    /// Whether `id` is sharing someone else's asset (and so has no copy of its own to release).
    pub fn is_follower(&self, id: ResourceHandle) -> bool {
        match (self.member_of.get(&id), self.canonical(id)) {
            (Some(_), Some(c)) => c != id,
            _ => false,
        }
    }

    /// Whether two resources end up with one shared realization.
    pub fn shares(&self, a: ResourceHandle, b: ResourceHandle) -> bool {
        match (self.canonical(a), self.canonical(b)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        }
    }

    pub fn key_of(&self, id: ResourceHandle) -> Option<ShareKey> {
        self.member_of.get(&id).copied()
    }

    /// How many resources share the group that `id` belongs to (including it).
    pub fn group_size(&self, id: ResourceHandle) -> usize {
        self.members(id).len()
    }

    /// Groups with more than one member — the ones actually avoiding work.
    pub fn shared_groups(&self) -> usize {
        self.buckets
            .values()
            .flatten()
            .filter(|g| !g.followers.is_empty())
            .count()
    }

    /// `(key, canonical, member count)` for every group, ordered by key so a report is reproducible.
    pub fn groups(&self) -> Vec<(ShareKey, ResourceHandle, usize)> {
        let mut out: Vec<(ShareKey, ResourceHandle, usize)> = self
            .buckets
            .values()
            .flatten()
            .map(|g| {
                // The key is recovered from the reverse map: a group has exactly one key, the one its canonical
                // is registered under.
                let key = self
                    .member_of
                    .get(&g.canonical)
                    .copied()
                    .expect("a group's canonical is always placed");
                (key, g.canonical, g.followers.len() + 1)
            })
            .collect();
        out.sort_by_key(|(key, canonical, size)| (key.fingerprint, key.compat, *canonical, *size));
        out
    }

    pub fn stats(&self) -> DedupStats {
        let mut members = 0;
        let mut shared = 0;
        let mut saved = 0u64;
        let mut largest = 0usize;
        for group in self.buckets.values().flatten() {
            members += group.followers.len() + 1;
            shared += group.followers.len();
            saved += group.bytes.saturating_mul(group.followers.len() as u64);
            largest = largest.max(group.followers.len() + 1);
        }
        DedupStats {
            counters: self.counters,
            groups: self.buckets.values().map(Vec::len).sum(),
            members,
            shared,
            saved_bytes: saved,
            largest_group: largest,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.member_of.is_empty()
    }

    pub fn member_count(&self) -> usize {
        self.member_of.len()
    }
}

/// Helper exposed for the renderer's own key construction, so `dvr-render` can build a CPU key from an asset it
/// has already looked up without reaching into the fingerprint of the store entry.
pub fn cpu_key(asset: &Asset) -> ShareKey {
    ShareKey::cpu(asset.fingerprint(), asset.kind())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asset::{AssetBudget, AssetOrigin, CpuAssetStore};

    fn h(slot: u32) -> ResourceHandle {
        ResourceHandle::new(slot, 0)
    }

    fn hgen(slot: u32, generation: u32) -> ResourceHandle {
        ResourceHandle::new(slot, generation)
    }

    fn img(w: u32, h: u32, fill: u8) -> Asset {
        use crate::asset::ImageAsset;
        use crate::validate::DecodedImage;
        Asset::Image(ImageAsset {
            decoded: DecodedImage::new(w, h, vec![fill; (w * h * 4) as usize]).unwrap(),
            origin: None,
            encoded_bytes: 10,
        })
    }

    fn put_image(store: &mut CpuAssetStore, id: ResourceHandle, w: u32, h: u32, fill: u8) {
        use crate::validate::DecodedImage;
        store
            .insert_image(
                id,
                DecodedImage::new(w, h, vec![fill; (w * h * 4) as usize]).unwrap(),
                None,
                10,
            )
            .unwrap();
    }

    #[test]
    fn identical_images_share_one_canonical() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        put_image(&mut store, h(0), 4, 4, 9);
        put_image(&mut store, h(1), 4, 4, 9);
        put_image(&mut store, h(2), 4, 4, 9);
        assert_eq!(index.register(h(0), &store), ShareOutcome::Unique);
        assert_eq!(
            index.register(h(1), &store),
            ShareOutcome::Shared {
                canonical: h(0),
                bytes: 64
            },
            "the shared size is what the caller may release"
        );
        assert!(index.register(h(2), &store).is_shared());
        assert_eq!(index.canonical(h(2)), Some(h(0)));
        assert_eq!(
            index.members(h(1)),
            vec![h(0), h(1), h(2)],
            "canonical first"
        );
        assert!(index.is_follower(h(1)) && !index.is_follower(h(0)));
        assert!(index.shares(h(1), h(2)));
        assert_eq!(index.group_size(h(0)), 3);
        let stats = index.stats();
        assert_eq!((stats.groups, stats.members, stats.shared), (1, 3, 2));
        assert_eq!(stats.saved_bytes, 128, "two followers x 64 bytes");
        assert_eq!(stats.largest_group, 3);
        assert_eq!((stats.counters.misses, stats.counters.hits), (1, 2));
    }

    #[test]
    fn different_content_never_shares() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        put_image(&mut store, h(0), 4, 4, 9);
        put_image(&mut store, h(1), 4, 4, 10);
        // Same extent, different pixels: the fingerprint differs, so the buckets differ.
        assert_eq!(index.register(h(0), &store), ShareOutcome::Unique);
        assert_eq!(index.register(h(1), &store), ShareOutcome::Unique);
        assert!(!index.shares(h(0), h(1)));
        assert_eq!(index.stats().saved_bytes, 0);
        assert_eq!(
            index.stats().counters.collisions,
            0,
            "no hash was ever contested"
        );
    }

    #[test]
    fn extent_is_part_of_content_identity() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        // Identical 16 bytes, arranged as 4x1 and 1x4.
        store
            .insert_image(
                h(0),
                crate::validate::DecodedImage::new(4, 1, vec![5; 16]).unwrap(),
                None,
                10,
            )
            .unwrap();
        store
            .insert_image(
                h(1),
                crate::validate::DecodedImage::new(1, 4, vec![5; 16]).unwrap(),
                None,
                10,
            )
            .unwrap();
        index.register(h(0), &store);
        index.register(h(1), &store);
        assert_eq!(index.stats().groups, 2);
        assert!(!index.shares(h(0), h(1)), "row stride is part of the asset");
    }

    #[test]
    fn a_fingerprint_collision_is_verified_and_kept_separate() {
        // Two different assets cannot be made to collide by search, so the collision path is exercised through
        // the explicit-key API — which is also how a host would replay a fingerprint it received from elsewhere.
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        put_image(&mut store, h(0), 4, 4, 9);
        put_image(&mut store, h(1), 4, 4, 10);
        let forged = ShareKey::cpu(ContentFingerprint(0xc011_2026), ResourceKind::Image);
        assert_eq!(
            index.register_with(h(0), forged, &store),
            ShareOutcome::Unique
        );
        assert_eq!(
            index.register_with(h(1), forged, &store),
            ShareOutcome::Distinct {
                colliding_with: h(0)
            },
            "equal fingerprints over different bytes must not merge"
        );
        let stats = index.stats();
        assert_eq!(stats.counters.collisions, 1);
        assert_eq!(
            stats.groups, 2,
            "both assets stayed individually addressable"
        );
        assert_eq!(stats.members, 2);
        assert_eq!(
            stats.saved_bytes, 0,
            "nothing was shared, so nothing was saved"
        );
        assert!(!index.shares(h(0), h(1)));
        assert_eq!(index.canonical(h(1)), Some(h(1)));
    }

    #[test]
    fn filenames_are_not_identity() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        // Same bytes, two different paths: one asset. And the reverse case below proves a name is never trusted.
        store
            .insert_image(
                h(0),
                crate::validate::DecodedImage::new(2, 2, vec![1; 16]).unwrap(),
                Some(AssetOrigin::path("assets/logo.png")),
                40,
            )
            .unwrap();
        store
            .insert_image(
                h(1),
                crate::validate::DecodedImage::new(2, 2, vec![1; 16]).unwrap(),
                Some(AssetOrigin::path("cache/tmp/logo.png")),
                40,
            )
            .unwrap();
        index.register(h(0), &store);
        assert!(index.register(h(1), &store).is_shared());
        // Different bytes, same path: still two assets, because nothing keyed on the path in the first place.
        store
            .insert_image(
                h(2),
                crate::validate::DecodedImage::new(2, 2, vec![2; 16]).unwrap(),
                Some(AssetOrigin::path("assets/logo.png")),
                40,
            )
            .unwrap();
        index.register(h(2), &store);
        assert!(!index.shares(h(0), h(2)));
        assert_eq!(index.stats().groups, 2);
    }

    #[test]
    fn incompatible_device_shapes_do_not_share() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        put_image(&mut store, h(0), 4, 4, 9);
        put_image(&mut store, h(1), 4, 4, 9);
        let fp = store.get(h(0)).unwrap().fingerprint();
        assert_eq!(store.get(h(1)).unwrap().fingerprint(), fp);
        // The same pixels realized in two different formats/usage combinations.
        let srgb = ShareKey::device(
            fp,
            ResourceKind::Image,
            0x12, /* Rgba8UnormSrgb */
            0x04,
        );
        let linear = ShareKey::device(fp, ResourceKind::Image, 0x11 /* Rgba8Unorm */, 0x04);
        let reused = ShareKey::device(fp, ResourceKind::Image, 0x12, 0x05);
        assert_eq!(
            index.register_with(h(0), srgb, &store),
            ShareOutcome::Unique
        );
        assert_eq!(
            index.register_with(h(1), linear, &store),
            ShareOutcome::Unique,
            "a different texture format is a different object, however identical the pixels"
        );
        assert_eq!(index.stats().counters.collisions, 0);
        assert!(!index.shares(h(0), h(1)));
        // But a second resource wanting the *same* shape as h(0) does share it: the mechanism discriminates,
        // it does not simply refuse. This is the "same compatible texture upload requested by multiple
        // components" case, decided before any device work is scheduled.
        put_image(&mut store, h(2), 4, 4, 9);
        assert_eq!(
            index.register_with(h(2), srgb, &store),
            ShareOutcome::Shared {
                canonical: h(0),
                bytes: 64
            }
        );
        assert!(index.shares(h(0), h(2)));
        assert!(
            !index.shares(h(1), h(2)),
            "the linear-format resource stays separate"
        );
        // A third shape, differing only in *usage* bits, is separate too: usage decides what the device object
        // may be used for, so sharing across it would hand out a texture that cannot be bound.
        put_image(&mut store, h(3), 4, 4, 9);
        assert_eq!(
            index.register_with(h(3), reused, &store),
            ShareOutcome::Unique
        );
        assert!(!index.shares(h(0), h(3)));
        assert_eq!(index.stats().counters.collisions, 0);
    }

    #[test]
    fn kinds_cannot_cross_share() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        let bytes = vec![0x00, 0x01, 0x00, 0x00];
        store.insert_font(h(0), bytes.clone(), None).unwrap();
        let shared_fp = ContentFingerprint::of_bytes(&bytes);
        // Force the same fingerprint onto an image key: the kind still separates them, and it does so without
        // ever claiming a collision, because the two keys never meet.
        index.register_with(h(0), ShareKey::cpu(shared_fp, ResourceKind::Font), &store);
        let image_key = ShareKey::cpu(shared_fp, ResourceKind::Image);
        // No image is retained under h(1), so placement is refused rather than guessed.
        assert_eq!(
            index.register_with(h(1), image_key, &store),
            ShareOutcome::Absent
        );
        assert_eq!(index.stats().counters.collisions, 0);
        assert_eq!(index.stats().counters.absent, 1);
    }

    #[test]
    fn an_unretained_resource_cannot_share() {
        let store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        assert_eq!(index.register(h(7), &store), ShareOutcome::Absent);
        assert!(index.is_empty());
        assert_eq!(index.stats().counters.registrations, 0);
    }

    #[test]
    fn losing_the_canonical_promotes_a_follower() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        for slot in 0..3 {
            put_image(&mut store, h(slot), 4, 4, 9);
            index.register(h(slot), &store);
        }
        assert_eq!(index.canonical(h(2)), Some(h(0)));
        assert!(index.detach(h(0)));
        assert_eq!(
            index.canonical(h(2)),
            Some(h(1)),
            "the content is identical, so the group survives under its oldest member"
        );
        let stats = index.stats();
        assert_eq!((stats.groups, stats.members, stats.shared), (1, 2, 1));
        assert_eq!(stats.saved_bytes, 64);
        assert_eq!(stats.counters.promotions, 1);
        assert_eq!(stats.counters.groups_closed, 0);
        // The last member leaves, and the group goes with it.
        assert!(index.detach(h(1)));
        assert!(index.detach(h(2)));
        assert!(index.is_empty());
        assert_eq!(index.stats().counters.groups_closed, 1);
    }

    #[test]
    fn detach_is_honest_about_unknown_handles() {
        let mut index = DedupIndex::new();
        assert!(!index.detach(h(0)), "nothing was placed, so nothing left");
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        put_image(&mut store, h(0), 2, 2, 3);
        index.register(h(0), &store);
        assert!(index.detach(h(0)));
        assert!(
            !index.detach(h(0)),
            "a second detach finds nothing, and is not counted twice"
        );
        assert_eq!(index.stats().counters.detachments, 1);
        assert_eq!(index.canonical(h(0)), None);
        assert_eq!(index.key_of(h(0)), None);
    }

    #[test]
    fn registering_twice_changes_nothing() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        put_image(&mut store, h(0), 4, 4, 9);
        put_image(&mut store, h(1), 4, 4, 9);
        index.register(h(0), &store);
        index.register(h(1), &store);
        let before = index.stats();
        // Re-registering the same content under the same key is a no-op: the group does not gain a member, and
        // no counter that a benchmark or a report depends on moves.
        assert_eq!(
            index.register(h(1), &store),
            ShareOutcome::Shared {
                canonical: h(0),
                bytes: 64
            }
        );
        let after = index.stats();
        assert_eq!(after.members, before.members);
        assert_eq!(after.groups, before.groups);
        assert_eq!(after.saved_bytes, before.saved_bytes);
        assert_eq!(after.counters.registrations, before.counters.registrations);
        assert_eq!(after.counters.hits, before.counters.hits);
        assert_eq!(after.counters.redundant, before.counters.redundant + 1);
        assert_eq!(index.members(h(0)), vec![h(0), h(1)]);
    }

    #[test]
    fn an_update_repoints_the_resource() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        put_image(&mut store, h(0), 4, 4, 9);
        put_image(&mut store, h(1), 4, 4, 9);
        index.register(h(0), &store);
        assert!(index.register(h(1), &store).is_shared());
        // h(1)'s content is replaced: it must stop sharing h(0)'s realization.
        store.insert(h(1), img(4, 4, 20)).unwrap();
        assert_eq!(index.update(h(1), &store), ShareOutcome::Unique);
        assert!(!index.shares(h(0), h(1)));
        assert_eq!(index.group_size(h(1)), 1);
        let stats = index.stats();
        assert_eq!(stats.counters.updates, 1);
        assert_eq!(stats.members, 2);
        assert_eq!(
            stats.saved_bytes, 0,
            "the saving was real while the bytes were identical"
        );
        // ...and if it is changed to match h(0) again, it rejoins.
        store.insert(h(1), img(4, 4, 9)).unwrap();
        assert!(index.update(h(1), &store).is_shared());
        assert!(index.shares(h(0), h(1)));
    }

    #[test]
    fn a_group_with_no_verifiable_canonical_is_not_joined() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        put_image(&mut store, h(0), 4, 4, 9);
        put_image(&mut store, h(1), 4, 4, 9);
        let key = ShareKey::cpu(store.get(h(0)).unwrap().fingerprint(), ResourceKind::Image);
        index.register_with(h(0), key, &store);
        index.register_with(h(1), key, &store);
        assert_eq!(index.group_size(h(0)), 2);
        // Evict the canonical's bytes; a third identical resource can no longer be verified against anything.
        store.remove(h(0));
        put_image(&mut store, h(2), 4, 4, 9);
        assert_eq!(index.register_with(h(2), key, &store), ShareOutcome::Unique);
        let stats = index.stats();
        assert_eq!(stats.counters.unverified_groups, 1);
        assert_eq!(
            stats.groups, 2,
            "the unverifiable group was left intact, not dissolved"
        );
        assert_eq!(
            stats.saved_bytes, 64,
            "only the still-provable sharing counts"
        );
        assert!(
            index.members(h(1)).contains(&h(0)),
            "tracking survives an eviction"
        );
    }

    #[test]
    fn a_sweep_removes_members_the_registry_lost() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        for slot in 0..4 {
            put_image(&mut store, h(slot), 4, 4, 9);
            index.register(h(slot), &store);
        }
        // The registry dropped h(0) (the canonical) and h(3) (a follower).
        let swept = index.retain(|id| id != h(0) && id != h(3));
        assert_eq!(swept, 2);
        assert_eq!(index.member_count(), 2);
        assert_eq!(
            index.canonical(h(2)),
            Some(h(1)),
            "handles are swept in order, so the promotion is reproducible"
        );
        assert_eq!(index.stats().counters.detachments, 2);
        assert_eq!(
            index.retain(|_| true),
            0,
            "a sweep with nothing dead is a no-op"
        );
    }

    #[test]
    fn groups_report_in_key_order() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        for (slot, fill) in [(0u32, 9u8), (1, 8), (2, 7)] {
            put_image(&mut store, h(slot), 2, 2, fill);
            index.register(h(slot), &store);
        }
        let listed = index.groups();
        assert_eq!(listed.len(), 3);
        let mut sorted = listed.clone();
        sorted
            .sort_by_key(|(key, canonical, size)| (key.fingerprint, key.compat, *canonical, *size));
        assert_eq!(
            listed, sorted,
            "the report is deterministic, not HashMap order"
        );
        assert!(listed.iter().all(|(_, _, size)| *size == 1));
    }

    #[test]
    fn a_stale_handle_never_inherits_a_group() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        put_image(&mut store, h(0), 4, 4, 9);
        index.register(h(0), &store);
        // The slot is recycled for a second generation holding different pixels.
        let fresh = hgen(0, 1);
        store.insert(fresh, img(4, 4, 50)).unwrap();
        assert_eq!(
            index.canonical(fresh),
            None,
            "the new generation is unknown to the index"
        );
        index.register(fresh, &store);
        assert_eq!(index.stats().groups, 2);
        assert!(!index.shares(h(0), fresh));
        // The old generation's placement is untouched: a recycled slot cannot steal it.
        assert_eq!(index.canonical(h(0)), Some(h(0)));
        assert_ne!(
            index.key_of(h(0)),
            index.key_of(fresh),
            "different content, therefore different keys, on the same slot"
        );
    }

    #[test]
    fn clear_forgets_sharing_and_keeps_assets() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        for slot in 0..3 {
            put_image(&mut store, h(slot), 4, 4, 9);
            index.register(h(slot), &store);
        }
        index.clear();
        assert!(index.is_empty());
        assert_eq!(store.len(), 3, "the index never owns bytes");
        assert_eq!(
            index.stats().counters.registrations,
            3,
            "history is kept, membership is not"
        );
        // After a clear the same content is recognised again from scratch.
        index.register(h(0), &store);
        index.register(h(1), &store);
        assert!(index.shares(h(0), h(1)));
    }

    #[test]
    fn cpu_key_matches_the_registered_key() {
        let mut store = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let mut index = DedupIndex::new();
        put_image(&mut store, h(0), 4, 4, 9);
        let asset = store.get(h(0)).unwrap();
        let expected = cpu_key(asset);
        assert_eq!(expected.compat, ShareCompat::cpu(ResourceKind::Image));
        assert!(expected.compat.is_cpu_only());
        index.register(h(0), &store);
        assert_eq!(index.key_of(h(0)), Some(expected));
        assert_eq!(
            index.register(h(0), &store),
            ShareOutcome::Unique,
            "a repeat placement reports the existing decision"
        );
        assert_eq!(
            index.stats().counters.registrations,
            1,
            "and is not counted twice"
        );
        assert_eq!(index.stats().counters.redundant, 1);
    }
}
