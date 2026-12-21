//! Milestone-6 font and glyph management, through the renderer an application actually uses.
//!
//! The pure-CPU half of the cache — packing, ages, re-packing, the numbers — is tested in [`dvr_render`]'s own
//! `text` module tests, because none of it needs a device. What is tested *here* is the parts that only exist once
//! the cache meets a renderer: registration through the resource engine, replacement keeping the identity callers
//! hold, bytes that stop parsing, resources going away, the atlas reclaiming room at a frame boundary, and the
//! pixels that end up on screen.
//!
//! Every test runs offscreen and is skipped with a printed reason when this machine has no usable adapter or no
//! font to read. A font is a chunk of binary, so the "valid" cases need real faces: the ones Windows ships are
//! used, and a test that needs two distinct families is skipped if only one is present.

use std::collections::HashMap;
use std::path::Path;

use dvr_core::{Color, Size, Vec2};
use dvr_render::{
    AssetOrigin, GlyphStats, ImageHandle, IncrementalConfig, IncrementalPipeline, Pixels, Renderer,
    ResourceHandle, ResourceHost, ResourceKind,
};
use dvr_scene::{NodeKind, ResourceId, Scene, VisualState};

const SIZE: (u32, u32) = (160, 64);
const WHITE: Color = Color::rgb8(255, 255, 255);
const TEXT: &str = "Reno";
const PX: f32 = 24.0;

/// An offscreen renderer, or `None` with a printed reason when this machine cannot bring one up.
fn device() -> Option<Renderer> {
    match Renderer::new_headless(SIZE, Color::BLACK) {
        Ok(renderer) => Some(renderer),
        Err(e) => {
            eprintln!("skipping font test: no offscreen adapter ({e})");
            None
        }
    }
}

/// A face this machine ships: the file it came from, and the bytes read off it.
#[derive(Clone, Debug)]
struct Face {
    path: std::path::PathBuf,
    bytes: Vec<u8>,
}

/// Every face this machine ships, in a stable order.
fn faces() -> Vec<Face> {
    [
        "segoeui.ttf",
        "arial.ttf",
        "tahoma.ttf",
        "verdana.ttf",
        "georgia.ttf",
        "times.ttf",
        "cour.ttf",
        "comic.ttf",
    ]
    .iter()
    .map(|name| Path::new("C:\\Windows\\Fonts").join(name))
    .filter_map(|path| std::fs::read(&path).ok().map(|bytes| Face { path, bytes }))
    .collect()
}

/// A font resource with `face`'s bytes retained by the engine, as a loader leaves them: the origin is recorded,
/// because a CPU copy with no source to re-read is one the engine is not allowed to drop.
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

/// A scene whose only content is `TEXT` drawn with face `font`.
fn text_scene(font: u32, text: &str) -> Scene {
    let mut scene = Scene::new();
    let root = scene.root();
    scene
        .update_size(root, Size::new(SIZE.0 as f32, SIZE.1 as f32))
        .expect("root resizes");
    scene
        .add(
            NodeKind::Text {
                font,
                text: text.to_string(),
                size: PX,
                color: WHITE,
            },
            VisualState::at(
                Vec2::new(4.0, 4.0),
                Size::new(SIZE.0 as f32 - 8.0, PX * 1.5),
            ),
        )
        .expect("a text node");
    scene
}

fn pipeline() -> IncrementalPipeline {
    IncrementalPipeline::new(IncrementalConfig::default())
}

/// Non-background texels in a readback: what the text pipeline actually put on screen.
fn inked(pixels: &Pixels) -> usize {
    pixels
        .data
        .chunks_exact(4)
        .filter(|px| px[0] | px[1] | px[2] != 0)
        .count()
}

/// A frame loop for a scene that draws nothing but (maybe) text.
fn draw(renderer: &mut Renderer, pipe: &mut IncrementalPipeline, scene: &Scene) -> Pixels {
    let images: HashMap<ResourceId, ImageHandle> = HashMap::new();
    pipe.render(renderer, &scene.snapshot(), &images)
        .expect("a frame");
    renderer.read_target_pixels().expect("readback")
}

#[test]
fn a_font_resource_is_registered_once_and_its_id_never_moves() {
    let Some(mut renderer) = device() else {
        return;
    };
    let Some(first) = faces().into_iter().next() else {
        eprintln!("skipping font registration: no system font on this machine");
        return;
    };
    let mut host = ResourceHost::unlimited();
    let id = font_resource(&mut host, &first);

    let face = renderer
        .font_of(&host, id)
        .expect("a valid font becomes a face");
    assert_eq!(face, 0, "the headless renderer starts with no faces");
    assert_eq!(
        renderer.font_of(&host, id),
        Some(face),
        "asking twice costs nothing and hands back the same identity"
    );
    let stats = renderer.glyph_stats();
    assert_eq!(
        (stats.rasterized, stats.cached),
        (0, 0),
        "a face is not a glyph: registering rasterizes nothing"
    );

    let report = renderer.sync_fonts(&host);
    assert_eq!(
        (report.replaced, report.failed, report.released),
        (0, 0, 0),
        "the engine said nothing new"
    );

    // A resource that has no bytes yet gets no face, and no half-entry that a later call would have to notice.
    let empty = host.register(ResourceKind::Font);
    assert_eq!(
        renderer.font_of(&host, empty),
        None,
        "nothing stored, nothing to draw with"
    );
    host.store_font(empty, first.bytes.clone(), None)
        .expect("stored");
    let late = renderer
        .font_of(&host, empty)
        .expect("the face arrives with the bytes");
    assert_eq!(late, 1, "and it is the next index, not a recycled one");
}

#[test]
fn drawing_the_same_text_rasterizes_each_glyph_once() {
    let Some(mut renderer) = device() else {
        return;
    };
    let Some(first) = faces().into_iter().next() else {
        eprintln!("skipping glyph reuse: no system font on this machine");
        return;
    };
    let mut host = ResourceHost::unlimited();
    let id = font_resource(&mut host, &first);
    let face = renderer.font_of(&host, id).expect("a face");

    renderer.text(face, TEXT, 4.0, 4.0, PX, WHITE);
    let drawn = renderer.glyph_stats();
    assert_eq!(
        (drawn.rasterized as usize, drawn.cached),
        (TEXT.len(), TEXT.len()),
        "every shape once, and nothing else"
    );
    assert_eq!(drawn.hits, 0, "the first pass cannot hit");

    renderer.text(face, TEXT, 60.0, 4.0, PX, WHITE);
    let again = renderer.glyph_stats();
    assert_eq!(
        again.rasterized, drawn.rasterized,
        "the second run rasterized nothing"
    );
    assert_eq!(
        again.hits,
        drawn.hits + TEXT.len() as u64,
        "and answered every letter from the cache"
    );
    assert_eq!(again.cached, drawn.cached, "no duplicate entries either");

    // A different size of the same letters is the same string of codepoints and a different set of pixels.
    renderer.text(face, TEXT, 4.0, 40.0, PX * 2.0, WHITE);
    let resized = renderer.glyph_stats();
    assert_eq!(
        resized.cached,
        again.cached + TEXT.len(),
        "the doubled size is a second set of entries"
    );
    assert_eq!(
        resized.rasterized,
        again.rasterized + TEXT.len() as u64,
        "so all of them had to be made"
    );

    // A face the renderer does not have records nothing and is not an error: an app may keep a stale id.
    let before = resized;
    renderer.text(999, TEXT, 4.0, 4.0, PX, WHITE);
    assert_eq!(
        renderer.glyph_stats(),
        before,
        "an unknown face costs nothing"
    );
}

#[test]
fn a_replaced_font_keeps_its_id_and_loses_its_predecessors_shapes() {
    let Some(mut renderer) = device() else {
        return;
    };
    let all = faces();
    let (Some(one), Some(two)) = (all.first(), all.get(1)) else {
        eprintln!("skipping font replacement: fewer than two faces on this machine");
        return;
    };
    let mut host = ResourceHost::unlimited();
    let id = font_resource(&mut host, one);
    let face = renderer.font_of(&host, id).expect("a face");
    renderer.text(face, TEXT, 4.0, 4.0, PX, WHITE);
    let before: GlyphStats = renderer.glyph_stats();
    assert_eq!(before.cached, TEXT.len());

    host.store_font(id, two.bytes.clone(), None)
        .expect("replaced");
    assert_eq!(
        host.version(id),
        Some(2),
        "the engine's version is the only signal the renderer reads"
    );

    let report = renderer.sync_fonts(&host);
    assert_eq!(
        (report.replaced, report.failed, report.released),
        (1, 0, 0),
        "one face was rebuilt from new bytes"
    );
    assert_eq!(
        report.glyphs_retired, before.cached,
        "and every glyph of the old face was retired with it"
    );
    assert_eq!(
        renderer.font_of(&host, id),
        Some(face),
        "the id the application holds did not move"
    );
    let empty = renderer.glyph_stats();
    assert_eq!(empty.cached, 0, "no old shape is left to be found");

    renderer.text(face, TEXT, 4.0, 4.0, PX, WHITE);
    let after = renderer.glyph_stats();
    assert_eq!(
        (after.rasterized, after.cached),
        (before.rasterized + TEXT.len() as u64, TEXT.len()),
        "the new face's glyphs were made, once, into the space the old ones left"
    );
    assert_eq!(
        after.hits, before.hits,
        "nothing was answered from the old face"
    );

    // A second sync with nothing changed is idle, so the version check is not re-doing work every frame.
    let idle = renderer.sync_fonts(&host);
    assert_eq!(
        (
            idle.replaced,
            idle.failed,
            idle.released,
            idle.glyphs_retired
        ),
        (0, 0, 0, 0)
    );
}

#[test]
fn a_font_that_stops_parsing_keeps_the_face_that_works() {
    let Some(mut renderer) = device() else {
        return;
    };
    let Some(one) = faces().into_iter().next() else {
        eprintln!("skipping invalid font handling: no system font on this machine");
        return;
    };

    // Garbage never becomes a face at all: no id is handed out and no slot is consumed.
    assert!(renderer.load_font(b"not a font".to_vec()).is_err());
    let mut host = ResourceHost::unlimited();
    let bad = host.register(ResourceKind::Font);
    host.store_font(bad, b"also not a font".to_vec(), None)
        .expect("the engine retains what it was given; parsing is the renderer's question");
    assert_eq!(
        renderer.font_of(&host, bad),
        None,
        "a font that does not parse has no face"
    );

    let id = font_resource(&mut host, &one);
    let face = renderer.font_of(&host, id).expect("a real face");
    // The bad resource is still unanswered, and the good one did not shift out of index 0.
    assert_eq!(renderer.font_of(&host, bad), None);
    assert_eq!(face, 0);
    renderer.text(face, TEXT, 4.0, 4.0, PX, WHITE);
    let before = renderer.glyph_stats();

    // Replace the working face's bytes with something that is not a font: the face and its glyphs survive.
    assert!(renderer.replace_font(face, b"still not a font").is_err());
    assert_eq!(
        renderer.glyph_stats(),
        before,
        "nothing was thrown away for a bad edit"
    );
    renderer.text(face, TEXT, 4.0, 4.0, PX, WHITE);
    let still = renderer.glyph_stats();
    assert_eq!(
        still.hits,
        before.hits + TEXT.len() as u64,
        "and the working face still answers"
    );
    let after = renderer.glyph_stats();
    assert_eq!(
        (after.rasterized, after.cached),
        (still.rasterized, still.cached)
    );

    // The same through the engine: the version moves, the bytes are refused, and the report says so plainly.
    host.store_font(id, b"junk".repeat(16), None)
        .expect("stored");
    let report = renderer.sync_fonts(&host);
    assert_eq!(
        (report.replaced, report.failed, report.glyphs_retired),
        (0, 1, 0),
        "refused, counted, and the face left exactly as it was"
    );
    let repeat = renderer.sync_fonts(&host);
    assert_eq!(
        (repeat.replaced, repeat.failed),
        (0, 0),
        "the same garbage is not handed to the parser a second time"
    );
    let after = renderer.glyph_stats();
    assert_eq!(
        (after.rasterized, after.cached),
        (still.rasterized, still.cached),
        "and nothing about the working face changed"
    );

    // Good bytes after the refusal repair it, because the face was never marked as up to date.
    host.store_font(id, one.bytes, None).expect("stored again");
    let fixed = renderer.sync_fonts(&host);
    assert_eq!(
        fixed.replaced, 1,
        "the version it could build from finally landed"
    );
}

#[test]
fn an_unregistered_font_resource_gives_up_its_face_and_its_glyphs() {
    let Some(mut renderer) = device() else {
        return;
    };
    let Some(one) = faces().into_iter().next() else {
        eprintln!("skipping font release: no system font on this machine");
        return;
    };
    let mut host = ResourceHost::unlimited();
    let id = font_resource(&mut host, &one);
    let face = renderer.font_of(&host, id).expect("a face");
    renderer.text(face, TEXT, 4.0, 4.0, PX, WHITE);
    let before = renderer.glyph_stats();
    assert_eq!(before.cached, TEXT.len());

    // A font resource that is merely evicted from the CPU store keeps its face: bytes are a cache decision, the
    // shape on screen is not.
    host.invalidate(id);
    assert_eq!(host.font(id), None, "the bytes are gone");
    let evicted = renderer.sync_fonts(&host);
    assert_eq!(
        (evicted.released, evicted.replaced, evicted.failed),
        (0, 0, 0),
        "the identity is alive, so the face is too"
    );
    renderer.text(face, TEXT, 4.0, 4.0, PX, WHITE);
    assert_eq!(
        renderer.glyph_stats().hits,
        before.hits + TEXT.len() as u64,
        "and it still draws from what it already has"
    );

    // A resource that no longer exists is a different matter.
    host.unregister(id).expect("it was live");
    let report = renderer.sync_fonts(&host);
    assert_eq!(
        report.released, 1,
        "the engine has no such resource any more"
    );
    assert_eq!(report.glyphs_retired, TEXT.len());
    assert_eq!(renderer.font_of(&host, id), None, "a dead id names no face");
    assert_eq!(
        renderer.glyph_stats().cached,
        0,
        "and its glyphs went with it"
    );

    // A recycled handle at the same slot is a new identity, not the old one come back.
    let again = font_resource(&mut host, &one);
    assert_ne!(again.pack(), id.pack(), "the generation moved");
    let fresh = renderer.font_of(&host, again).expect("a new face");
    assert_eq!(
        fresh, 1,
        "a new index, because the old one belonged to a dead resource"
    );
    assert_eq!(renderer.sync_fonts(&host).released, 0);
}

#[test]
fn a_full_atlas_reclaims_room_at_a_frame_boundary_and_says_the_pixels_moved() {
    let Some(mut renderer) = device() else {
        return;
    };
    let Some(one) = faces().into_iter().next() else {
        eprintln!("skipping glyph eviction: no system font on this machine");
        return;
    };
    let mut host = ResourceHost::unlimited();
    let id = font_resource(&mut host, &one);
    let face = renderer.font_of(&host, id).expect("a face");

    // Fill the atlas without ever running a frame boundary: at 300 px a 1024² atlas holds a few dozen glyphs, and
    // there are far more letters than that. No `clear_frame` call means no tick, so nothing ages and nothing is
    // reclaimed while this is happening.
    let mut asked = 0;
    let mut refused_at = None;
    for cp in ('A'..='Z')
        .chain('a'..='z')
        .chain('0'..='9')
        .chain((0xC0u32..0x180).filter_map(char::from_u32))
    {
        let mut s = String::new();
        s.push(cp);
        renderer.text(face, &s, 4.0, 4.0, 300.0, WHITE);
        asked += 1;
        if renderer.glyph_stats().refused > 0 {
            refused_at = Some(asked);
            break;
        }
    }
    let full = renderer.glyph_stats();
    assert!(
        refused_at.is_some(),
        "{asked} glyphs at 300 px must not fit in a 1024² atlas (cached {})",
        full.cached
    );
    assert_eq!(full.refused, 1, "exactly the one request that had no room");
    assert!(
        full.cached as u64 >= full.rasterized,
        "a refused glyph is not half-added: the cache holds no entry that was never packed (cached {}, packed {})",
        full.cached,
        full.rasterized
    );
    assert_eq!(
        full.compactions, 0,
        "a full atlas is not repaired mid-frame"
    );

    // Frames, not bare boundaries: a boundary runs once per frame, at the point recording starts.
    renderer.set_incremental(true);
    let mut pipe = pipeline();
    let blank = Scene::new();

    // A boundary that finds nothing stale must not throw live glyphs away.
    renderer.set_glyph_max_age(64);
    assert_eq!(renderer.glyph_max_age(), 64);
    draw(&mut renderer, &mut pipe, &blank);
    let kept = renderer.glyph_stats();
    assert_eq!(
        (kept.compactions, kept.evicted, kept.cached),
        (0, 0, full.cached),
        "young glyphs survive a boundary, and the atlas was pushed as the rows they occupy"
    );
    assert_eq!(
        kept.uploads, 1,
        "one push for the rows filled before the first boundary"
    );

    // A boundary that lets the old ones go re-packs the atlas: the entries a caller had recorded now point at
    // moved pixels, which is exactly why the cached batches are dropped with them.
    renderer.set_glyph_max_age(0);
    draw(&mut renderer, &mut pipe, &blank);
    let moved = renderer.glyph_stats();
    assert_eq!(moved.compactions, 1, "the boundary acted on the refusal");
    assert_eq!(
        moved.evicted as usize, full.cached,
        "every stale entry went"
    );
    assert_eq!(moved.cached, 0, "and nothing of theirs is left to be found");
    assert!(
        moved.rows_uploaded >= kept.rows_uploaded + 1024,
        "a rebuild costs the whole atlas ({} rows), not a span: {kept:?} -> {moved:?}",
        moved.rows_uploaded - kept.rows_uploaded
    );

    // The reclaimed room is usable at once.
    renderer.text(face, TEXT, 4.0, 4.0, PX, WHITE);
    let after = renderer.glyph_stats();
    assert_eq!(
        after.cached,
        TEXT.len(),
        "and the text that was refused now fits"
    );
    assert_eq!(after.refused, moved.refused, "with nothing left to refuse");
}

#[test]
fn an_unchanged_frame_uploads_nothing_and_a_new_glyph_uploads_its_own_rows() {
    let Some(mut renderer) = device() else {
        return;
    };
    let Some(one) = faces().into_iter().next() else {
        eprintln!("skipping atlas uploads: no system font on this machine");
        return;
    };
    let mut host = ResourceHost::unlimited();
    let id = font_resource(&mut host, &one);
    let face = renderer.font_of(&host, id).expect("a face");

    renderer.set_incremental(true);
    let mut pipe = pipeline();
    let scene = text_scene(face, TEXT);
    draw(&mut renderer, &mut pipe, &scene);
    let first = renderer.glyph_stats();
    assert!(first.uploads >= 1, "the atlas was pushed at least once");
    assert!(
        first.rows_uploaded <= 1024,
        "one frame cannot push more rows than the atlas has: {first:?}"
    );

    // The identical scene again: the node was not even re-recorded, so the texture was not touched.
    draw(&mut renderer, &mut pipe, &scene);
    let quiet = renderer.glyph_stats();
    assert_eq!(
        (quiet.uploads, quiet.rows_uploaded),
        (first.uploads, first.rows_uploaded),
        "a frame that changes no text costs the device nothing"
    );
    assert_eq!(
        (quiet.hits, quiet.rasterized),
        (first.hits, first.rasterized),
        "an unchanged node kept its cached batch, so no glyph was asked for at all"
    );
    assert_eq!(quiet.compactions, 0, "and nothing was rebuilt");

    // One new letter is one new glyph, and the push that carries it is the rows it sits in — not the atlas.
    let grown = text_scene(face, &format!("{TEXT}!"));
    draw(&mut renderer, &mut pipe, &grown);
    let after = renderer.glyph_stats();
    assert_eq!(after.rasterized, quiet.rasterized + 1, "one new shape");
    assert_eq!(
        after.hits,
        quiet.hits + TEXT.len() as u64,
        "and the four letters it shares came back from the cache"
    );
    assert_eq!(after.uploads, quiet.uploads + 1, "one push");
    let rows = after.rows_uploaded - quiet.rows_uploaded;
    assert!(
        rows > 0 && rows < 64,
        "the push covered {rows} rows of a 1024-row atlas, i.e. the glyph's own lines"
    );
}

#[test]
fn text_on_screen_comes_from_the_face_the_engine_handed_over() {
    let Some(mut renderer) = device() else {
        return;
    };
    let all = faces();
    let (Some(one), Some(two)) = (all.first(), all.get(1)) else {
        eprintln!("skipping on-screen text: fewer than two faces on this machine");
        return;
    };
    let mut host = ResourceHost::unlimited();
    let id = font_resource(&mut host, one);
    let face = renderer.font_of(&host, id).expect("a face");

    renderer.set_incremental(true);
    let mut pipe = pipeline();
    let scene = text_scene(face, TEXT);
    let painted = draw(&mut renderer, &mut pipe, &scene);
    assert!(
        inked(&painted) > 0,
        "text reached the target as non-background texels"
    );

    // Swap the bytes behind the face the scene names. The scene itself did not change, so only the font sync — and
    // the §16 damage it reports — can make this frame differ.
    host.store_font(id, two.bytes.clone(), None)
        .expect("replaced");
    let report = renderer.sync_fonts(&host);
    assert_eq!(report.replaced, 1);
    assert_eq!(
        renderer.resource_damage().faces,
        1,
        "the sync reports the text it made stale instead of discarding every batch"
    );
    assert!(
        renderer.target_valid(),
        "and it keeps the pixels that are still good: only the run drawn with this face must be repainted"
    );
    let images: HashMap<ResourceId, ImageHandle> = HashMap::new();
    let outcome = pipe
        .render(&mut renderer, &scene.snapshot(), &images)
        .expect("a frame");
    assert_eq!(
        outcome.resource_damage, 1,
        "the fold turned the owed face into one damaged node"
    );
    assert_eq!(outcome.batches_built, 1);
    assert!(
        renderer.resource_damage().is_clean(),
        "and the frame paid for it"
    );
    let repainted = renderer.read_target_pixels().expect("readback");
    assert!(inked(&repainted) > 0, "the new face still paints text");
    assert!(
        painted.differing_texels(&repainted) > 0,
        "and it is the face that produced those pixels, not a cached placeholder"
    );
}
