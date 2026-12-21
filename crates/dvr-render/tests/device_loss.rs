//! Milestone 6 §15: the device-loss boundary, run against a device that has really been destroyed.
//!
//! `resource_gpu.rs` tests the narrow claim — forget the records, and the textures come back. What is tested *here*
//! is the whole boundary, with a `wgpu` device that has actually died: the renderer must *notice* (wgpu's lost
//! callback, which fires during the next poll), must refuse to draw on what is gone, must give up every texture and
//! every cached batch without touching a dead device, must keep every logical resource with its version and its CPU
//! bytes, and must then paint the *same pixels* from a new device under handles that were never issued before.
//!
//! Recovery is deliberately not automatic: wgpu cannot promise that a lost device can be replaced under a live
//! surface, so the caller drives [`Renderer::recover_device`] and gets an error rather than a half-built renderer
//! when no suitable device exists. The one failure that cannot be exercised offscreen — a replacement adapter that
//! cannot present this window's format — is checked before anything is mutated, precisely so that the fallback is a
//! window rebuild rather than a broken renderer.
//!
//! Every test runs offscreen and is skipped with a printed reason when this machine has no usable adapter (or, for
//! the text test, no font to read).

use std::path::Path;

use dvr_core::{Color, Corners, Error, Size, Vec2};
use dvr_render::{
    AssetOrigin, DeviceLossReport, GpuWork, IncrementalConfig, IncrementalPipeline, MergeConfig,
    Pixels, Renderer, ResourceHandle, ResourceHost, ResourceKind, ResourceState, SchedulerConfig,
};
use dvr_resource::DecodedImage;
use dvr_scene::{NodeKind, Scene, VisualState};

const SIZE: (u32, u32) = (64, 64);
const EDGE: u32 = 8;
/// The glyph atlas is 1024×1024 R8, and a recovery pushes all of it onto the new texture.
const ATLAS_ROWS: u64 = 1024;
/// What the engine charges for one realized 8×8 RGBA8 image: mip-0 bytes with rows padded to 256
/// (`DecodedImage::gpu_bytes`), which is the unit every figure below is stated in.
const TEXTURE: u64 = 2048;

const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const GREEN: [u8; 3] = [0, 255, 0];
const BG: Color = Color::rgb8(12, 24, 48);

fn fill(rgb: [u8; 3]) -> DecodedImage {
    let mut pixels = Vec::with_capacity((EDGE * EDGE * 4) as usize);
    for _ in 0..EDGE * EDGE {
        pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    DecodedImage::new(EDGE, EDGE, pixels).expect("extent matches buffer")
}

/// A PNG for the application's own upload path, which decodes bytes instead of taking a decoded image.
fn png(rgb: [u8; 3]) -> Vec<u8> {
    let mut rgba = Vec::new();
    for _ in 0..16 {
        rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    dvr_resource::encode_png(4, 4, rgba).expect("a 4×4 PNG encodes")
}

/// An offscreen renderer, or `None` with a printed reason when this machine cannot bring one up.
fn device() -> Option<Renderer> {
    match Renderer::new_headless(SIZE, BG) {
        Ok(renderer) => Some(renderer),
        Err(e) => {
            eprintln!("skipping device-loss test: no offscreen adapter ({e})");
            None
        }
    }
}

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

/// A face this machine ships: the file it came from, and the bytes read off it.
struct Face {
    path: std::path::PathBuf,
    bytes: Vec<u8>,
}

fn faces() -> Vec<Face> {
    [
        "segoeui.ttf",
        "arial.ttf",
        "tahoma.ttf",
        "verdana.ttf",
        "georgia.ttf",
        "times.ttf",
    ]
    .iter()
    .map(|name| Path::new("C:\\Windows\\Fonts").join(name))
    .filter_map(|path| std::fs::read(&path).ok().map(|bytes| Face { path, bytes }))
    .collect()
}

/// A font resource as a loader leaves it: retained bytes plus the origin they came from, because a CPU copy with
/// no source to re-read is one the engine is not allowed to drop.
fn font_resource(host: &mut ResourceHost, face: &Face) -> ResourceHandle {
    let id = host.register(ResourceKind::Font);
    host.store_font(
        id,
        face.bytes.clone(),
        Some(AssetOrigin::path(face.path.display().to_string())),
    )
    .expect("the font is retained");
    id
}

/// A scene that reaches three of the four pipelines: a background, two engine images and a rounded card on top.
/// The images sit at `(8, 8)` and `(40, 16)`, so `pixel(20, 20)` and `pixel(48, 24)` name their interiors.
fn scene(a: ResourceHandle, c: ResourceHandle) -> Scene {
    let mut scene = Scene::new();
    let root = scene.root();
    scene
        .update_size(root, Size::new(SIZE.0 as f32, SIZE.1 as f32))
        .expect("root resizes");
    scene
        .add(
            NodeKind::Rectangle { color: BG },
            VisualState::at(Vec2::ZERO, Size::new(SIZE.0 as f32, SIZE.1 as f32)),
        )
        .expect("background");
    scene
        .add(
            NodeKind::Image { resource: a.pack() },
            VisualState::at(Vec2::new(8.0, 8.0), Size::new(24.0, 24.0)),
        )
        .expect("first image");
    scene
        .add(
            NodeKind::Image { resource: c.pack() },
            VisualState::at(Vec2::new(40.0, 16.0), Size::new(16.0, 16.0)),
        )
        .expect("second image");
    scene
        .add(
            NodeKind::RoundedRectangle {
                color: Color::rgb8(255, 255, 0),
                corners: Corners::uniform(6.0),
            },
            VisualState::at(Vec2::new(20.0, 40.0), Size::new(24.0, 16.0)),
        )
        .expect("card");
    scene
}

/// A background plus one run of text, which is what the glyph atlas is tested against.
fn text_scene(font: u32, text: &str) -> Scene {
    let mut scene = Scene::new();
    let root = scene.root();
    scene
        .update_size(root, Size::new(SIZE.0 as f32, SIZE.1 as f32))
        .expect("root resizes");
    scene
        .add(
            NodeKind::Rectangle { color: BG },
            VisualState::at(Vec2::ZERO, Size::new(SIZE.0 as f32, SIZE.1 as f32)),
        )
        .expect("background");
    scene
        .add(
            NodeKind::Text {
                font,
                text: text.to_string(),
                size: 20.0,
                color: Color::WHITE,
            },
            VisualState::at(Vec2::new(4.0, 6.0), Size::new(SIZE.0 as f32 - 8.0, 30.0)),
        )
        .expect("a text node");
    scene
}

fn pipeline() -> IncrementalPipeline {
    IncrementalPipeline::new(IncrementalConfig {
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
    })
}

/// One incremental frame, and the bytes it left in the target.
fn paint(
    renderer: &mut Renderer,
    pipe: &mut IncrementalPipeline,
    scene: &Scene,
    host: &ResourceHost,
) -> Pixels {
    let images = renderer.resource_images(host);
    pipe.render(renderer, &scene.snapshot(), &images)
        .expect("a frame");
    renderer.read_target_pixels().expect("readback")
}

/// Kill the device the way a driver reset does, then give wgpu the chance to say so: the lost callback runs during
/// the next maintain, which is exactly what [`Renderer::wait_gpu`] performs.
fn destroy(renderer: &Renderer) {
    renderer.device().destroy();
    renderer.wait_gpu();
}

/// Non-background texels in a readback: what the text pipeline actually put on screen.
fn inked(pixels: &Pixels) -> usize {
    pixels
        .data
        .chunks_exact(4)
        .filter(|px| px[0] | px[1] | px[2] != 0)
        .count()
}

#[test]
fn a_destroyed_device_is_caught_and_every_draw_path_refuses_it() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let c = image(&mut host, BLUE);
    let s = scene(a, c);
    renderer.sync_resources(&mut host);
    renderer
        .upload_image(&png(GREEN))
        .expect("an application texture");
    let mut pipe = pipeline();
    let painted = paint(&mut renderer, &mut pipe, &s, &host);
    assert_eq!(
        painted.pixel(20, 20),
        [255, 0, 0, 255],
        "the scene really was drawn"
    );
    assert_eq!(renderer.device_generation(), 1, "one device so far");
    assert!(!renderer.is_device_lost());
    assert_eq!(
        renderer.device_stats().gpu_resources,
        3,
        "two realized, one uploaded"
    );

    destroy(&renderer);
    assert!(
        renderer.is_device_lost(),
        "wgpu's lost callback ran during the poll"
    );

    // Nothing may be built on a dead device. An error is honest; a texture handle for a device that cannot have
    // one is a lie the frame would discover later.
    let e = renderer
        .upload_image(&png(GREEN))
        .expect_err("uploads refuse a lost device");
    assert!(matches!(e, Error::Device(_)), "{e:?}");
    assert!(
        matches!(renderer.present(), Err(Error::Device(_))),
        "the whole-frame path refuses too"
    );
    assert!(
        matches!(renderer.read_target_pixels(), Err(Error::Device(_))),
        "and so does the readback, rather than returning the dead target's bytes"
    );
    let images = renderer.resource_images(&host);
    let snapshot = s.snapshot();
    assert!(
        matches!(
            pipe.render(&mut renderer, &snapshot, &images),
            Err(Error::Device(_))
        ),
        "the incremental pipeline cannot patch a target that is gone"
    );

    // The resource sync creates nothing, and says so: no upload is counted for a device that has none.
    let report = renderer.sync_resources(&mut host);
    assert!(report.is_idle(), "no device work was claimed: {report:?}");
    assert_eq!(
        (
            report.uploads,
            report.reuses,
            report.releases,
            report.deferred
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(
        report.objects, 2,
        "but the records it still names are reported, not hidden"
    );
    assert!(
        renderer.image_of_resource(a.pack()).is_some(),
        "which is why the boundary has to be run: a stale handle is still handed out until it is"
    );

    // The engine has heard nothing yet — a loss is not a change to what an asset *is*.
    assert_eq!(state(&host, a), ResourceState::Ready);
    assert!(host.has_content(a));
    assert_eq!(host.version(a), Some(1), "the content did not change");
    assert_eq!(host.version(c), Some(1));
}

#[test]
fn the_loss_boundary_drops_every_device_object_and_keeps_every_resource() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    // Three resources, two textures: `a` and `b` are the same bytes, so they share one object.
    let a = image(&mut host, RED);
    let b = image(&mut host, RED);
    let c = image(&mut host, BLUE);
    renderer.sync_resources(&mut host);
    renderer
        .upload_image(&png(GREEN))
        .expect("an application texture");
    assert_eq!(
        host.sync_versions().len(),
        3,
        "the version record starts empty"
    );
    assert!(host.sync_versions().is_empty(), "and is quiet once synced");

    let mut pipe = pipeline();
    let s = scene(a, c);
    paint(&mut renderer, &mut pipe, &s, &host);
    let releases = renderer.resource_stats().releases;
    destroy(&renderer);

    let report = renderer.handle_device_loss(&mut host);
    assert_eq!(
        report.textures, 3,
        "every texture of the dead device was given up: {report:?}"
    );
    assert_eq!(
        report.resources, 3,
        "and every realized resource went back to CPU-only"
    );
    assert!(
        report.batches > 0,
        "the cached batches recorded the dead device's geometry"
    );
    assert_eq!(report.glyphs_retained, 0, "this scene draws no text");

    assert_eq!(
        renderer.device_stats().gpu_resources,
        0,
        "nothing is claimed on the device side any more"
    );
    assert_eq!(renderer.resource_stats().objects, 0);
    assert_eq!(renderer.resource_stats().bytes_held, 0);
    assert_eq!(
        renderer.resource_stats().releases,
        releases,
        "the driver destroyed them with the device; we destroyed nothing"
    );
    assert!(renderer.image_of_resource(a.pack()).is_none());
    assert!(
        renderer.resource_images(&host).is_empty(),
        "so a frame loop recording images has nothing to sample"
    );
    assert!(
        !renderer.target_valid(),
        "and no cached pixels for it to patch"
    );
    assert_eq!(
        renderer.device_generation(),
        1,
        "a loss is not yet a new device"
    );
    assert!(renderer.is_device_lost(), "and the refusal still stands");

    // The logical side is untouched, which is the entire point of the boundary.
    assert_eq!(host.handles().len(), 3);
    for id in [a, b, c] {
        assert!(
            host.is_live(id),
            "the handle the scene holds is still valid"
        );
        assert_eq!(state(&host, id), ResourceState::Decoded);
        assert!(host.has_content(id), "CPU bytes outlive the device");
        assert_eq!(host.version(id), Some(1), "and so does its version");
    }
    assert_eq!(
        host.canonical(b),
        Some(a),
        "content sharing was never a device-side property, so it survives"
    );
    assert_eq!(
        host.stats(renderer.device_stats()).estimated_gpu_bytes,
        0,
        "and the engine's own total agrees that nothing is held"
    );

    // The version *record* was cleared: this is how the M5 caches learn that everything they hold is suspect.
    let changed = host.sync_versions();
    assert_eq!(changed.len(), 3, "every live resource changed: {changed:?}");
    assert!(
        host.sync_versions().is_empty(),
        "reported once, not every frame"
    );

    // Idempotent, so a frame loop may call it on every frame it notices the loss.
    assert_eq!(
        renderer.handle_device_loss(&mut host),
        DeviceLossReport::default()
    );
}

#[test]
fn a_recovered_device_repaints_the_same_pixels_from_new_objects() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let c = image(&mut host, BLUE);
    let s = scene(a, c);
    renderer.sync_resources(&mut host);
    let mut pipe = pipeline();
    let first = paint(&mut renderer, &mut pipe, &s, &host);
    let old = renderer.image_of_resource(a.pack()).expect("realized");
    let uploads = renderer.device_stats().uploads;
    destroy(&renderer);

    let report = renderer
        .recover_device(&mut host)
        .expect("this machine can make a second device");
    assert_eq!(
        report.textures, 2,
        "the dead device's textures were given up first: {report:?}"
    );
    assert_eq!(renderer.device_generation(), 2);
    assert!(
        !renderer.is_device_lost(),
        "the boundary is closed on the far side"
    );
    assert!(
        renderer.image_of_resource(a.pack()).is_none(),
        "a recovery creates no textures by itself"
    );
    assert_eq!(renderer.device_stats().gpu_resources, 0);

    let back = renderer.sync_resources(&mut host);
    assert_eq!(
        (back.uploads, back.reuses, back.objects),
        (2, 0, 2),
        "re-created from the retained bytes, not resurrected: {back:?}"
    );
    assert_eq!(back.bytes_held, 2 * TEXTURE);
    let fresh = renderer
        .image_of_resource(a.pack())
        .expect("realized again");
    assert_ne!(
        fresh, old,
        "the dead device's handle is never handed out twice"
    );
    assert_eq!(
        renderer.device_stats().uploads,
        uploads + 2,
        "two textures really were made on the new device"
    );
    assert_eq!(state(&host, a), ResourceState::Ready);
    assert_eq!(
        host.version(a),
        Some(1),
        "and still the same content throughout"
    );

    // The frame the recovery owes: nothing can be patched, because the pixels it would patch are gone.
    let images = renderer.resource_images(&host);
    let outcome = pipe
        .render(&mut renderer, &s.snapshot(), &images)
        .expect("the post-recovery frame");
    assert_eq!(
        outcome.report.work,
        GpuWork::Full,
        "a device that is gone has no reusable pixels"
    );
    let second = renderer.read_target_pixels().expect("readback");
    assert_eq!(
        first, second,
        "the same scene paints the same bytes on the second device"
    );
    assert_eq!(
        host.stats(renderer.device_stats()).estimated_gpu_bytes,
        2 * TEXTURE
    );
}

#[test]
fn a_change_made_while_the_device_is_gone_is_what_the_new_device_paints() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let c = image(&mut host, BLUE);
    let s = scene(a, c);
    renderer.sync_resources(&mut host);
    let mut pipe = pipeline();
    let first = paint(&mut renderer, &mut pipe, &s, &host);
    assert_eq!(first.pixel(20, 20), [255, 0, 0, 255]);
    destroy(&renderer);

    // The application keeps working with no device to draw on: the engine's own rules are unchanged by that.
    host.store_image(a, fill(GREEN), None, 64)
        .expect("replaced");
    assert_eq!(
        host.version(a),
        Some(2),
        "content moved, so the version moved"
    );
    assert_eq!(state(&host, a), ResourceState::Decoded);
    assert_eq!(host.version(c), Some(1), "its neighbour did not move");
    let waiting = renderer.sync_resources(&mut host);
    assert!(
        waiting.is_idle(),
        "and the new work waits, uncounted: {waiting:?}"
    );

    let report = renderer
        .recover_device(&mut host)
        .expect("this machine can make a second device");
    assert_eq!(
        report.resources, 1,
        "only the resource still claiming a texture was pulled back: {report:?}"
    );

    let back = renderer.sync_resources(&mut host);
    assert_eq!(
        (back.uploads, back.objects, back.releases),
        (2, 2, 0),
        "both were made new; the old ones were never destroyed through us: {back:?}"
    );
    assert_eq!(
        host.releases_queued(),
        0,
        "and the queued release was honoured"
    );

    let second = paint(&mut renderer, &mut pipe, &s, &host);
    assert_eq!(
        second.pixel(20, 20),
        [0, 255, 0, 255],
        "the change made while lost is what the new device shows"
    );
    assert_eq!(second.pixel(48, 24), [0, 0, 255, 255]);
    assert_ne!(first, second);
}

#[test]
fn the_boundary_can_be_crossed_twice() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let c = image(&mut host, BLUE);
    let s = scene(a, c);
    renderer.sync_resources(&mut host);
    let mut pipe = pipeline();
    let first = paint(&mut renderer, &mut pipe, &s, &host);
    let gen1 = renderer.image_of_resource(a.pack()).expect("gen 1");

    destroy(&renderer);
    renderer
        .recover_device(&mut host)
        .expect("the first recovery");
    let second_sync = renderer.sync_resources(&mut host);
    assert_eq!((second_sync.uploads, second_sync.objects), (2, 2));
    let gen2 = renderer.image_of_resource(a.pack()).expect("gen 2");
    assert_ne!(gen2, gen1);
    let painted = paint(&mut renderer, &mut pipe, &s, &host);
    assert_eq!(first, painted, "and it still paints the same pixels");

    // The replacement device is watched exactly as closely as the first one was.
    destroy(&renderer);
    assert!(
        renderer.is_device_lost(),
        "the lost callback was installed on the new device too"
    );
    renderer
        .recover_device(&mut host)
        .expect("the second recovery");
    assert_eq!(renderer.device_generation(), 3);
    let third_sync = renderer.sync_resources(&mut host);
    assert_eq!((third_sync.uploads, third_sync.objects), (2, 2));
    let gen3 = renderer.image_of_resource(a.pack()).expect("gen 3");
    assert_ne!(gen3, gen2, "three devices, three sets of objects");
    assert_ne!(gen3, gen1);
    let third = paint(&mut renderer, &mut pipe, &s, &host);
    assert_eq!(first, third, "the scene survived two device losses");
    assert_eq!(host.handles().len(), 2, "and never needed new identities");
}

#[test]
fn the_glyph_cache_carries_text_across_the_boundary_without_remaking_it() {
    let Some(mut renderer) = device() else {
        return;
    };
    let Some(face) = faces().into_iter().next() else {
        eprintln!("skipping device-loss text test: no system font on this machine");
        return;
    };
    let mut host = ResourceHost::unlimited();
    let font = font_resource(&mut host, &face);
    let face = renderer
        .font_of(&host, font)
        .expect("a valid font becomes a face");
    let s = text_scene(face, "Reno");

    let mut pipe = pipeline();
    let first = paint(&mut renderer, &mut pipe, &s, &host);
    assert!(inked(&first) > 0, "the text was drawn");
    let before = renderer.glyph_stats();
    assert!(
        before.rasterized > 0 && before.cached > 0,
        "and it cost a rasterization: {before:?}"
    );

    destroy(&renderer);
    let report = renderer.handle_device_loss(&mut host);
    assert_eq!(
        report.glyphs_retained, before.cached,
        "the CPU mirror is the durable form of an atlas, so nothing was dropped"
    );
    renderer
        .recover_device(&mut host)
        .expect("this machine can make a second device");

    // Faces are CPU state, so the device never owned them: the sync has nothing to notice.
    let synced = renderer.sync_fonts(&host);
    assert_eq!(
        (synced.replaced, synced.released, synced.failed),
        (0, 0, 0),
        "the same face is still valid: {synced:?}"
    );
    assert_eq!(
        renderer.font_of(&host, font),
        Some(face),
        "and it is still the same index"
    );

    let images = renderer.resource_images(&host);
    pipe.render(&mut renderer, &s.snapshot(), &images)
        .expect("the post-recovery frame");
    let second = renderer.read_target_pixels().expect("readback");
    let after = renderer.glyph_stats();
    assert_eq!(
        after.rasterized, before.rasterized,
        "a recovered device re-uploads glyphs, it does not re-make them"
    );
    assert_eq!(after.cached, before.cached, "no glyph was lost");
    assert_eq!(after.compactions, before.compactions, "and none was moved");
    assert!(
        after.hits > before.hits,
        "the frame was answered from the cache: {after:?}"
    );
    assert!(
        after.rows_uploaded >= before.rows_uploaded + ATLAS_ROWS,
        "the whole atlas was pushed onto the new texture: {before:?} -> {after:?}"
    );
    assert_eq!(
        after.cpu_bytes, before.cpu_bytes,
        "the mirror itself was never reallocated"
    );
    assert_eq!(first, second, "and the text lands in the same places");
}
