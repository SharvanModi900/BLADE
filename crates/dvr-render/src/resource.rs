//! The device half of Milestone 6: logical resources become textures, and stop being textures when they should.
//!
//! [`dvr_resource`] owns identity, bytes and policy; it has never heard of `wgpu`. This module is the only place
//! the two meet: it drains the host's upload queue, creates one texture per distinct content, hands the resulting
//! [`ImageHandle`]s to the drawing code the application already uses, and reports back the numbers the host cannot
//! see (`DeviceStats`). Three rules hold it together:
//!
//! * **A device object belongs to content, not to a handle.** Textures are keyed by *the resource holding the
//!   verified bytes* plus the version of those bytes, so the members of a sharing group sample one texture, and a
//!   recycled handle (same slot, new generation) can never be mistaken for the object it once had.
//! * **An object dies when its last drawer does.** The store reference-counts its users, so releasing the resource
//!   that created an object keeps the pixels alive for the group mates that are still drawing — an eviction must
//!   never break a frame. When the creator is the only charged resource and it goes away, the registry charge is
//!   handed to a remaining user ([`ResourceHost::reassign_device`]) so the reported device bytes stay true.
//! * **The frame budget is respected, not exceeded.** Uploads are ordered by urgency (a resource the application
//!   references is one it draws this frame) and capped per frame; what does not fit stays `Decoded` and is retried,
//!   which is a queue with backpressure rather than a stall.

use std::collections::HashMap;

use dvr_resource::{
    ContentFingerprint, ResourceError, ResourceHandle, ResourceHost, ResourceKind, ResourceState,
};
use dvr_scene::ResourceId;

use crate::renderer::{ImageHandle, Renderer};

/// Which device object one resource realizes.
///
/// Three parts, because each one catches a different way of drawing the wrong pixels:
///
/// * `holder` — the resource whose bytes the group shares (the dedup canonical). It is generational, so a recycled
///   slot can never name an old texture.
/// * `version` — the holder's content version, so bytes replaced under the same identity open a new object instead
///   of being drawn from stale pixels.
/// * `content` — the decoded fingerprint those bytes produce. The host guarantees it matches the holder's asset, and
///   the dedup index byte-verified the group, so this is the collision-safe part: two objects merge only when the
///   bytes themselves agree. It also lets an object be *renamed* (see [`ResourceGpu::retarget`]) when the identity
///   behind its content moves, rather than re-uploaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct GpuKey {
    holder: ResourceHandle,
    version: u64,
    content: ContentFingerprint,
}

/// Which content a resource's texture is standing for: the resource that holds the bytes, and the version of them.
///
/// Two of [`GpuKey`]'s three parts, because the fingerprint is derived from exactly those bytes — a holder and a
/// version together name one object. This is the §16 comparison: a renderer records the realization a content change
/// *needs* and keeps damaging the nodes that draw it until the store has that realization, so an upload the budget
/// deferred cannot be reported as a frame that needed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Realization {
    holder: ResourceHandle,
    version: u64,
}

/// One live texture, with every resource currently sampling it.
struct GpuObject {
    handle: ImageHandle,
    /// The estimate charged to the object's first user in the registry.
    bytes: u64,
    /// Logical resources drawing this object. The first is the one carrying the registry charge.
    users: Vec<ResourceHandle>,
}

/// How much device work one frame may take on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuBudget {
    /// Textures created per [`Renderer::sync_resources`] call. Reusing an existing texture is free and unlimited.
    pub uploads_per_frame: usize,
    /// Refuse a new texture whose estimate would push the store past this many bytes. `u64::MAX` means no ceiling.
    pub max_device_bytes: u64,
}

impl Default for GpuBudget {
    /// A frame may realize sixteen new images — far more than any UI does at once — under no device ceiling, which
    /// is the engine's own default: the host's GPU budget is what bounds retention.
    fn default() -> Self {
        GpuBudget {
            uploads_per_frame: 16,
            max_device_bytes: u64::MAX,
        }
    }
}

/// What one [`Renderer::sync_resources`] call did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuSyncReport {
    /// Textures created.
    pub uploads: usize,
    /// Resources pointed at an existing texture.
    pub reuses: usize,
    /// Textures destroyed.
    pub releases: usize,
    /// Charges handed to another member of a sharing group.
    pub charges_moved: usize,
    /// Tickets left for a later frame (budget, not failure).
    pub deferred: usize,
    /// Tickets dropped because the content moved on, or because nothing verifiable backed them.
    pub skipped: usize,
    /// Live textures owned by the resource engine after this call.
    pub objects: usize,
    /// Estimated device bytes held after this call.
    pub bytes_held: u64,
    /// Tickets this call was offered, before any of them were acted on.
    pub offered: usize,
}

impl GpuSyncReport {
    /// Whether the frame changed nothing on the device.
    pub fn is_idle(&self) -> bool {
        self.uploads == 0 && self.reuses == 0 && self.releases == 0 && self.deferred == 0
    }
}

/// Cumulative device accounting, in the shape [`dvr_resource`] asks the renderer for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuStats {
    pub uploads: u64,
    pub reuses: u64,
    pub releases: u64,
    pub charges_moved: u64,
    pub deferred: u64,
    pub objects: usize,
    pub bytes_held: u64,
    /// Tickets left unrealized by the last sync.
    pub pending: usize,
}

/// The GPU resource store: content-keyed textures, their users, and the counters that describe them.
///
/// Held by [`Renderer`], which supplies the device, the queue and the texture registry. Kept separate so the
/// policy — what to create, what to reuse, what to destroy — is one readable object rather than a scatter of maps
/// across the painting code.
#[derive(Default)]
pub(crate) struct ResourceGpu {
    objects: HashMap<GpuKey, GpuObject>,
    /// Resource → the object it was last realized against. A resource with an entry here is expected to be
    /// `Ready`; the entry is retired the moment the host says its realization ended.
    realized: HashMap<ResourceHandle, GpuKey>,
    stats: GpuStats,
    budget: GpuBudget,
}

impl ResourceGpu {
    pub fn budget(&self) -> GpuBudget {
        self.budget
    }

    pub fn set_budget(&mut self, budget: GpuBudget) {
        self.budget = budget;
    }

    pub fn stats(&self) -> GpuStats {
        let mut stats = self.stats;
        stats.objects = self.objects.len();
        stats.bytes_held = self.held_bytes();
        stats
    }

    /// Estimated device bytes held right now, summed from the objects rather than tracked alongside them: a
    /// derived total cannot drift from the set it describes.
    fn held_bytes(&self) -> u64 {
        self.objects.values().map(|object| object.bytes).sum()
    }

    /// The texture a scene resource draws, resolved through the resource engine.
    pub fn image_of(&self, resource: ResourceId) -> Option<ImageHandle> {
        let handle = ResourceHandle::unpack(resource);
        let key = self.realized.get(&handle).copied()?;
        self.objects.get(&key).map(|object| object.handle)
    }

    /// The content `id` is drawing right now, or `None` when no texture on this device stands for it.
    ///
    /// `None` and a stale answer are the same news to a caller: the bytes it asked for are not on screen.
    pub(crate) fn realized(&self, id: ResourceHandle) -> Option<Realization> {
        let key = self.realized.get(&id).copied()?;
        self.objects.get(&key).map(|_| Realization {
            holder: key.holder,
            version: key.version,
        })
    }

    /// Every resource the host reports as drawable, mapped to the texture this renderer realizes it with — the
    /// shape the existing `paint_scene`/`present_incremental` seam expects, so a Milestone-5 application adopts the
    /// engine without changing a call.
    pub fn resolved_images(&self, host: &ResourceHost) -> HashMap<ResourceId, ImageHandle> {
        let mut out = HashMap::new();
        for id in host.handles_in(ResourceState::Ready) {
            if let Some(handle) = self.image_of(id.pack()) {
                out.insert(id.pack(), handle);
            }
        }
        out
    }

    /// Drain the host's device queue: apply releases, then realize as much of the upload queue as the frame can
    /// afford. Returns exactly what changed.
    ///
    /// Releases are applied *first*: freeing before allocating is what keeps a frame from refusing an upload that
    /// the same frame could otherwise afford.
    pub(crate) fn sync(&mut self, r: &mut Renderer, host: &mut ResourceHost) -> GpuSyncReport {
        let mut report = GpuSyncReport::default();
        let released: Vec<ResourceHandle> =
            host.take_releases().into_iter().map(|(id, _)| id).collect();
        for id in released {
            self.release(r, host, id, &mut report);
        }
        // A follower carries no charge, so releasing its resource queues nothing: sweep the records whose resource
        // is gone, or its texture would be held by an id no longer in the arena.
        let departed: Vec<ResourceHandle> = self
            .realized
            .keys()
            .copied()
            .filter(|id| !host.is_live(*id))
            .collect();
        for id in departed {
            self.release(r, host, id, &mut report);
        }

        let mut tickets = host.upload_requests();
        // Urgency first: a referenced resource is one the application is drawing, so it is realized before an idle
        // one. Slot order then keeps the sequence deterministic, which is what makes a frame reproducible.
        tickets.sort_by_key(|ticket| {
            (
                host.references(ticket.id).unwrap_or(0) == 0,
                ticket.id.slot(),
                ticket.id.generation(),
            )
        });
        report.offered = tickets.len();
        let mut created = 0usize;
        // Image tickets this call could not realize, which is what [`Renderer::device_stats`] reports as pending.
        // Font tickets are excluded on purpose: their device form is the glyph atlas, owned by the text path.
        let mut outstanding = 0usize;
        for ticket in tickets {
            // A font's realization is the glyph atlas, which the text path owns; claiming it here would mark the
            // resource `Ready` with no device object behind it.
            if ticket.kind != ResourceKind::Image {
                continue;
            }
            let Some(key) = key_of(host, ticket.id) else {
                report.skipped += 1;
                outstanding += 1;
                continue;
            };
            // The same bytes under a different identity — the group's canonical was released, emptied or reloaded —
            // are a rename, not a re-upload.
            if !self.objects.contains_key(&key) {
                self.retarget(ticket.id, key);
            }
            if self.objects.contains_key(&key) {
                if !claim(host, ticket.id) {
                    report.skipped += 1;
                    outstanding += 1;
                    continue;
                }
                self.attach(key, ticket.id);
                if host.finish_upload(ticket.id, 0).unwrap_or(false) {
                    report.reuses += 1;
                    self.stats.reuses += 1;
                } else {
                    // The content moved on between claiming and finishing: give the reference back rather than
                    // leaving a user counted on an object it no longer draws.
                    self.release(r, host, ticket.id, &mut report);
                    report.skipped += 1;
                    outstanding += 1;
                }
                continue;
            }
            if created >= self.budget.uploads_per_frame
                || self.held_bytes().saturating_add(ticket.estimated_gpu_bytes)
                    > self.budget.max_device_bytes
            {
                // Left `Decoded`, so the next frame retries it: a deferred upload is not a failed one.
                report.deferred += 1;
                self.stats.deferred += 1;
                outstanding += 1;
                continue;
            }
            let bytes = ticket.estimated_gpu_bytes;
            if !claim(host, ticket.id) {
                report.skipped += 1;
                outstanding += 1;
                continue;
            }
            // The device copy happens inside the statement, so no borrow of the host is left standing when the
            // bookkeeping below takes it mutably again.
            let texture = host
                .image(ticket.id)
                .map(|image| r.create_resource_texture(image.width, image.height, &image.pixels));
            let Some(handle) = texture else {
                // Only reachable if the content vanished after the ticket was read: the claim is undone and the
                // failure reported, not swallowed.
                host.fail_upload(
                    ticket.id,
                    ResourceError::Invalid("content vanished before upload".to_string()),
                );
                report.skipped += 1;
                outstanding += 1;
                continue;
            };
            self.objects.insert(
                key,
                GpuObject {
                    handle,
                    bytes,
                    users: vec![ticket.id],
                },
            );
            self.realized.insert(ticket.id, key);
            created += 1;
            report.uploads += 1;
            self.stats.uploads += 1;
            if host.finish_upload(ticket.id, bytes).unwrap_or(false) {
                // Charged and ready: nothing further to do.
            } else {
                // Stale by the time it landed. The texture describes bytes nobody is drawing, so it goes now.
                self.release(r, host, ticket.id, &mut report);
                report.skipped += 1;
                outstanding += 1;
            }
        }
        self.stats.pending = outstanding;
        report.objects = self.objects.len();
        report.bytes_held = self.held_bytes();
        report
    }

    /// Move an existing object's registration to `key` when `id`'s content is the same bytes under a different
    /// identity, so pixels already on the device are reused rather than uploaded a second time.
    ///
    /// Every user of the object is re-pointed with it: they all draw the same verified content, so they all live
    /// through the rename.
    fn retarget(&mut self, id: ResourceHandle, key: GpuKey) {
        let Some(old) = self.realized.get(&id).copied() else {
            return;
        };
        if old == key || old.content != key.content || self.objects.contains_key(&key) {
            return;
        }
        let Some(object) = self.objects.remove(&old) else {
            return;
        };
        for user in &object.users {
            self.realized.insert(*user, key);
        }
        self.objects.insert(key, object);
    }

    /// Forget every object without touching the device — the boundary for a lost device, where the driver has
    /// already destroyed what these handles named. Returns how many records were dropped.
    pub(crate) fn invalidate(&mut self) -> usize {
        let dropped = self.objects.len();
        self.objects.clear();
        self.realized.clear();
        self.stats.pending = 0;
        dropped
    }

    /// Drop one resource's use of its texture, destroying the texture only when nobody else draws it.
    fn release(
        &mut self,
        r: &mut Renderer,
        host: &mut ResourceHost,
        id: ResourceHandle,
        report: &mut GpuSyncReport,
    ) {
        let Some(key) = self.realized.remove(&id) else {
            return;
        };
        let Some(object) = self.objects.get_mut(&key) else {
            return;
        };
        object.users.retain(|user| *user != id);
        if object.users.is_empty() {
            let object = self.objects.remove(&key).expect("key was just read");
            r.drop_resource_texture(object.handle);
            self.stats.releases += 1;
            report.releases += 1;
            return;
        }
        // Still drawn. A remaining user may already carry this object's charge — it was handed over once before,
        // or the departing resource was the second user rather than the creator — in which case the accounting is
        // already honest and the texture simply stays.
        let bytes = object.bytes;
        if object.users.iter().any(|user| {
            host.entry(*user)
                .is_ok_and(|entry| entry.gpu_bytes >= bytes)
        }) {
            return;
        }
        // Otherwise move the charge onto a live user, so the reported device bytes keep describing memory that
        // really exists.
        let moved = object
            .users
            .iter()
            .copied()
            .any(|user| host.reassign_device(user, bytes));
        if moved {
            self.stats.charges_moved += 1;
            report.charges_moved += 1;
            return;
        }
        // Nobody left can pay for it — every remaining user is out of a drawable state, so nothing is sampling
        // these pixels. Destroy the object and let their next ticket realize it again.
        let object = self.objects.remove(&key).expect("key was just read");
        for user in object.users {
            self.realized.remove(&user);
        }
        r.drop_resource_texture(object.handle);
        self.stats.releases += 1;
        report.releases += 1;
    }

    fn attach(&mut self, key: GpuKey, id: ResourceHandle) {
        if let Some(object) = self.objects.get_mut(&key) {
            if !object.users.contains(&id) {
                object.users.push(id);
            }
        }
        self.realized.insert(id, key);
    }
}

/// Claim a ticket: `Decoded → UploadPending`. `false` means the content moved on before the renderer got to it.
fn claim(host: &mut ResourceHost, id: ResourceHandle) -> bool {
    host.begin_upload(id).unwrap_or(false)
}

/// The object `id`'s content corresponds to, from the resource holding those bytes, the version of them and the
/// verified fingerprint. `None` means nothing realizable backs the resource right now.
fn key_of(host: &ResourceHost, id: ResourceHandle) -> Option<GpuKey> {
    let holder = host.content_holder(id)?;
    let version = host.version(holder)?;
    let content = host.content(id)?;
    Some(GpuKey {
        holder,
        version,
        content,
    })
}

/// The realization that would put `id`'s current content on the device, in the same terms [`key_of`] reads it: a
/// resource with nothing verifiable behind it (`Loading`, `Failed`, gone) has no realization to wait for, so a
/// change to it owes no repaint.
///
/// A follower in a sharing group gets the *group's* realization, which is what makes its version bump retire once
/// the canonical's texture arrives rather than asking for a second copy of the same pixels.
///
/// Only images have one. A font's device form is the glyph atlas, which the text path owns and invalidates through
/// its own face epochs ([`Renderer::sync_fonts`](crate::Renderer::sync_fonts)); asking a font to wait for a texture
/// would leave the renderer owing a repaint for a change it has already paid for.
pub(crate) fn expected_realization(host: &ResourceHost, id: ResourceHandle) -> Option<Realization> {
    if host.kind(id)? != ResourceKind::Image {
        return None;
    }
    let key = key_of(host, id)?;
    Some(Realization {
        holder: key.holder,
        version: key.version,
    })
}
