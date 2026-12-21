//! GPU validation of the Milestone-6 resource store: what the logical engine decides, the device actually does.
//!
//! Every test runs offscreen (`Renderer::new_headless`), so no window is needed, and is skipped with a printed
//! reason on a machine with no usable adapter. The point of these tests is that the engine's claims are checked
//! against the renderer rather than against itself: a texture is only counted when a texture exists, a release is
//! only reported when one was destroyed, and `Ready` is only believed when the map the frame loop already uses
//! resolves the resource to a handle.
//!
//! Content is 8×8 RGBA8 solid fills, so one realized image is one padded texture — see [`TEXTURE`] for the exact
//! figure the budgets below are counted against.

use dvr_core::{Color, Size, Vec2};
use dvr_render::{
    GpuBudget, GpuWork, ImageHandle, IncrementalConfig, IncrementalPipeline, MergeConfig, Renderer,
    SchedulerConfig,
};
use dvr_resource::{
    AssetBudget, DecodedImage, EvictionPolicy, MemoryBudget, ResourceHandle, ResourceHost,
    ResourceKind, ResourceState,
};
use dvr_scene::{NodeKind, Scene, VisualState};

const SIZE: (u32, u32) = (64, 64);
const EDGE: u32 = 8;
/// What the engine charges for one realized 8×8 RGBA8 image: mip-0 bytes with each row padded up to 256, which is
/// the copy-alignment a device allocation really needs (`DecodedImage::gpu_bytes`). An estimate, and every number
/// in these tests is stated in units of it.
const TEXTURE: u64 = 2048;

const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const GREEN: [u8; 3] = [0, 255, 0];

fn fill(rgb: [u8; 3]) -> DecodedImage {
    let mut pixels = Vec::with_capacity((EDGE * EDGE * 4) as usize);
    for _ in 0..EDGE * EDGE {
        pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    DecodedImage::new(EDGE, EDGE, pixels).expect("extent matches buffer")
}

/// An offscreen renderer, or `None` with a printed reason when this machine cannot bring one up.
fn device() -> Option<Renderer> {
    match Renderer::new_headless(SIZE, Color::BLACK) {
        Ok(renderer) => Some(renderer),
        Err(e) => {
            eprintln!("skipping resource GPU test: no offscreen adapter ({e})");
            None
        }
    }
}

/// A renderer and an engine that has never heard of it.
fn started() -> Option<(Renderer, ResourceHost)> {
    Some((device()?, ResourceHost::unlimited()))
}

/// Register an image and give it content synchronously, so no worker timing is part of what is being tested.
fn image(host: &mut ResourceHost, rgb: [u8; 3]) -> ResourceHandle {
    let id = host.register(ResourceKind::Image);
    host.store_image(id, fill(rgb), None, 64).expect("retained");
    id
}

fn state(host: &ResourceHost, id: ResourceHandle) -> ResourceState {
    host.state(id).expect("the handle is still live")
}

#[test]
fn one_content_is_one_texture_however_many_resources_draw_it() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let b = image(&mut host, RED);
    assert_eq!(
        host.canonical(b),
        Some(a),
        "identical bytes are one sharing group"
    );

    let report = renderer.sync_resources(&mut host);
    assert_eq!(
        (report.uploads, report.reuses),
        (1, 1),
        "one upload and one free attach: {report:?}"
    );
    assert_eq!(
        (report.objects, report.releases, report.deferred),
        (1, 0, 0)
    );
    assert_eq!(report.bytes_held, TEXTURE, "one 8×8 RGBA8 texture exists");
    assert_eq!(
        renderer.device_stats().gpu_resources,
        1,
        "and the renderer agrees"
    );

    let images = renderer.resource_images(&host);
    assert_eq!(images.len(), 2, "both resources are drawable");
    assert_eq!(
        images[&a.pack()],
        images[&b.pack()],
        "and they sample the same texture"
    );
    let stats = host.stats(renderer.device_stats());
    assert_eq!(
        stats.estimated_gpu_bytes, TEXTURE,
        "one texture is charged once, not twice"
    );
    assert_eq!(stats.pending_uploads, 0);
}

#[test]
fn a_frame_with_nothing_new_changes_nothing_on_the_device() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    image(&mut host, RED);
    image(&mut host, BLUE);
    let first = renderer.sync_resources(&mut host);
    assert_eq!(first.uploads, 2);

    let second = renderer.sync_resources(&mut host);
    assert!(
        second.is_idle(),
        "a quiet frame must not touch the device: {second:?}"
    );
    assert_eq!(
        second.offered, 0,
        "nothing is queued: both resources are Ready"
    );
    let stats = renderer.resource_stats();
    assert_eq!(
        (stats.uploads, stats.reuses, stats.releases),
        (2, 0, 0),
        "the cumulative totals did not move"
    );
}

#[test]
fn replacing_content_uploads_new_pixels_and_frees_the_old_texture() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let first = renderer.sync_resources(&mut host);
    assert_eq!(
        (first.uploads, first.objects, first.bytes_held),
        (1, 1, TEXTURE)
    );
    let before = renderer.image_of_resource(a.pack()).expect("realized");

    host.store_image(a, fill(BLUE), None, 64).expect("replaced");
    assert_eq!(
        state(&host, a),
        ResourceState::Decoded,
        "the stale realization was given up, not trusted"
    );
    assert_eq!(
        host.version(a),
        Some(2),
        "the version tells the render caches these pixels changed"
    );

    let second = renderer.sync_resources(&mut host);
    assert_eq!(
        (second.releases, second.uploads, second.objects),
        (1, 1, 1),
        "the old texture is gone and exactly one new one exists: {second:?}"
    );
    let after = renderer.image_of_resource(a.pack()).expect("re-realized");
    assert_ne!(before, after, "new bytes, new device object");
    assert_eq!(
        host.stats(renderer.device_stats()).estimated_gpu_bytes,
        TEXTURE,
        "and the device holds one texture's worth, not two"
    );
}

#[test]
fn a_charge_hands_over_to_the_resource_that_keeps_drawing() {
    let Some(mut renderer) = device() else {
        return;
    };
    // No device room at all: the plan will release realizations while keeping every CPU copy.
    let mut host = ResourceHost::with_memory(
        MemoryBudget {
            max_gpu_bytes: 0,
            ..MemoryBudget::UNBOUNDED
        },
        AssetBudget::UNBOUNDED,
        EvictionPolicy::LeastRecentlyUsed,
    );
    let owner = image(&mut host, RED);
    let mate = image(&mut host, RED);
    renderer.sync_resources(&mut host);
    let shared = renderer
        .image_of_resource(mate.pack())
        .expect("the mate draws the owner's texture");
    assert_eq!(
        host.stats(renderer.device_stats()).estimated_gpu_bytes,
        TEXTURE
    );

    assert_eq!(host.evict_to_fit(), 0, "no CPU copy was released");
    assert_eq!(state(&host, owner), ResourceState::Decoded);
    assert_eq!(state(&host, mate), ResourceState::Ready);

    let report = renderer.sync_resources(&mut host);
    assert_eq!(
        (report.releases, report.uploads),
        (0, 0),
        "the object outlives the resource that made it: {report:?}"
    );
    assert_eq!(
        report.charges_moved, 1,
        "but the registry charge moved to what is still drawing"
    );
    assert_eq!(report.objects, 1);
    assert_eq!(
        renderer.image_of_resource(mate.pack()),
        Some(shared),
        "an eviction must never break a live draw"
    );
    let stats = host.stats(renderer.device_stats());
    assert_eq!(stats.estimated_gpu_bytes, TEXTURE, "still one real texture");
    assert_eq!(stats.device_charges_moved, 1);
}

#[test]
fn the_frame_budget_defers_what_does_not_fit() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let ids: Vec<ResourceHandle> = [RED, GREEN, BLUE]
        .iter()
        .map(|&rgb| image(&mut host, rgb))
        .collect();

    renderer.set_gpu_budget(GpuBudget {
        uploads_per_frame: 1,
        ..GpuBudget::default()
    });
    let first = renderer.sync_resources(&mut host);
    assert_eq!(first.offered, 3, "three images are decoded and queued");
    assert_eq!(
        (first.uploads, first.deferred, first.objects),
        (1, 2, 1),
        "one texture per frame: {first:?}"
    );
    for id in &ids[1..] {
        assert_eq!(
            state(&host, *id),
            ResourceState::Decoded,
            "deferred is not failed: the content is intact and the next frame retries"
        );
    }
    assert_eq!(renderer.device_stats().pending_uploads, 2);

    renderer.set_gpu_budget(GpuBudget::default());
    let second = renderer.sync_resources(&mut host);
    assert_eq!((second.uploads, second.deferred), (2, 0));
    assert_eq!(host.handles_in(ResourceState::Ready).len(), 3);
    assert_eq!(
        renderer.resource_stats().deferred,
        2,
        "the waits are still reported"
    );
}

#[test]
fn the_device_ceiling_refuses_a_texture_that_would_not_fit() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    image(&mut host, RED);
    image(&mut host, BLUE);
    renderer.set_gpu_budget(GpuBudget {
        uploads_per_frame: 8,
        max_device_bytes: TEXTURE,
    });

    let report = renderer.sync_resources(&mut host);
    assert_eq!(
        (report.uploads, report.deferred, report.bytes_held),
        (1, 1, TEXTURE),
        "the ceiling is honoured, not exceeded: {report:?}"
    );
    assert_eq!(renderer.device_stats().gpu_resources, 1);
}

#[test]
fn an_unregistered_resource_frees_its_texture_and_leaves_its_neighbour() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let b = image(&mut host, RED);
    let c = image(&mut host, BLUE);
    renderer.sync_resources(&mut host);
    assert_eq!(renderer.resource_stats().objects, 2, "red once, blue once");
    let shared = renderer.image_of_resource(a.pack()).expect("red");
    assert_eq!(renderer.image_of_resource(b.pack()), Some(shared));
    let separate = renderer.image_of_resource(c.pack()).expect("blue");
    assert_eq!(
        host.stats(renderer.device_stats()).estimated_gpu_bytes,
        2 * TEXTURE
    );

    // A follower carries no charge, so releasing it queues nothing: the store must notice the identity is gone on
    // its own, or a texture would stay registered against a resource that no longer exists.
    host.unregister(b).expect("b was live");
    let report = renderer.sync_resources(&mut host);
    assert_eq!(
        report.releases, 0,
        "nothing was charged to it, so nothing was freed: {report:?}"
    );
    assert_eq!(report.objects, 2);
    assert_eq!(report.charges_moved, 0, "the creator never lost its charge");
    assert_eq!(renderer.device_stats().gpu_resources, 2);
    assert_eq!(
        renderer.image_of_resource(a.pack()),
        Some(shared),
        "the group's remaining member keeps drawing the same pixels"
    );

    // The charged member of the same group going away is the object's last user, so the texture really dies.
    host.unregister(a).expect("a was live");
    let report = renderer.sync_resources(&mut host);
    assert_eq!(
        report.releases, 1,
        "the queued release destroyed the texture"
    );
    assert_eq!(report.objects, 1);
    assert!(
        renderer.image_of_resource(a.pack()).is_none(),
        "a dead identity draws nothing"
    );
    assert_eq!(renderer.image_of_resource(c.pack()), Some(separate));
    assert_eq!(
        host.stats(renderer.device_stats()).estimated_gpu_bytes,
        TEXTURE
    );
}

#[test]
fn the_engine_textures_are_what_the_frame_paints() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let b = image(&mut host, BLUE);

    let mut scene = Scene::new();
    let root = scene.root();
    scene
        .update_size(root, Size::new(SIZE.0 as f32, SIZE.1 as f32))
        .expect("root resizes");
    scene
        .add(
            NodeKind::Image { resource: a.pack() },
            VisualState::at(Vec2::new(8.0, 8.0), Size::new(24.0, 24.0)),
        )
        .expect("first image");
    scene
        .add(
            NodeKind::Image { resource: b.pack() },
            VisualState::at(Vec2::new(40.0, 16.0), Size::new(16.0, 16.0)),
        )
        .expect("second image");

    renderer.sync_resources(&mut host);
    renderer.set_incremental(true);
    let mut pipe = IncrementalPipeline::new(IncrementalConfig {
        merge: MergeConfig {
            gap: 0,
            blowup: 1.0,
            max_regions: 64,
        },
        scheduler: SchedulerConfig {
            full_redraw_fraction: 0.9,
            max_regions: 32,
        },
        scale: 1.0,
        cache_budget: 1 << 20,
    });
    let images = renderer.resource_images(&host);
    let outcome = pipe
        .render(&mut renderer, &scene.snapshot(), &images)
        .expect("first frame");
    assert_eq!(outcome.report.work, GpuWork::Full);
    let painted = renderer.read_target_pixels().expect("readback");
    assert_eq!(
        painted.pixel(20, 20),
        [255, 0, 0, 255],
        "the engine's texture, not a placeholder, is on screen"
    );
    assert_eq!(painted.pixel(48, 24), [0, 0, 255, 255]);

    // Replace `a`'s content and let the engine have its way with the device again.
    host.store_image(a, fill(GREEN), None, 64)
        .expect("replaced");
    let report = renderer.sync_resources(&mut host);
    assert_eq!((report.releases, report.uploads), (1, 1));
    let images: std::collections::HashMap<_, ImageHandle> = renderer.resource_images(&host);
    let outcome = pipe
        .render(&mut renderer, &scene.snapshot(), &images)
        .expect("second frame");
    // §16: nothing in the scene changed, and yet the frame knows. The engine's version bump reached the change
    // report on its own, so the scheduler repaired one node's box rather than the whole target.
    assert_eq!(
        outcome.resource_damage, 1,
        "the image node, and only it, was damaged by the version"
    );
    assert_eq!(
        outcome.report.work,
        GpuWork::Partial { regions: 1 },
        "a replacement costs its own region, not a full repaint"
    );
    assert_eq!(outcome.batches_built, 1);
    assert_eq!(
        outcome.batches_kept, 2,
        "the root and the other image carried over"
    );
    let repainted = renderer.read_target_pixels().expect("readback");
    assert_eq!(
        repainted.pixel(20, 20),
        [0, 255, 0, 255],
        "new content is on screen"
    );
    assert_eq!(
        repainted.pixel(48, 24),
        [0, 0, 255, 255],
        "and its neighbour is untouched"
    );
}

#[test]
fn a_lost_device_is_forgotten_not_touched_and_textures_come_back() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    renderer.sync_resources(&mut host);
    let lost = renderer.image_of_resource(a.pack()).expect("realized");

    assert_eq!(renderer.forget_resources(), 1, "one record was held");
    assert_eq!(renderer.resource_stats().objects, 0);
    assert!(
        renderer.image_of_resource(a.pack()).is_none(),
        "nothing may be drawn from a device that is gone"
    );

    assert_eq!(host.device_lost(), 1);
    assert_eq!(state(&host, a), ResourceState::Decoded);
    assert!(host.has_content(a), "CPU bytes survive the device");
    assert_eq!(host.version(a), Some(1), "the content did not change");

    let back = renderer.sync_resources(&mut host);
    assert_eq!(
        (back.uploads, back.objects),
        (1, 1),
        "rebuilt, not resurrected"
    );
    assert_ne!(
        renderer.image_of_resource(a.pack()),
        Some(lost),
        "the dead object's handle is never handed out again"
    );
    assert_eq!(
        host.stats(renderer.device_stats()).estimated_gpu_bytes,
        TEXTURE
    );
}
