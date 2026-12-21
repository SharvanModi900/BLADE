//! Bounded CPU-side asset retention.
//!
//! The registry knows *what* a resource is; this store holds *the bytes that make it up*, and it is the only
//! place Milestone 6 keeps decoded pixel data or font source data. Keeping them separate is what lets the
//! device side be thrown away entirely: after an eviction, a renderer rebuild or a GPU device loss, the
//! renderer asks this store for the asset and re-uploads it. No logical identity changes, no scene node is
//! edited, nothing is re-decoded.
//!
//! Three rules are enforced here rather than by callers:
//! * **Nothing is stored or served under a stale handle.** Entries are keyed by slot but tagged with the full
//!   [`ResourceHandle`] (slot *and* generation), so a recycled slot cannot inherit its predecessor's pixels: a
//!   lookup with an old handle misses, and inserting a new generation disposes of the orphan first.
//! * **Retention is bounded.** [`AssetBudget`] caps total retained bytes and the size of any single asset, and
//!   an insertion that would break either is refused with [`ResourceError::OverBudget`] *before* the bytes are
//!   moved in. Choosing what to drop is not this type's job — see [`crate::cache`], which proposes victims and
//!   leaves the caller to remove them.
//! * **Accounting is real.** Sizes come from each buffer's `capacity()` — what the allocator holds for DVR —
//!   not from a logical length that may be smaller.
//!
//! No `wgpu` type can be named from here: that is the point of the crate boundary, and why the GPU store in
//! `dvr-render` depends on this one rather than sharing state with it.

use std::cell::Cell;
use std::collections::HashMap;

use crate::error::{ResourceError, ResourceResult};
use crate::fingerprint::ContentFingerprint;
use crate::id::ResourceHandle;
use crate::state::ResourceKind;
use crate::validate::DecodedImage;

/// Where an asset's bytes came from, so a dropped decode can be redone without the application remembering.
///
/// Local paths only: Milestone 6 has no network source, and pretending otherwise would make
/// [`Asset::reloadable`] a promise the engine cannot keep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetOrigin(pub String);

impl AssetOrigin {
    /// A file on local disk.
    pub fn path(path: impl Into<String>) -> Self {
        AssetOrigin(path.into())
    }
}

/// A decoded image, plus enough provenance to redo the decode if it is later dropped.
#[derive(Clone, Debug)]
pub struct ImageAsset {
    pub decoded: DecodedImage,
    pub origin: Option<AssetOrigin>,
    /// Size of the encoded blob this came from, so diagnostics can show the decode blow-up ratio.
    pub encoded_bytes: u64,
}

/// A font's source bytes.
///
/// The parsed `fontdue::Font` lives with the renderer (it is what the glyph atlas rasterises against); what
/// this store retains is the *source*, which is what makes a renderer rebuild possible from CPU data alone.
#[derive(Clone, Debug)]
pub struct FontAsset {
    pub bytes: Vec<u8>,
    pub origin: Option<AssetOrigin>,
}

/// One resource's retained CPU data.
#[derive(Clone, Debug)]
pub enum Asset {
    Image(ImageAsset),
    Font(FontAsset),
}

impl Asset {
    /// The kind of data retained, which the registry's stored kind must agree with.
    pub fn kind(&self) -> ResourceKind {
        match self {
            Asset::Image(_) => ResourceKind::Image,
            Asset::Font(_) => ResourceKind::Font,
        }
    }

    /// Bytes the allocator is holding for this asset.
    pub fn alloc_bytes(&self) -> u64 {
        match self {
            Asset::Image(a) => a.decoded.alloc_bytes(),
            Asset::Font(f) => f.bytes.capacity() as u64,
        }
    }

    /// Content identity of the retained data (pixels plus extent for an image; the source blob for a font).
    pub fn fingerprint(&self) -> ContentFingerprint {
        match self {
            Asset::Image(a) => a.decoded.fingerprint(),
            Asset::Font(f) => ContentFingerprint::of_bytes(&f.bytes),
        }
    }

    /// Whether two assets hold byte-for-byte the same content, which is what makes them shareable.
    ///
    /// [`Asset::fingerprint`] is a 64-bit hash, so every deduplication hit is re-checked here: two different
    /// assets that happen to hash alike must not merge, or one resource would silently draw another's pixels.
    /// Different kinds are never equal, and an image's extent is part of its content — the same bytes arranged
    /// at another width are another asset.
    pub fn same_content(&self, other: &Asset) -> bool {
        match (self, other) {
            (Asset::Image(a), Asset::Image(b)) => {
                a.decoded.width == b.decoded.width
                    && a.decoded.height == b.decoded.height
                    && a.decoded.pixels == b.decoded.pixels
            }
            (Asset::Font(a), Asset::Font(b)) => a.bytes == b.bytes,
            _ => false,
        }
    }

    pub fn origin(&self) -> Option<&AssetOrigin> {
        match self {
            Asset::Image(a) => a.origin.as_ref(),
            Asset::Font(f) => f.origin.as_ref(),
        }
    }

    /// Whether the asset can be reconstructed after eviction because its source is known.
    pub fn reloadable(&self) -> bool {
        self.origin().is_some()
    }
}

/// Retention ceilings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AssetBudget {
    /// Total bytes this store may hold across all assets.
    pub max_total_bytes: u64,
    /// Largest single asset admitted.
    pub max_asset_bytes: u64,
}

impl Default for AssetBudget {
    fn default() -> Self {
        // 64 MiB of retained assets with no single asset over 32 MiB: several times what the existing demos
        // need, and small enough that a runaway registration loop hits a refusal instead of swapping the
        // machine.
        AssetBudget {
            max_total_bytes: 64 * 1024 * 1024,
            max_asset_bytes: 32 * 1024 * 1024,
        }
    }
}

impl AssetBudget {
    /// No ceilings at all. For tests that deliberately overflow retention, never for a frame loop.
    pub const UNBOUNDED: AssetBudget = AssetBudget {
        max_total_bytes: u64::MAX,
        max_asset_bytes: u64::MAX,
    };
}

/// Cumulative store counters — the difference between claiming retention worked and showing it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AssetCounters {
    pub insertions: u64,
    pub replacements: u64,
    pub removals: u64,
    /// Insertions refused because the asset or the total did not fit.
    pub budget_refusals: u64,
    /// Lookups or removals that named a slot holding a different generation.
    pub stale_lookups: u64,
    /// Assets swept by [`CpuAssetStore::retain`] because their resource was gone.
    pub orphaned: u64,
    pub orphaned_bytes: u64,
}

/// The retained-asset map.
///
/// Each entry carries the content fingerprint of the bytes beside it, computed once on the way in. That is not an
/// optimisation of the hash itself — it is what keeps *reuse* cheap: an application asking for content the store
/// already holds has to be answered from what is retained, and re-hashing a decoded image per request would make a
/// cache hit cost more the bigger the asset is (a 4K RGBA texture is 33 MiB of pixels). Reads therefore take
/// [`CpuAssetStore::fingerprint`] and never walk the pixels.
#[derive(Debug, Default)]
pub struct CpuAssetStore {
    assets: HashMap<u32, (ResourceHandle, Asset, ContentFingerprint)>,
    budget: AssetBudget,
    used: u64,
    counters: AssetCounters,
    /// Read-path staleness needs interior mutability so `&self` lookups can still be counted; merged into
    /// [`CpuAssetStore::stats`].
    stale_reads: Cell<u64>,
}

impl CpuAssetStore {
    pub fn new(budget: AssetBudget) -> Self {
        CpuAssetStore {
            assets: HashMap::new(),
            budget,
            used: 0,
            counters: AssetCounters::default(),
            stale_reads: Cell::new(0),
        }
    }

    pub fn budget(&self) -> AssetBudget {
        self.budget
    }

    /// Raise or lower the ceiling. Never evicts: shrinking the budget makes the *next* insertion refuse, and
    /// reclaiming what is now over the line is [`crate::cache`]'s decision, not this type's.
    pub fn set_budget(&mut self, budget: AssetBudget) {
        self.budget = budget;
    }

    /// Bytes currently retained.
    pub fn used_bytes(&self) -> u64 {
        self.used
    }

    /// Headroom under the total ceiling.
    pub fn free_bytes(&self) -> u64 {
        self.budget.max_total_bytes.saturating_sub(self.used)
    }

    pub fn len(&self) -> usize {
        self.assets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.assets.is_empty()
    }

    pub fn stats(&self) -> AssetCounters {
        let mut c = self.counters;
        c.stale_lookups += self.stale_reads.get();
        c
    }

    // ---- Insertion ----

    /// Retain a decoded image.
    pub fn insert_image(
        &mut self,
        id: ResourceHandle,
        decoded: DecodedImage,
        origin: Option<AssetOrigin>,
        encoded_bytes: u64,
    ) -> ResourceResult<()> {
        self.insert(
            id,
            Asset::Image(ImageAsset {
                decoded,
                origin,
                encoded_bytes,
            }),
        )
    }

    /// Retain font source bytes. Validating the blob is the caller's
    /// ([`crate::validate::check_font`]); this store still enforces size, because an unbounded font is as much
    /// a denial of service as an unbounded image.
    pub fn insert_font(
        &mut self,
        id: ResourceHandle,
        bytes: Vec<u8>,
        origin: Option<AssetOrigin>,
    ) -> ResourceResult<()> {
        self.insert(id, Asset::Font(FontAsset { bytes, origin }))
    }

    /// Retain `asset` under `id`, subject to the budget.
    pub fn insert(&mut self, id: ResourceHandle, asset: Asset) -> ResourceResult<()> {
        let fingerprint = asset.fingerprint();
        self.insert_with(id, asset, fingerprint)
    }

    /// Retain `asset` under `id` with a content identity the caller has already computed.
    ///
    /// Crate-internal on purpose: the fingerprint is what deduplication and change detection read, so it may only
    /// come from a type that cannot be built outside this crate — otherwise an outsider could register content that
    /// does not match its bytes.
    pub(crate) fn insert_with(
        &mut self,
        id: ResourceHandle,
        asset: Asset,
        fingerprint: ContentFingerprint,
    ) -> ResourceResult<()> {
        let size = asset.alloc_bytes();
        if size > self.budget.max_asset_bytes {
            self.counters.budget_refusals += 1;
            return Err(ResourceError::OverBudget {
                budget: "cpu asset",
                need: size,
                available: self.budget.max_asset_bytes,
            });
        }
        // What the slot holds now, and whether it counts against the same live resource:
        //  - same handle  → a replacement, whose bytes come back to the budget;
        //  - other generation → an orphan from a recycled slot, also released, but *after* the fit check so a
        //    refusal cannot destroy the orphan it did not replace.
        let occupant = self.assets.get(&id.slot()).cloned();
        let reusable = match &occupant {
            Some((h, a, _)) if *h == id => a.alloc_bytes(),
            _ => 0,
        };
        let base = self.used.saturating_sub(reusable);
        if base.saturating_add(size) > self.budget.max_total_bytes {
            self.counters.budget_refusals += 1;
            return Err(ResourceError::OverBudget {
                budget: "cpu asset",
                need: size,
                available: self.budget.max_total_bytes.saturating_sub(base),
            });
        }
        if let Some((h, old, _)) = occupant {
            // Reaching here, the new asset fits, so the previous occupant is finished with either way.
            self.used -= old.alloc_bytes();
            if h == id {
                self.counters.replacements += 1;
            } else {
                self.counters.orphaned += 1;
                self.counters.orphaned_bytes += old.alloc_bytes();
                self.counters.removals += 1;
            }
        } else {
            self.counters.insertions += 1;
        }
        // The fingerprint travels with the bytes from here on: no later lookup has to read the pixels to name
        // the content they hold.
        self.assets.insert(id.slot(), (id, asset, fingerprint));
        self.used += size;
        Ok(())
    }

    // ---- Reads ----

    /// The asset under a still-valid handle.
    pub fn get(&self, id: ResourceHandle) -> Option<&Asset> {
        match self.assets.get(&id.slot()) {
            Some((h, a, _)) if *h == id => Some(a),
            Some((_, _, _)) => {
                self.stale_reads.set(self.stale_reads.get() + 1);
                None
            }
            None => None,
        }
    }

    /// The content identity of the asset retained under `id`, as recorded when it was stored.
    ///
    /// [`Asset::fingerprint`] derives the same value by hashing every pixel; this one is a lookup, which is why the
    /// engine's reuse paths use it. A stale handle misses, exactly as [`CpuAssetStore::get`] does.
    pub fn fingerprint(&self, id: ResourceHandle) -> Option<ContentFingerprint> {
        match self.assets.get(&id.slot()) {
            Some((h, _, fp)) if *h == id => Some(*fp),
            Some((_, _, _)) => {
                self.stale_reads.set(self.stale_reads.get() + 1);
                None
            }
            None => None,
        }
    }

    /// The asset under a still-valid handle together with the content identity recorded for it.
    ///
    /// One lookup, so a caller needing both the bytes and their fingerprint does not count a stale handle twice.
    pub fn locate(&self, id: ResourceHandle) -> Option<(&Asset, ContentFingerprint)> {
        match self.assets.get(&id.slot()) {
            Some((h, a, fp)) if *h == id => Some((a, *fp)),
            Some((_, _, _)) => {
                self.stale_reads.set(self.stale_reads.get() + 1);
                None
            }
            None => None,
        }
    }

    pub fn contains(&self, id: ResourceHandle) -> bool {
        self.get(id).is_some()
    }

    /// The decoded image, if one is retained under this exact handle.
    pub fn image(&self, id: ResourceHandle) -> Option<&DecodedImage> {
        match self.get(id) {
            Some(Asset::Image(a)) => Some(&a.decoded),
            _ => None,
        }
    }

    /// The font source bytes, if retained under this exact handle.
    pub fn font(&self, id: ResourceHandle) -> Option<&[u8]> {
        match self.get(id) {
            Some(Asset::Font(f)) => Some(&f.bytes),
            _ => None,
        }
    }

    /// Retained handles, slot-ordered (deterministic, for diagnostics and sweeps).
    pub fn handles(&self) -> Vec<ResourceHandle> {
        self.iter().map(|(h, _)| h).collect()
    }

    /// Every retained asset with its handle, in slot order.
    pub fn iter(&self) -> impl Iterator<Item = (ResourceHandle, &Asset)> + '_ {
        let mut keyed: Vec<(u32, ResourceHandle, &Asset)> = self
            .assets
            .values()
            .map(|(h, a, _)| (h.slot(), *h, a))
            .collect();
        // Sort on the slot only: `Asset` has no ordering, and none is needed.
        keyed.sort_by_key(|(slot, _, _)| *slot);
        keyed.into_iter().map(|(_, h, a)| (h, a))
    }

    // ---- Removal ----

    /// Drop one asset and return it, so the caller can release whatever device objects were derived from it.
    /// An entry belonging to a *different* generation of the same slot is left alone and reported as a miss.
    pub fn remove(&mut self, id: ResourceHandle) -> Option<Asset> {
        match self.assets.get(&id.slot()) {
            Some((h, _, _)) if *h != id => {
                self.stale_reads.set(self.stale_reads.get() + 1);
                return None;
            }
            None => return None,
            Some(_) => {}
        }
        let (_, asset, _) = self.assets.remove(&id.slot())?;
        self.used -= asset.alloc_bytes();
        self.counters.removals += 1;
        Some(asset)
    }

    /// Drop every asset whose handle `live` rejects — the reconciliation sweep the host runs against the
    /// registry so a removed resource can never leave retained bytes behind. Returns the bytes freed.
    pub fn retain(&mut self, mut live: impl FnMut(ResourceHandle) -> bool) -> u64 {
        let dead: Vec<u32> = self
            .assets
            .iter()
            .filter(|(_, (h, _, _))| !live(*h))
            .map(|(slot, _)| *slot)
            .collect();
        let mut freed = 0;
        for slot in dead {
            if let Some((_, asset, _)) = self.assets.remove(&slot) {
                let bytes = asset.alloc_bytes();
                self.used -= bytes;
                freed += bytes;
                self.counters.orphaned += 1;
                self.counters.orphaned_bytes += bytes;
                self.counters.removals += 1;
            }
        }
        freed
    }

    /// Release everything. Used by shutdown and by tests.
    pub fn clear(&mut self) {
        self.assets.clear();
        self.used = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::DecodedImage;

    fn img(w: u32, h: u32, fill: u8) -> DecodedImage {
        DecodedImage::new(w, h, vec![fill; (w * h * 4) as usize]).unwrap()
    }

    #[test]
    fn images_and_fonts_are_retained_and_readable() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let a = ResourceHandle::new(0, 0);
        let b = ResourceHandle::new(1, 0);
        s.insert_image(a, img(4, 4, 7), None, 90).unwrap();
        s.insert_font(b, vec![0x00, 0x01, 0x00, 0x00], None)
            .unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s.image(a).unwrap().pixels[0], 7);
        assert_eq!(s.font(b).unwrap(), &[0x00, 0x01, 0x00, 0x00]);
        assert_eq!(s.get(a).unwrap().kind(), ResourceKind::Image);
        assert_eq!(s.get(b).unwrap().kind(), ResourceKind::Font);
        assert_eq!(s.used_bytes(), 64 + 4);
        assert_eq!(s.stats().insertions, 2);
    }

    #[test]
    fn a_stale_handle_never_sees_the_inheriting_asset() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let old = ResourceHandle::new(3, 0);
        let fresh = ResourceHandle::new(3, 1);
        s.insert_image(old, img(2, 2, 1), None, 10).unwrap();
        s.remove(old).unwrap();
        s.insert_image(fresh, img(2, 2, 9), None, 10).unwrap();
        assert!(
            s.get(old).is_none(),
            "slot 3 is live again but not for generation 0"
        );
        assert!(s.image(old).is_none());
        assert_eq!(s.stats().stale_lookups, 2, "both misses were recorded");
        assert_eq!(s.image(fresh).unwrap().pixels[0], 9);
        // Removing by the stale handle must not disturb the live one either.
        assert!(s.remove(old).is_none());
        assert_eq!(s.len(), 1);
        assert_eq!(s.stats().stale_lookups, 3);
        assert_eq!(s.used_bytes(), 16, "the inheriting asset is still retained");
    }

    #[test]
    fn replacing_an_asset_is_accounted_as_a_delta() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let a = ResourceHandle::new(0, 0);
        s.insert_image(a, img(4, 4, 1), None, 10).unwrap();
        assert_eq!(s.used_bytes(), 64);
        s.insert_image(a, img(2, 2, 2), None, 10).unwrap();
        assert_eq!(
            s.used_bytes(),
            16,
            "the old buffer was released, not stacked"
        );
        assert_eq!(s.len(), 1);
        assert_eq!(s.stats().replacements, 1);
        assert_eq!(s.image(a).unwrap().pixels[0], 2);
    }

    #[test]
    fn recycling_a_slot_disposes_of_the_orphan() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let old = ResourceHandle::new(0, 0);
        let fresh = ResourceHandle::new(0, 1);
        s.insert_image(old, img(4, 4, 1), None, 10).unwrap();
        // No explicit remove: a caller that forgot. The insert of a new generation reclaims the slot.
        s.insert_image(fresh, img(1, 1, 3), None, 10).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s.used_bytes(), 4);
        let c = s.stats();
        assert_eq!(c.orphaned, 1);
        assert_eq!(c.orphaned_bytes, 64);
    }

    #[test]
    fn budgets_refuse_without_mutating() {
        let mut s = CpuAssetStore::new(AssetBudget {
            max_total_bytes: 100,
            max_asset_bytes: 64,
        });
        let a = ResourceHandle::new(0, 0);
        let b = ResourceHandle::new(1, 0);
        // Over the per-asset ceiling (80 bytes of RGBA).
        assert!(matches!(
            s.insert_image(a, img(20, 1, 0), None, 0),
            Err(ResourceError::OverBudget {
                budget: "cpu asset",
                ..
            })
        ));
        assert_eq!(s.free_bytes(), 100, "a refusal stored nothing");
        assert_eq!(s.stats().budget_refusals, 1);
        s.insert_image(a, img(4, 4, 1), None, 10).unwrap();
        // 64 retained + 64 wanted > 100 total.
        assert!(matches!(
            s.insert_image(b, img(4, 4, 2), None, 10),
            Err(ResourceError::OverBudget { .. })
        ));
        assert_eq!(s.len(), 1);
        assert_eq!(s.used_bytes(), 64);
    }

    #[test]
    fn a_refused_replacement_leaves_the_original_intact() {
        let mut s = CpuAssetStore::new(AssetBudget {
            max_total_bytes: 100,
            max_asset_bytes: 100,
        });
        let a = ResourceHandle::new(0, 0);
        s.insert_image(a, img(3, 3, 4), None, 0).unwrap();
        assert!(s.insert_image(a, img(6, 6, 5), None, 0).is_err());
        assert_eq!(s.image(a).unwrap().pixels[0], 4);
        assert_eq!(s.used_bytes(), 36);
    }

    #[test]
    fn budget_shrink_does_not_evict_silently() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let a = ResourceHandle::new(0, 0);
        s.insert_image(a, img(8, 8, 1), None, 0).unwrap();
        s.set_budget(AssetBudget {
            max_total_bytes: 16,
            max_asset_bytes: 16,
        });
        // The 256 bytes are still retained — eviction is a policy decision the host makes explicitly.
        assert_eq!(s.used_bytes(), 256);
        assert!(s.contains(a));
        assert!(
            s.insert_image(ResourceHandle::new(1, 0), img(4, 4, 1), None, 0)
                .is_err()
        );
    }

    #[test]
    fn retain_sweeps_only_what_the_registry_disowns() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let live = ResourceHandle::new(0, 0);
        let dead = ResourceHandle::new(1, 3);
        s.insert_image(live, img(2, 2, 1), None, 0).unwrap();
        s.insert_image(dead, img(2, 2, 2), None, 0).unwrap();
        let freed = s.retain(|h| h == live);
        assert_eq!(freed, 16);
        assert_eq!(s.len(), 1);
        assert_eq!(s.used_bytes(), 16);
        assert_eq!(s.handles(), vec![live]);
        assert_eq!(s.stats().orphaned, 1);
    }

    #[test]
    fn a_retained_asset_reports_its_stored_fingerprint_without_rehashing() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let a = ResourceHandle::new(0, 0);
        s.insert_image(a, img(8, 8, 3), None, 0).unwrap();
        // The cached answer must be exactly what hashing the bytes produces, or sharing would key on a lie.
        assert_eq!(s.fingerprint(a), Some(s.get(a).unwrap().fingerprint()));
        assert_eq!(
            s.fingerprint(a),
            Some(ContentFingerprint::of_pixels(8, 8, &vec![3u8; 8 * 8 * 4]))
        );
        // Replacing the bytes replaces the identity: a stale fingerprint would let old content keep being shared out.
        s.insert_image(a, img(8, 8, 4), None, 0).unwrap();
        assert_eq!(
            s.fingerprint(a),
            Some(ContentFingerprint::of_pixels(8, 8, &vec![4u8; 8 * 8 * 4]))
        );
        // And `locate` is the same answer from one lookup, for a caller that also wants the bytes.
        assert_eq!(
            s.locate(a).map(|(asset, fp)| (asset.kind(), fp)),
            Some((ResourceKind::Image, s.fingerprint(a).unwrap()))
        );
        s.remove(a).unwrap();
        assert_eq!(s.fingerprint(a), None);
        assert!(s.locate(a).is_none());
    }

    #[test]
    fn a_stale_handle_cannot_read_the_inheriting_fingerprint() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let old = ResourceHandle::new(4, 0);
        let fresh = ResourceHandle::new(4, 1);
        s.insert_image(old, img(2, 2, 1), None, 0).unwrap();
        s.remove(old).unwrap();
        s.insert_image(fresh, img(2, 2, 2), None, 0).unwrap();
        // A recycled slot names the new asset and nothing else; the old handle's lookup is counted as stale.
        assert_eq!(s.fingerprint(old), None);
        assert_eq!(s.stats().stale_lookups, 1);
        assert_eq!(
            s.fingerprint(fresh),
            Some(s.get(fresh).unwrap().fingerprint())
        );
    }

    #[test]
    fn fingerprint_follows_kind() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let a = ResourceHandle::new(0, 0);
        let b = ResourceHandle::new(1, 0);
        s.insert_image(a, img(2, 2, 1), None, 0).unwrap();
        // The same 16 bytes as a font are a different asset than an image: extent participates for pixels only.
        s.insert_font(b, vec![1u8; 16], None).unwrap();
        assert_ne!(
            s.get(a).unwrap().fingerprint(),
            s.get(b).unwrap().fingerprint()
        );
    }

    #[test]
    fn reloadable_reports_provenance() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        let a = ResourceHandle::new(0, 0);
        let b = ResourceHandle::new(1, 0);
        s.insert_image(
            a,
            img(1, 1, 0),
            Some(AssetOrigin::path("assets/logo.png")),
            12,
        )
        .unwrap();
        s.insert_image(b, img(1, 1, 0), None, 12).unwrap();
        assert!(s.get(a).unwrap().reloadable());
        assert!(!s.get(b).unwrap().reloadable());
        assert_eq!(s.get(a).unwrap().origin().unwrap().0, "assets/logo.png");
    }

    #[test]
    fn clear_releases_the_total() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        s.insert_image(ResourceHandle::new(0, 0), img(4, 4, 1), None, 0)
            .unwrap();
        s.clear();
        assert!(s.is_empty());
        assert_eq!(s.used_bytes(), 0);
    }

    #[test]
    fn iteration_is_slot_ordered() {
        let mut s = CpuAssetStore::new(AssetBudget::UNBOUNDED);
        for slot in [7u32, 2, 9, 0] {
            s.insert_image(ResourceHandle::new(slot, 0), img(1, 1, slot as u8), None, 0)
                .unwrap();
        }
        let slots: Vec<u32> = s.handles().iter().map(|h| h.slot()).collect();
        assert_eq!(slots, vec![0, 2, 7, 9]);
        assert_eq!(s.iter().count(), 4);
    }
}
