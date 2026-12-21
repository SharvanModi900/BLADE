//! Milestone 6 §16: the resource engine's changes reach M5 change detection, and pay through it.
//!
//! The requirement being tested is a coupling, not a feature: an asset whose content is replaced under a handle the
//! scene already names changes *nothing* the scene diff can see — same node, same identity, same version, same box —
//! and yet the pixels on screen are stale. M5 owns invalidation, so the resource system must not invent its own
//! repaint: it reports what moved, that report is folded into the frame's [`dvr_render::FrameChange`] before the
//! scheduler is consulted, and from then on the ordinary rules decide. Every test here therefore asserts three
//! things: that a resource change costs *its own* region, that it is paid exactly once, and that the numbers the
//! frame reports (`resource_damage`, `batches_built`, the work the GPU said it did) agree about what happened.
//!
//! The four paths covered are the four the milestone names: an image content update, a font update, GPU resource
//! recreation and resource eviction — plus the two whole-frame paths, which cache nothing and so owe no damage.
//!
//! Every test runs offscreen and is skipped with a printed reason when this machine has no usable adapter (or, for
//! the font test, no two fonts to swap between).

use std::path::Path;

use dvr_core::{Color, Size, Vec2};
use dvr_render::{
    AssetOrigin, FrameOutcome, GpuBudget, GpuWork, IncrementalConfig, IncrementalPipeline,
    MergeConfig, PlanKind, Renderer, ResourceHandle, ResourceHost, ResourceKind, ResourceState,
    SchedulerConfig,
};
use dvr_resource::DecodedImage;
use dvr_scene::{NodeKind, Scene, VisualState};

const SIZE: (u32, u32) = (64, 64);
const EDGE: u32 = 8;

const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const GREEN: [u8; 3] = [0, 255, 0];
const BG: Color = Color::rgb8(12, 24, 48);
/// What [`BG`] reaches the target as: the offscreen format is non-sRGB `Rgba8Unorm`, so authored bytes are stored bytes.
const BG_PIXEL: [u8; 4] = [12, 24, 48, 255];

/// The image node's box, which is the region a replacement of that image must cost.
const A_BOX: (f32, f32, f32, f32) = (8.0, 8.0, 24.0, 24.0);
const A_AT: (u32, u32) = (20, 20);
const B_BOX: (f32, f32, f32, f32) = (40.0, 16.0, 16.0, 16.0);
const B_AT: (u32, u32) = (48, 24);

fn fill(rgb: [u8; 3]) -> DecodedImage {
    let mut pixels = Vec::with_capacity((EDGE * EDGE * 4) as usize);
    for _ in 0..EDGE * EDGE {
        pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    DecodedImage::new(EDGE, EDGE, pixels).expect("extent matches buffer")
}

/// An offscreen renderer, or `None` with a printed reason when this machine cannot bring one up.
fn device() -> Option<Renderer> {
    match Renderer::new_headless(SIZE, BG) {
        Ok(renderer) => Some(renderer),
        Err(e) => {
            eprintln!("skipping resource-damage test: no offscreen adapter ({e})");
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

/// A face this machine ships: the file it came from and the bytes read off it.
struct Face {
    path: std::path::PathBuf,
    bytes: Vec<u8>,
}

/// Two distinct faces, so a font *update* is a real replacement rather than a re-read of the same bytes.
fn two_faces() -> Option<(Face, Face)> {
    let mut faces = [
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
    .take(2)
    .collect::<Vec<_>>();
    if faces.len() < 2 {
        return None;
    }
    let second = faces.pop().expect("two faces");
    let first = faces.pop().expect("two faces");
    Some((first, second))
}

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

/// A background plus two images, so a change to one of them has a neighbour that must not be disturbed.
fn scene(a: ResourceHandle, b: ResourceHandle) -> Scene {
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
            VisualState::at(Vec2::new(A_BOX.0, A_BOX.1), Size::new(A_BOX.2, A_BOX.3)),
        )
        .expect("first image");
    scene
        .add(
            NodeKind::Image { resource: b.pack() },
            VisualState::at(Vec2::new(B_BOX.0, B_BOX.1), Size::new(B_BOX.2, B_BOX.3)),
        )
        .expect("second image");
    scene
}

/// A background, one image and one run of text, which is what a font change is measured against.
fn text_scene(font: u32, image: ResourceHandle) -> Scene {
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
            NodeKind::Image {
                resource: image.pack(),
            },
            VisualState::at(Vec2::new(A_BOX.0, A_BOX.1), Size::new(A_BOX.2, A_BOX.3)),
        )
        .expect("image");
    scene
        .add(
            NodeKind::Text {
                font,
                text: "Ink".into(),
                size: 14.0,
                color: Color::WHITE,
            },
            VisualState::at(Vec2::new(4.0, 40.0), Size::new(56.0, 18.0)),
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

/// One frame, in the order the engine documents: the device work first, then the mapping it produced, then the
/// incremental frame. Nothing here reaches around the pipeline to make a frame look good.
fn frame(
    pipe: &mut IncrementalPipeline,
    renderer: &mut Renderer,
    host: &mut ResourceHost,
    scene: &Scene,
) -> FrameOutcome {
    renderer.sync_resources(host);
    renderer.sync_fonts(host);
    let images = renderer.resource_images(host);
    pipe.render(renderer, &scene.snapshot(), &images)
        .expect("an incremental frame")
}

fn pixel(renderer: &mut Renderer, x: u32, y: u32) -> [u8; 4] {
    renderer.read_target_pixels().expect("readback").pixel(x, y)
}

#[test]
fn a_replaced_image_damages_the_frame_the_scene_diff_cannot_see() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let b = image(&mut host, BLUE);
    let scene = scene(a, b);
    renderer.set_incremental(true);
    let mut pipe = pipeline();

    let first = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(
        first.report.work,
        GpuWork::Full,
        "the first frame has no pixels to patch"
    );
    assert_eq!(pixel(&mut renderer, A_AT.0, A_AT.1), [255, 0, 0, 255]);
    assert_eq!(pixel(&mut renderer, B_AT.0, B_AT.1), [0, 0, 255, 255]);
    assert!(
        renderer.resource_damage().is_clean(),
        "the frame that was given its pixels kept no debt: {:?}",
        renderer.resource_damage()
    );

    // Replace `a`'s bytes. The scene is untouched: the snapshot is byte-identical to the one last frame drew.
    host.store_image(a, fill(GREEN), None, 64)
        .expect("replaced");
    let second = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(
        second.resource_damage, 1,
        "the fold is what caught a change the diff could not"
    );
    assert_eq!(second.plan.kind, PlanKind::Partial);
    assert_eq!(second.stats.nodes_changed, 1);
    assert_eq!(second.stats.nodes_reused, 3);
    assert_eq!(
        second.stats.damaged_area,
        (A_BOX.2 as u64) * (A_BOX.3 as u64),
        "the image's own box, not the surface"
    );
    assert_eq!(second.batches_built, 1);
    assert_eq!(
        second.batches_kept, 3,
        "three batches carried straight over"
    );
    assert_eq!(second.report.work, GpuWork::Partial { regions: 1 });
    assert_eq!(pixel(&mut renderer, A_AT.0, A_AT.1), [0, 255, 0, 255]);
    assert_eq!(
        pixel(&mut renderer, B_AT.0, B_AT.1),
        [0, 0, 255, 255],
        "the neighbour was never part of the decision"
    );

    // Paid once: the following frame has nothing to do, which is the whole point of routing it through M5.
    let third = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(third.resource_damage, 0);
    assert_eq!(third.report.work, GpuWork::NoOp);
    assert_eq!(third.batches_built, 0);
    assert!(renderer.resource_damage().is_clean());
}

#[test]
fn a_change_still_waiting_for_its_upload_keeps_owing_its_damage() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    // No texture may be created this frame, so the engine's versions are ahead of the device.
    renderer.set_gpu_budget(GpuBudget {
        uploads_per_frame: 0,
        ..GpuBudget::default()
    });
    let a = image(&mut host, RED);
    let b = image(&mut host, BLUE);
    let scene = scene(a, b);
    renderer.set_incremental(true);
    let mut pipe = pipeline();

    let first = frame(&mut pipe, &mut renderer, &mut host, &scene);
    let report = renderer.sync_resources(&mut host);
    assert_eq!(
        (report.uploads, report.deferred),
        (0, 2),
        "both tickets refused"
    );
    assert_eq!(first.report.work, GpuWork::Full);
    assert_eq!(
        pixel(&mut renderer, A_AT.0, A_AT.1),
        BG_PIXEL,
        "the background shows because there is genuinely nothing to draw"
    );
    assert_eq!(
        renderer.resource_damage().resources,
        2,
        "and the frame reports that it is still owed"
    );

    let second = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(
        second.resource_damage, 2,
        "a deferred upload is not a frame that needed nothing"
    );
    assert_eq!(second.report.work, GpuWork::Partial { regions: 2 });
    assert_eq!(second.stats.nodes_changed, 2);
    assert_eq!(pixel(&mut renderer, A_AT.0, A_AT.1), BG_PIXEL);

    // Let the engine catch up: the realization and the damage clear in the same frame.
    renderer.set_gpu_budget(GpuBudget::default());
    let third = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(third.resource_damage, 2);
    assert_eq!(third.batches_built, 2);
    assert_eq!(third.report.work, GpuWork::Partial { regions: 2 });
    assert_eq!(pixel(&mut renderer, A_AT.0, A_AT.1), [255, 0, 0, 255]);
    assert_eq!(pixel(&mut renderer, B_AT.0, B_AT.1), [0, 0, 255, 255]);
    assert!(
        renderer.resource_damage().is_clean(),
        "the debt cleared the moment the pixels existed"
    );
    assert_eq!(
        frame(&mut pipe, &mut renderer, &mut host, &scene)
            .report
            .work,
        GpuWork::NoOp,
        "and never came back: a frame that is told it owes nothing draws nothing"
    );
}

#[test]
fn an_evicted_image_damages_the_pixels_that_showed_it_and_the_replacement_does_too() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let b = image(&mut host, BLUE);
    let scene = scene(a, b);
    renderer.set_incremental(true);
    let mut pipe = pipeline();
    let first = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(first.report.work, GpuWork::Full);
    assert_eq!(pixel(&mut renderer, A_AT.0, A_AT.1), [255, 0, 0, 255]);

    // The policy drops `a`'s device copy. Its identity, its bytes and its version all stay exactly as they were, so
    // no version record anywhere reports a change: the only thing that can catch this is the store.
    host.invalidate(a);
    renderer.set_gpu_budget(GpuBudget {
        uploads_per_frame: 0,
        ..GpuBudget::default()
    });
    let report = renderer.sync_resources(&mut host);
    assert_eq!(report.releases, 1, "the texture is really gone");
    assert_eq!(
        host.state(a),
        Some(ResourceState::Decoded),
        "the resource survived its realization"
    );
    assert_eq!(host.version(a), Some(1), "and its version never moved");
    let second = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(
        second.resource_damage, 1,
        "the cached batch naming a destroyed texture was caught"
    );
    assert_eq!(second.stats.nodes_changed, 1);
    assert_eq!(pixel(&mut renderer, A_AT.0, A_AT.1), BG_PIXEL);
    assert_eq!(pixel(&mut renderer, B_AT.0, B_AT.1), [0, 0, 255, 255]);

    // Now the same content comes back — same holder, same version, a brand-new handle. A scene that never noticed
    // the eviction must still notice this, or it would draw an empty box forever.
    renderer.set_gpu_budget(GpuBudget::default());
    let third = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(
        third.resource_damage, 1,
        "a resource that returns under a new handle is a change too"
    );
    assert_eq!(pixel(&mut renderer, A_AT.0, A_AT.1), [255, 0, 0, 255]);
    assert!(renderer.resource_damage().is_clean());
    let fourth = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(
        fourth.report.work,
        GpuWork::NoOp,
        "no render operation still uses the evicted object"
    );
}

#[test]
fn a_dead_asset_damages_the_frame_once_and_leaves_no_debt() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let b = image(&mut host, BLUE);
    let scene = scene(a, b);
    renderer.set_incremental(true);
    let mut pipe = pipeline();
    frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(pixel(&mut renderer, A_AT.0, A_AT.1), [255, 0, 0, 255]);

    // The application retires the resource while the scene still names it.
    host.unregister(a).expect("retired");
    let second = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(
        second.resource_damage, 1,
        "the pixels that showed it are damaged once"
    );
    assert_eq!(second.report.work, GpuWork::Partial { regions: 1 });
    assert_eq!(pixel(&mut renderer, A_AT.0, A_AT.1), BG_PIXEL);
    assert_eq!(
        renderer.resource_damage().resources,
        0,
        "a dead id does not make every later frame dirty"
    );
    let third = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(third.resource_damage, 0);
    assert_eq!(third.report.work, GpuWork::NoOp);
    assert_eq!(pixel(&mut renderer, B_AT.0, B_AT.1), [0, 0, 255, 255]);
}

#[test]
fn a_replaced_font_damages_the_text_that_drew_with_it() {
    let Some((first, second)) = two_faces() else {
        eprintln!("skipping font damage test: this machine has fewer than two faces to read");
        return;
    };
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let font = font_resource(&mut host, &first);
    let img = image(&mut host, RED);
    let face = renderer
        .font_of(&host, font)
        .expect("the first face parses");
    let scene = text_scene(face, img);
    renderer.set_incremental(true);
    let mut pipe = pipeline();

    let first_frame = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(first_frame.report.work, GpuWork::Full);
    let drawn = renderer.glyph_stats();
    assert!(drawn.rasterized > 0, "the run made shapes: {drawn:?}");
    assert!(
        renderer.resource_damage().is_clean(),
        "and the frame paid for them"
    );

    // Replace the bytes under the same font resource. `sync_fonts` re-parses into the same face index, retiring the
    // shapes the previous face produced.
    host.store_font(
        font,
        second.bytes.clone(),
        Some(AssetOrigin::path(second.path.display().to_string())),
    )
    .expect("the replacement is retained");
    let fonts = renderer.sync_fonts(&host);
    assert_eq!(fonts.replaced, 1, "the face was rebuilt, not renumbered");
    assert_eq!(
        renderer.font_of(&host, font),
        Some(face),
        "and the id the scene names still means the same slot, now holding the new face"
    );
    assert_eq!(
        renderer.resource_damage().faces,
        1,
        "so the text drawn with it is suspect"
    );

    let second_frame = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(
        second_frame.resource_damage, 1,
        "the text node alone: the diff still sees no scene change"
    );
    assert_eq!(second_frame.stats.nodes_changed, 1);
    assert_eq!(second_frame.report.work, GpuWork::Partial { regions: 1 });
    assert_eq!(second_frame.batches_built, 1);
    assert_eq!(
        second_frame.batches_kept, 3,
        "the root, the background and the image kept their batches"
    );
    let remade = renderer.glyph_stats();
    assert!(
        remade.rasterized > drawn.rasterized,
        "the new face's shapes were made, not reused: {drawn:?} -> {remade:?}"
    );
    assert!(renderer.resource_damage().is_clean());

    let third = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(third.resource_damage, 0);
    assert_eq!(
        third.report.work,
        GpuWork::NoOp,
        "one font change, one repaint"
    );
    assert_eq!(pixel(&mut renderer, A_AT.0, A_AT.1), [255, 0, 0, 255]);
}

#[test]
fn a_path_that_caches_nothing_owes_no_damage() {
    let Some((mut renderer, mut host)) = started() else {
        return;
    };
    let a = image(&mut host, RED);
    let b = image(&mut host, BLUE);
    let scene = scene(a, b);
    renderer.set_incremental(true);
    let mut pipe = pipeline();
    frame(&mut pipe, &mut renderer, &mut host, &scene);

    host.store_image(a, fill(GREEN), None, 64)
        .expect("replaced");
    let report = renderer.sync_resources(&mut host);
    assert_eq!((report.releases, report.uploads), (1, 1));
    assert_eq!(
        renderer.resource_damage().resources,
        1,
        "owed by the version"
    );

    // Giving up the cache is a different answer to the same problem, and it must not leave a debt behind: the next
    // frame repaints everything, which includes the change the fold had not got to yet.
    renderer.reset_node_batches();
    assert!(
        renderer.resource_damage().is_clean(),
        "a dropped cache has nothing left to be stale"
    );
    assert!(!renderer.target_valid(), "and the next frame cannot patch");
    let outcome = frame(&mut pipe, &mut renderer, &mut host, &scene);
    assert_eq!(outcome.resource_damage, 0, "the full frame needed no fold");
    assert_eq!(outcome.report.work, GpuWork::Full);
    assert_eq!(pixel(&mut renderer, A_AT.0, A_AT.1), [0, 255, 0, 255]);
    assert_eq!(pixel(&mut renderer, B_AT.0, B_AT.1), [0, 0, 255, 255]);
    assert_eq!(
        frame(&mut pipe, &mut renderer, &mut host, &scene)
            .report
            .work,
        GpuWork::NoOp
    );
}
