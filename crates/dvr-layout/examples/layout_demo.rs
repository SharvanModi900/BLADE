//! `layout_demo` — the DVR Milestone-3 demonstration, run headless.
//!
//! It deliberately opens **no window and touches no GPU**: that independence *is* the milestone's point. The
//! program authors a scene whose nodes declare layout *intent* (a flex column, a flex row header, a grid body,
//! an absolute badge), then runs the [`LayoutEngine`] to solve their geometry and [`commit`]s the resolved boxes
//! back into the scene. A subsequent [`Scene::snapshot`] carries that computed geometry — exactly what the
//! renderer would consume — while the authored declarations stay untouched.
//!
//! Run it with:
//!
//! ```text
//!   cargo run -p dvr-layout --example layout_demo
//! ```
//!
//! The printed stats make the incremental cache observable: a clean re-pass measures/arranges almost nothing, a
//! resize of one node dirties only its ancestor chain, and a colour edit triggers zero layout work.

use dvr_core::{
    Alignment, Color, Corners, Dimension, Display, Edges, FlexItem, GridPlacement, Justification,
    LayoutStyle, MainAxis, PositionMode, Size, TrackSize, Vec2,
};
use dvr_layout::{LayoutEngine, RecalcReason};
use dvr_scene::{Node, NodeId, NodeKind, Scene, VisualState};

/// A flex column filling the viewport, with a fixed-height row header and a growing grid body.
fn build() -> (Scene, NodeId, Vec<NodeId>) {
    let mut scene = Scene::new();
    let root = scene.root();

    scene
        .set_layout(
            root,
            LayoutStyle {
                display: Display::Flex,
                main_axis: MainAxis::Column,
                width: Dimension::pct(100.0),
                height: Dimension::pct(100.0),
                padding: Edges::all(16.0),
                gap: 12.0,
                align: Alignment::Stretch,
                ..LayoutStyle::default()
            },
        )
        .unwrap();

    // Header: a flex row — logo, title, growing spacer, badge.
    let header = scene
        .create_node_with_layout(
            root,
            NodeKind::RoundedRectangle {
                color: Color::rgb8(48, 52, 64),
                corners: Corners::uniform(10.0),
            },
            VisualState::at(Vec2::ZERO, Size::new(0.0, 56.0)),
            LayoutStyle {
                display: Display::Flex,
                main_axis: MainAxis::Row,
                width: Dimension::pct(100.0),
                height: Dimension::px(56.0),
                padding: Edges::axes(12.0, 8.0),
                gap: 12.0,
                align: Alignment::Center,
                justify: Justification::Start,
                ..LayoutStyle::default()
            },
        )
        .unwrap();

    let logo = scene
        .create_node_with_layout(
            header,
            NodeKind::Image { resource: 7 },
            VisualState::at(Vec2::ZERO, Size::new(40.0, 40.0)),
            LayoutStyle {
                width: Dimension::px(40.0),
                height: Dimension::px(40.0),
                ..LayoutStyle::default()
            },
        )
        .unwrap();

    let title = scene
        .create_node_with_layout(
            header,
            NodeKind::Text {
                font: 0,
                text: "DVR Layout Engine".into(),
                size: 24.0,
                color: Color::WHITE,
            },
            VisualState::at(Vec2::ZERO, Size::new(260.0, 32.0)),
            LayoutStyle {
                width: Dimension::px(260.0),
                height: Dimension::px(32.0),
                ..LayoutStyle::default()
            },
        )
        .unwrap();

    // A transparent spacer that grows, pushing the badge to the far (right) edge.
    scene
        .create_node_with_layout(
            header,
            NodeKind::Rectangle {
                color: Color::rgba(0.0, 0.0, 0.0, 0.0),
            },
            VisualState::at(Vec2::ZERO, Size::new(0.0, 1.0)),
            LayoutStyle {
                height: Dimension::px(1.0),
                flex: FlexItem {
                    grow: 1.0,
                    shrink: 0.0,
                    ..FlexItem::default()
                },
                ..LayoutStyle::default()
            },
        )
        .unwrap();

    let badge = scene
        .create_node_with_layout(
            header,
            NodeKind::RoundedRectangle {
                color: Color::rgb8(46, 160, 67),
                corners: Corners::uniform(16.0),
            },
            VisualState::at(Vec2::ZERO, Size::new(96.0, 32.0)),
            LayoutStyle {
                width: Dimension::px(96.0),
                height: Dimension::px(32.0),
                ..LayoutStyle::default()
            },
        )
        .unwrap();

    // Body: a 3x2 grid (1fr / auto / 1fr columns).
    let body = scene
        .create_node_with_layout(
            root,
            NodeKind::Rectangle {
                color: Color::rgb8(30, 32, 40),
            },
            VisualState::at(Vec2::ZERO, Size::ZERO),
            LayoutStyle {
                display: Display::Grid,
                width: Dimension::pct(100.0),
                height: Dimension::Auto,
                flex: FlexItem {
                    grow: 1.0,
                    shrink: 1.0,
                    ..FlexItem::default()
                },
                template_cols: vec![
                    TrackSize::Fr(1.0),
                    TrackSize::Fixed(120.0),
                    TrackSize::Fr(1.0),
                ],
                template_rows: vec![TrackSize::Fr(1.0), TrackSize::Fr(1.0)],
                column_gap: 10.0,
                row_gap: 10.0,
                padding: Edges::all(10.0),
                ..LayoutStyle::default()
            },
        )
        .unwrap();

    let mut cells = Vec::new();
    let palette = [
        Color::rgb8(70, 130, 240),
        Color::rgb8(240, 130, 70),
        Color::rgb8(150, 70, 240),
        Color::rgb8(70, 200, 160),
        Color::rgb8(220, 90, 120),
        Color::rgb8(120, 200, 70),
    ];
    for (i, color) in palette.iter().enumerate() {
        let cell = scene
            .create_node_with_layout(
                body,
                NodeKind::RoundedRectangle {
                    color: *color,
                    corners: Corners::uniform(8.0),
                },
                VisualState::at(Vec2::ZERO, Size::ZERO),
                LayoutStyle {
                    placement: GridPlacement {
                        col: Some((i % 3) as u16),
                        row: Some((i / 3) as u16),
                        col_span: 1,
                        row_span: 1,
                    },
                    ..LayoutStyle::default()
                },
            )
            .unwrap();
        cells.push(cell);
    }

    // A badge pinned absolutely to the panel's bottom-right corner.
    let corner = scene
        .create_node_with_layout(
            root,
            NodeKind::RoundedRectangle {
                color: Color::rgb8(230, 180, 40),
                corners: Corners::uniform(6.0),
            },
            VisualState::at(Vec2::ZERO, Size::new(140.0, 28.0)),
            LayoutStyle {
                position: PositionMode::Absolute,
                width: Dimension::px(140.0),
                height: Dimension::px(28.0),
                inset_right: Some(24.0),
                inset_bottom: Some(24.0),
                ..LayoutStyle::default()
            },
        )
        .unwrap();

    let named = vec![logo, title, badge, corner];
    (scene, root, named)
}

fn reason_name(r: RecalcReason) -> &'static str {
    match r {
        RecalcReason::Clean => "clean (all cached)",
        RecalcReason::Viewport => "viewport",
        RecalcReason::Style => "style",
        RecalcReason::Structure => "structure",
        RecalcReason::Content => "content",
        RecalcReason::Visibility => "visibility",
        RecalcReason::Initial => "initial",
    }
}

/// Print the resolved world rectangle of every snapshot node whose box the engine assigned.
fn dump(scene: &Scene, labels: &[(NodeId, &str)]) {
    for (id, label) in labels {
        let resolved = scene
            .get(*id)
            .ok()
            .and_then(Node::resolved)
            .map(|r| {
                format!(
                    "({:.0}, {:.0}) {:.0}x{:.0}",
                    r.position.x, r.position.y, r.size.width, r.size.height
                )
            })
            .unwrap_or_else(|| "<authored, no resolved box>".to_string());
        println!("    {label:<10} -> {resolved}");
    }
}

fn report(engine: &mut LayoutEngine, scene: &mut Scene, viewport: Size) {
    let output = engine.layout(scene, viewport);
    let commit = dvr_layout::commit(scene, &output);
    let s = output.stats();
    println!(
        "  pass #{}  reason: {}  |  measured={} arranged={} cache_hits={} cache_misses={}  |  committed={} stale={}",
        s.passes,
        reason_name(s.reason),
        s.nodes_measured,
        s.nodes_arranged,
        s.cache_hits,
        s.cache_misses,
        commit.written,
        commit.skipped_stale,
    );
}

fn main() {
    let viewport = Size::new(960.0, 640.0);
    let (mut scene, _root, named) = build();
    let mut engine = LayoutEngine::default();

    println!("DVR Milestone-3 layout_demo (headless) — viewport {viewport:?}\n");

    println!("1. Initial layout of a flex-column / flex-row / grid / absolute tree:");
    report(&mut engine, &mut scene, viewport);
    let labels = [
        (named[0], "logo"),
        (named[1], "title"),
        (named[2], "badge"),
        (named[3], "corner"),
    ];
    dump(&scene, &labels);

    println!("\n2. Clean re-pass with no changes — the cache should absorb everything:");
    report(&mut engine, &mut scene, viewport);

    println!(
        "\n3. Colour-only edit to the corner badge (not a layout input) — must stay fully cached:"
    );
    let corner = named[3];
    scene
        .update_appearance(corner, Color::rgb8(255, 220, 120))
        .unwrap();
    report(&mut engine, &mut scene, viewport);

    println!("\n4. Resize the badge (a content-size change) — dirties its ancestor chain only:");
    let badge = named[2];
    scene.update_size(badge, Size::new(140.0, 32.0)).unwrap();
    report(&mut engine, &mut scene, viewport);
    dump(&scene, &labels);

    println!("\n5. Window resize to 1280x720 — the whole tree re-solves against the new viewport:");
    report(&mut engine, &mut scene, Size::new(1280.0, 720.0));
    dump(&scene, &labels);

    println!("\nSnapshot carries resolved geometry (what the renderer would paint):");
    let snapshot = scene.snapshot();
    println!(
        "  revision {} — {} snapshot nodes",
        snapshot.revision(),
        snapshot.nodes().len()
    );
}
