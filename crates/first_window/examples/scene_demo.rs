//! `scene_demo` — the DVR Milestone-2 demonstration.
//!
//! Where `first_window` (Milestone 1) recorded draw commands straight into the renderer, this example keeps a
//! persistent [`Scene`] as the source of truth: it builds a small UI as semantic nodes, then every frame it
//! snapshots the scene and hands the snapshot to [`Renderer::paint_scene`], which derives the display list.
//! The scene never names wgpu; the renderer never mutates the scene. That one-directional flow — mutate the
//! scene, project an immutable snapshot, paint the snapshot, acknowledge — is the whole point of Milestone 2.
//!
//! To make the loop visible, one rectangle is re-positioned each frame through the mutation engine (marking
//! only it dirty), the click count is pushed into a button's label, and the panel's opacity is animated. The
//! frame still goes through the real GPU pipelines, so this runs on Windows hardware exactly as Milestone 1
//! did — but now driven by a scene graph instead of hand-written draw calls.
//!
//! Assets mirror `first_window`: a system font is read at runtime and a PNG is synthesised in memory, so no
//! binaries are committed.

use std::collections::HashMap;

use dvr_core::{Color, Corners, Error, Rect, Result, RuntimeConfig, Size, Vec2};
use dvr_render::{ImageHandle, Renderer};
use dvr_scene::{NodeId, NodeKind, ResourceId, Scene, VisualState};
use dvr_window::{InputEvent, MouseButton, WindowContext, WindowDelegate, run};

/// The one scene-side image resource this demo registers; mapped to a GPU handle after upload.
const HERO_IMAGE: ResourceId = 1;

struct Demo {
    config: RuntimeConfig,
    renderer: Option<Renderer>,
    scene: Scene,
    // Node handles into the scene. They stay valid until the node is removed; we never remove these.
    panel: Option<NodeId>,
    counter: Option<NodeId>,
    slider: Option<NodeId>,
    // Scene ResourceId -> renderer ImageHandle, filled once the GPU is up.
    images: HashMap<ResourceId, ImageHandle>,
    clicks: u32,
    // Animation phase for the moving rectangle and the panel fade.
    phase: f32,
    announced: bool,
}

impl Demo {
    fn new(config: RuntimeConfig) -> Self {
        Demo {
            config,
            renderer: None,
            scene: Scene::new(),
            panel: None,
            counter: None,
            slider: None,
            images: HashMap::new(),
            clicks: 0,
            phase: 0.0,
            announced: false,
        }
    }

    fn system_font() -> Option<Vec<u8>> {
        let root = std::env::var("WINDIR")
            .or_else(|_| std::env::var("SystemRoot"))
            .unwrap_or_else(|_| "C:\\Windows".to_string());
        let dir = std::path::Path::new(&root).join("Fonts");
        for name in [
            "segoeui.ttf",
            "arial.ttf",
            "tahoma.ttf",
            "calibri.ttf",
            "verdana.ttf",
            "georgia.ttf",
        ] {
            if let Ok(bytes) = std::fs::read(dir.join(name)) {
                return Some(bytes);
            }
        }
        None
    }

    fn gradient_png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| {
            let r = (x as f32 / w as f32 * 255.0) as u8;
            let g = (y as f32 / h as f32 * 255.0) as u8;
            image::Rgba([r, g, 200, 255])
        });
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            use image::ImageEncoder;
            let _ = image::codecs::png::PngEncoder::new(&mut cursor).write_image(
                img.as_raw(),
                w,
                h,
                image::ExtendedColorType::Rgba8,
            );
        }
        cursor.into_inner()
    }

    /// Author the UI once as scene nodes. Positions are authored, not solved — Milestone 2 has no layout pass.
    fn build_scene(&mut self, viewport: Size) {
        let mut scene = Scene::new();
        let root = scene.root();

        // A rounded panel that fades gently, sized to the viewport minus a margin.
        let m = 32.0;
        let panel_state = VisualState::at(
            Vec2::new(m, m),
            Size::new(
                (viewport.width - 2.0 * m).max(1.0),
                (viewport.height - 2.0 * m).max(1.0),
            ),
        );
        let panel = scene
            .create_node(
                root,
                NodeKind::RoundedRectangle {
                    color: Color::rgb8(38, 40, 48),
                    corners: Corners::uniform(18.0),
                },
                panel_state,
            )
            .unwrap();

        let title = scene
            .create_node(
                root,
                NodeKind::Text {
                    font: 0,
                    text: "DVR Semantic Scene".into(),
                    size: 34.0,
                    color: Color::WHITE,
                },
                VisualState::at(Vec2::new(m + 28.0, m + 28.0), Size::new(520.0, 40.0)),
            )
            .unwrap();
        // The title node exists in the tree; we keep no handle because nothing mutates it after creation.
        debug_assert!(scene.is_live(title));

        // The hero image, drawn from a scene ResourceId the renderer maps to its uploaded texture.
        let _hero = scene
            .create_node(
                root,
                NodeKind::Image {
                    resource: HERO_IMAGE,
                },
                VisualState::at(Vec2::new(m + 28.0, m + 96.0), Size::new(128.0, 128.0)),
            )
            .unwrap();

        // A button whose label carries the click count; interaction lives in the scene, not the renderer.
        let counter = scene
            .create_node(
                root,
                NodeKind::Button {
                    label: "Clicked 0 times".into(),
                    font: 0,
                    size: 20.0,
                    bg: Color::rgb8(46, 160, 67),
                    fg: Color::WHITE,
                    corners: Corners::uniform(12.0),
                },
                VisualState::at(Vec2::new(m + 28.0, m + 256.0), Size::new(220.0, 48.0)),
            )
            .unwrap();

        // A rectangle the frame loop re-positions to show the mutation → dirty → snapshot → paint path.
        let slider = scene
            .create_node(
                root,
                NodeKind::Rectangle {
                    color: Color::rgb8(70, 130, 240),
                },
                VisualState::at(Vec2::new(m + 28.0, m + 336.0), Size::new(64.0, 64.0)),
            )
            .unwrap();

        self.scene = scene;
        self.panel = Some(panel);
        self.counter = Some(counter);
        self.slider = Some(slider);
    }
}

impl WindowDelegate for Demo {
    fn on_ready(&mut self, ctx: &WindowContext) -> Result<()> {
        if self.renderer.is_some() {
            return Ok(());
        }
        let phys = ctx.physical_size();
        let mut renderer = Renderer::new(ctx.window().clone(), phys, &self.config)?;

        let bytes = Demo::system_font().ok_or_else(|| {
            Error::io(
                "system font",
                std::io::Error::new(std::io::ErrorKind::NotFound, "no readable system font"),
            )
        })?;
        renderer.load_font(bytes)?;
        let handle = renderer.upload_image(&Demo::gradient_png(128, 128))?;
        self.images.insert(HERO_IMAGE, handle);

        self.build_scene(ctx.logical_size());
        println!("DVR scene_demo: scene graph up, GPU surface at {phys:?}");
        self.renderer = Some(renderer);
        Ok(())
    }

    fn on_resize(&mut self, ctx: &WindowContext) -> Result<()> {
        if let Some(r) = self.renderer.as_mut() {
            let (w, h) = ctx.physical_size();
            r.resize(w, h);
        }
        Ok(())
    }

    fn on_scale_factor(&mut self, ctx: &WindowContext) -> Result<()> {
        self.on_resize(ctx)
    }

    fn on_input(&mut self, _ctx: &WindowContext, event: InputEvent) -> Result<()> {
        // Interaction advances the scene (the source of truth), never the display list.
        if let InputEvent::MousePress {
            button: MouseButton::Left,
        } = event
        {
            self.clicks += 1;
            if let Some(c) = self.counter {
                let _ = self
                    .scene
                    .update_text(c, format!("Clicked {} times", self.clicks));
            }
        }
        Ok(())
    }

    fn on_draw(&mut self, ctx: &WindowContext) -> Result<()> {
        let Some(renderer) = self.renderer.as_mut() else {
            return Ok(());
        };
        let _ = ctx;

        // 1. Mutate the scene: slide the rectangle and breathe the panel opacity.
        self.phase += 0.03;
        let travel = (self.phase.sin() * 0.5 + 0.5) * 320.0;
        if let Some(s) = self.slider {
            let y = self.scene.get(s).map(|n| n.state.position.y).unwrap_or(0.0);
            let _ = self.scene.update_position(s, Vec2::new(60.0 + travel, y));
        }
        if let Some(p) = self.panel {
            let opacity = (self.phase * 0.5).cos() * 0.15 + 0.85;
            let _ = self.scene.update_opacity(p, opacity.clamp(0.6, 1.0));
        }

        // 2. Project an immutable snapshot — the renderer's only window onto the scene.
        let snapshot = self.scene.snapshot();

        // 3. Paint the snapshot through the existing pipelines.
        renderer.clear_frame();
        renderer.paint_scene(&snapshot, &self.images);
        let drew = renderer.present()?;

        // 4. Acknowledge: clear dirty flags for what actually rendered, keeping edits made while it flew.
        self.scene.acknowledge(&snapshot);

        if !self.announced && drew {
            self.announced = true;
            println!(
                "DVR scene_demo: first scene-derived frame presented (revision {})",
                snapshot.revision()
            );
        }
        Ok(())
    }
}

fn main() {
    let config = RuntimeConfig::new("DVR - scene_demo", Size::new(900.0, 640.0))
        .with_clear_color(Color::rgb8(24, 24, 28));
    let mut demo = Demo::new(config.clone());
    if let Err(e) = run(config, &mut demo) {
        eprintln!("DVR error: {e}");
        std::process::exit(1);
    }
    // Reference the unused-import linters so `Rect` stays meaningful if the demo grows.
    let _ = Rect::ZERO;
}
