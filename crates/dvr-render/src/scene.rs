//! Scene → display-list bridge (Milestone 2).
//!
//! The scene owns the truth about what is on screen; the renderer owns the GPU. This module is the seam that
//! turns one immutable [`SceneSnapshot`] into a flat, ordered list of GPU-free [`SceneCommand`]s, and then
//! records those commands into the existing Milestone-1 display list. Nothing here mutates the scene and
//! nothing in [`dvr_scene`] names a wgpu type — the conversion is one-directional, so the same snapshot could
//! feed a different backend unchanged.
//!
//! The command list is deliberately a plain enum rather than immediate calls into [`Renderer`]: it can be
//! produced and asserted **headless** (no window, no adapter), which is what makes the integration testable
//! off-GPU. [`Renderer::paint_scene`] is the thin GPU-side consumer that maps each command onto the one
//! Milestone-1 pipeline it belongs to (rect / rrect / image / text), reusing those pipelines untouched.

use std::collections::HashMap;

use dvr_core::{Color, Corners, Rect};
use dvr_scene::{FontId, Paint, ResourceId, SceneSnapshot, SnapshotNode};

use crate::renderer::{ImageHandle, Renderer};

/// One drawable derived from a snapshot node, in GPU-independent terms.
///
/// A `Paint` maps to one command, except a [`Paint::Button`], which expands to a rounded fill plus a centred
/// label — the two primitives the Milestone-1 pipelines already know how to draw. Coordinates are logical
/// pixels with a top-left origin, exactly as [`Renderer::rect`] et al. expect.
#[derive(Clone, Debug, PartialEq)]
pub enum SceneCommand {
    Rect {
        rect: Rect,
        color: Color,
    },
    RRect {
        rect: Rect,
        color: Color,
        corners: Corners,
    },
    /// An image by its scene-side [`ResourceId`]; the GPU handle lookup happens only at record time, so an
    /// unknown resource is dropped here rather than crashing the frame.
    Image {
        resource: ResourceId,
        rect: Rect,
    },
    /// A single run of text whose box top-left is `(x, y)`.
    Text {
        font: FontId,
        text: String,
        x: f32,
        y: f32,
        size: f32,
        color: Color,
    },
}

/// Project a snapshot into an ordered command list.
///
/// The snapshot is already in deterministic draw order (depth-first, pre-order, children in insertion order,
/// invisible subtrees excluded), so this is a straight map — no re-sorting, no scene access. A container
/// ([`Paint::None`]) contributes nothing of its own; its children were captured as their own entries.
pub fn snapshot_commands(snapshot: &SceneSnapshot) -> Vec<SceneCommand> {
    let mut out = Vec::with_capacity(snapshot.len());
    for node in snapshot.nodes() {
        push_node_commands(node, &mut out);
    }
    out
}

/// The commands one snapshot node contributes **by itself** — no descendants.
///
/// This is the unit the incremental pipeline attributes damage and caching to: a region is rebuilt from the
/// batches of every node that touches it, and a batch is built from exactly these commands.
pub fn node_commands(node: &SnapshotNode) -> Vec<SceneCommand> {
    let mut out = Vec::new();
    push_node_commands(node, &mut out);
    out
}

fn push_node_commands(node: &SnapshotNode, out: &mut Vec<SceneCommand>) {
    match &node.paint {
        Paint::None => {}
        Paint::Solid { color } => out.push(SceneCommand::Rect {
            rect: node.world,
            color: *color,
        }),
        Paint::Rounded { color, corners } => out.push(SceneCommand::RRect {
            rect: node.world,
            color: *color,
            corners: *corners,
        }),
        Paint::Image { resource } => out.push(SceneCommand::Image {
            resource: *resource,
            rect: node.world,
        }),
        Paint::Text {
            font,
            text,
            size,
            color,
        } => out.push(SceneCommand::Text {
            font: *font,
            text: text.clone(),
            x: node.world.x,
            y: node.world.y,
            size: *size,
            color: *color,
        }),
        Paint::Button {
            label,
            font,
            size,
            bg,
            fg,
            corners,
        } => {
            out.push(SceneCommand::RRect {
                rect: node.world,
                color: *bg,
                corners: *corners,
            });
            let (lx, ly) = center_label(node.world, label, *size);
            out.push(SceneCommand::Text {
                font: *font,
                text: label.clone(),
                x: lx,
                y: ly,
                size: *size,
                color: *fg,
            });
        }
    }
}

/// Hand one command to the pipeline that knows how to draw it.
///
/// Shared by the flat display list ([`Renderer::paint_scene`]) and the node-attributed batches
/// ([`Renderer::sync_scene_batches`]), so both paths rasterise glyphs identically — incremental frames cannot
/// drift from full ones because they go through the same recorder.
pub(crate) fn record_commands(
    renderer: &mut Renderer,
    commands: &[SceneCommand],
    images: &HashMap<ResourceId, ImageHandle>,
) {
    for cmd in commands {
        match cmd {
            SceneCommand::Rect { rect, color } => renderer.rect(*rect, *color),
            SceneCommand::RRect {
                rect,
                color,
                corners,
            } => renderer.rrect(*rect, *color, *corners),
            SceneCommand::Image { resource, rect } => {
                if let Some(&handle) = images.get(resource) {
                    renderer.image(handle, *rect);
                }
            }
            SceneCommand::Text {
                font,
                text,
                x,
                y,
                size,
                color,
            } => renderer.text(*font, text, *x, *y, *size, *color),
        }
    }
}

/// Approximate centring of a button label inside `world`.
///
/// Milestone 2 has no text-measurement pass, so width is estimated from the glyph count and point size and the
/// label is nudged toward the box centre with a minimum inset. This is an honest placeholder until a measuring
/// seam lands; it never places text outside the button.
fn center_label(world: Rect, label: &str, size: f32) -> (f32, f32) {
    let inset = (size * 0.6).max(8.0);
    let est = label.chars().count() as f32 * size * 0.55;
    let x = world.x + ((world.width - est) * 0.5).clamp(inset, world.width.max(inset));
    let y = world.y + ((world.height - size) * 0.5).max(0.0);
    (x, y)
}

impl Renderer {
    /// Record a snapshot's content into the current frame's display list.
    ///
    /// `images` maps the scene's [`ResourceId`]s to the [`ImageHandle`]s this renderer uploaded; a resource
    /// missing from the map is skipped (its texture is not on the GPU yet). This method only *appends* to the
    /// display list — the caller still owns [`Renderer::clear_frame`] and [`Renderer::present`] — so a scene
    /// frame composes with any hand-recorded Milestone-1 drawing.
    pub fn paint_scene(
        &mut self,
        snapshot: &SceneSnapshot,
        images: &HashMap<ResourceId, ImageHandle>,
    ) {
        // Recording starts here, so this is where the glyph atlas gets its frame boundary: re-packing after the
        // positions were recorded would leave this frame sampling a layout that has moved.
        self.atlas_frame_boundary();
        record_commands(self, &snapshot_commands(snapshot), images);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Size, Vec2};
    use dvr_scene::{NodeKind, Scene, VisualState};

    const RED: Color = Color::rgb8(255, 0, 0);
    const BLUE: Color = Color::rgb8(0, 0, 255);
    const GREEN: Color = Color::rgb8(0, 128, 0);

    fn state(x: f32, y: f32, w: f32, h: f32) -> VisualState {
        VisualState::at(Vec2::new(x, y), Size::new(w, h))
    }

    #[test]
    fn container_produces_no_command_but_children_do() {
        // The root is a container; a plain container child adds structure only.
        let mut scene = Scene::new();
        let group = scene
            .add(NodeKind::Container, state(0.0, 0.0, 50.0, 50.0))
            .unwrap();
        let _ = scene
            .create_node(
                group,
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let cmds = snapshot_commands(&scene.snapshot());
        // root container + group container draw nothing; only the rectangle does.
        assert_eq!(cmds.len(), 1);
        assert!(matches!(
            cmds[0],
            SceneCommand::Rect {
                color,
                ..
            } if color == RED
        ));
    }

    #[test]
    fn shapes_map_onto_their_pipelines() {
        let mut scene = Scene::new();
        let r = scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(10.0, 20.0, 100.0, 50.0),
            )
            .unwrap();
        scene
            .add(
                NodeKind::RoundedRectangle {
                    color: BLUE,
                    corners: Corners::uniform(6.0),
                },
                state(0.0, 0.0, 40.0, 40.0),
            )
            .unwrap();
        scene
            .add(
                NodeKind::Image { resource: 42 },
                state(0.0, 0.0, 64.0, 64.0),
            )
            .unwrap();
        scene
            .add(
                NodeKind::Text {
                    font: 0,
                    text: "hi".into(),
                    size: 16.0,
                    color: Color::WHITE,
                },
                state(0.0, 0.0, 30.0, 16.0),
            )
            .unwrap();
        let snap = scene.snapshot();
        let world = snap.nodes().iter().find(|n| n.id == r).unwrap().world;
        let cmds = snapshot_commands(&snap);
        // root container draws nothing; the four added nodes each yield one command.
        assert_eq!(cmds.len(), 4);
        assert_eq!(
            cmds[0],
            SceneCommand::Rect {
                rect: world,
                color: RED
            }
        );
        assert!(matches!(cmds[1], SceneCommand::RRect { .. }));
        assert!(matches!(cmds[2], SceneCommand::Image { resource: 42, .. }));
        match &cmds[3] {
            SceneCommand::Text { text, .. } => assert_eq!(text, "hi"),
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn button_expands_to_fill_and_centred_label() {
        let mut scene = Scene::new();
        scene
            .add(
                NodeKind::Button {
                    label: "Click".into(),
                    font: 0,
                    size: 20.0,
                    bg: GREEN,
                    fg: Color::WHITE,
                    corners: Corners::uniform(12.0),
                },
                state(0.0, 0.0, 220.0, 48.0),
            )
            .unwrap();
        let cmds = snapshot_commands(&scene.snapshot());
        assert_eq!(cmds.len(), 2, "a button is a fill plus a label");
        assert!(matches!(
            cmds[0],
            SceneCommand::RRect { color, .. } if color == GREEN
        ));
        match &cmds[1] {
            SceneCommand::Text {
                text, color, x, y, ..
            } => {
                assert_eq!(text, "Click");
                assert_eq!(*color, Color::WHITE);
                // Label sits inside the button box, never outside it.
                assert!(*x >= 0.0 && *y >= 0.0 && *x < 220.0);
            }
            other => panic!("expected label text, got {other:?}"),
        }
    }

    #[test]
    fn invisible_subtrees_emit_no_command() {
        let mut scene = Scene::new();
        let hidden = scene
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        scene
            .create_node(
                hidden,
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                state(0.0, 0.0, 5.0, 5.0),
            )
            .unwrap();
        scene.update_visibility(hidden, false).unwrap();
        // Only the root container exists visibly, so no drawable commands at all.
        assert!(snapshot_commands(&scene.snapshot()).is_empty());
    }

    #[test]
    fn command_order_follows_draw_order() {
        // Snapshot order is already depth-first draw order; the bridge must not re-sort it.
        let mut scene = Scene::new();
        scene
            .add(
                NodeKind::Rectangle {
                    color: Color::BLACK,
                },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        scene
            .add(NodeKind::Image { resource: 7 }, state(0.0, 0.0, 10.0, 10.0))
            .unwrap();
        let cmds = snapshot_commands(&scene.snapshot());
        assert!(matches!(cmds[0], SceneCommand::Rect { .. }));
        assert!(matches!(cmds[1], SceneCommand::Image { resource: 7, .. }));
    }
}
