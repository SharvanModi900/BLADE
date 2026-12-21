//! DVR Milestone 4 — the interaction engine driving a live GPU window
//!
//! Where `scene_demo` (Milestone 2) proved the mutate → snapshot → paint → acknowledge loop, this example proves
//! the *input* half of the pipeline ends-to-end on real hardware: a winit window feeds normalized
//! [`dvr_input::InputEvent`]s through `dvr-window`'s adapter, an [`InteractionEngine`] interprets them against a
//! [`SceneSnapshot`], and the app turns the resulting [`InteractionState`] into colour so that **moving the
//! pointer and clicking visibly change what is drawn**.
//!
//! The whole point of the milestone is the *seam*, so the demo honours it strictly:
//!
//! * The renderer is untouched — no button styles, focus rings or hover logic live in `dvr-render`. The GPU
//!   pipelines are the same ones Milestone 1–3 shipped.
//! * Interaction *state* is transient and lives only in the engine. Authored scene state (a node's base colour)
//!   is kept by the demo and never overwritten: each frame we derive a colour from `base + state` and write it
//!   back only when the state actually changed, so idle frames mark nothing dirty.
//! * Application reaction runs *outside* the engine. `InteractionEngine::process` returns data ([`Action`]s);
//!   we handle those here, so no app code ever runs inside a scene mutation or inside the engine's own pass.
//!
//! Try it: hover to lighten a button, hold to darken it, click to select it (amber) and increment the counter,
//! `Tab` / `Shift+Tab` to move keyboard focus (blue tint), `Enter` / `Space` to activate the focused button,
//! `Esc` to blur, and note the fourth button is disabled — inert to pointer and focus, greyed independently.

use std::collections::HashMap;

use dvr_core::{Color, Corners, Error, Result, RuntimeConfig, Size, Vec2};
use dvr_input::InputEvent as NormEvent;
use dvr_interaction::{Action, FocusSignal, InteractionEngine, InteractionState, PointerSignal};
use dvr_render::{ImageHandle, Renderer};
use dvr_scene::{NodeId, NodeKind, ResourceId, Scene, VisualState};
use dvr_window::{WindowContext, WindowDelegate, run};

/// One authored, focusable control plus the transient state last painted for it. `base` is the authored colour
/// the style bridge always returns to; `applied` lets us skip redundant `update_appearance` calls (and their
/// dirty marks) when a button's interaction state is unchanged from the previous frame.
struct Button {
    id: NodeId,
    name: &'static str,
    base: Color,
    applied: InteractionState,
}

struct Demo {
    config: RuntimeConfig,
    renderer: Option<Renderer>,
    scene: Scene,
    buttons: Vec<Button>,
    status: Option<NodeId>,
    /// The Milestone-4 engine: hit testing, pointer lifecycle, focus and transient state, all headless.
    engine: InteractionEngine,
    /// Normalized events are queued as they arrive and drained once per frame against a stable snapshot, so the
    /// engine always interprets input against geometry that matches what is on screen.
    pending: Vec<NormEvent>,
    clicks: u32,
    last_status: String,
    announced: bool,
}

impl Demo {
    fn new(config: RuntimeConfig) -> Self {
        Demo {
            config,
            renderer: None,
            scene: Scene::new(),
            buttons: Vec::new(),
            status: None,
            engine: InteractionEngine::new(),
            pending: Vec::new(),
            clicks: 0,
            last_status: String::new(),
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

    /// Author the UI once. The interaction metadata (focusable / disabled) is the *input* the engine reads; the
    /// colours here are the authored base a state-change is measured against, never the transient result.
    fn build_scene(&mut self, viewport: Size) {
        let mut scene = Scene::new();
        let root = scene.root();
        let m = 32.0;

        let _title = scene
            .create_node(
                root,
                NodeKind::Text {
                    font: 0,
                    text: "DVR Interaction Engine".into(),
                    size: 34.0,
                    color: Color::WHITE,
                },
                VisualState::at(Vec2::new(m, m), Size::new(560.0, 44.0)),
            )
            .unwrap();

        let hint = scene
            .create_node(
                root,
                NodeKind::Text {
                    font: 0,
                    text: "Hover, click, drag off to cancel · Tab to focus · Enter/Space to select · Esc to blur"
                        .into(),
                    size: 16.0,
                    color: Color::rgba(1.0, 1.0, 1.0, 0.65),
                },
                VisualState::at(Vec2::new(m, m + 52.0), Size::new(viewport.width - 2.0 * m, 24.0)),
            )
            .unwrap();
        debug_assert!(scene.is_live(hint));

        // A row of buttons; the last is authored focusable-but-disabled to show inert rendering.
        let specs: [(&str, Color, bool); 4] = [
            ("Accept", Color::rgb8(46, 160, 67), false),
            ("Cancel", Color::rgb8(206, 74, 84), false),
            ("Toggle", Color::rgb8(92, 112, 220), false),
            ("Locked", Color::rgb8(120, 122, 132), true),
        ];
        let bw = 172.0;
        let bh = 56.0;
        let gap = 20.0;
        let y = m + 108.0;
        let mut buttons = Vec::new();
        for (i, (name, base, disabled)) in specs.into_iter().enumerate() {
            let x = m + i as f32 * (bw + gap);
            let id = scene
                .create_node(
                    root,
                    NodeKind::Button {
                        label: name.into(),
                        font: 0,
                        size: 22.0,
                        bg: base,
                        fg: Color::WHITE,
                        corners: Corners::uniform(12.0),
                    },
                    VisualState::at(Vec2::new(x, y), Size::new(bw, bh)),
                )
                .unwrap();
            scene.set_focusable(id, true).unwrap();
            if disabled {
                scene.set_disabled(id, true).unwrap();
            }
            buttons.push(Button {
                id,
                name,
                base,
                applied: InteractionState::NONE,
            });
        }

        let status = scene
            .create_node(
                root,
                NodeKind::Text {
                    font: 0,
                    text: String::new(),
                    size: 18.0,
                    color: Color::rgba(1.0, 1.0, 1.0, 0.85),
                },
                VisualState::at(
                    Vec2::new(m, y + bh + 40.0),
                    Size::new(viewport.width - 2.0 * m, 28.0),
                ),
            )
            .unwrap();

        self.scene = scene;
        self.buttons = buttons;
        self.status = Some(status);
    }

    fn name_of(&self, id: NodeId) -> Option<&'static str> {
        self.buttons.iter().find(|b| b.id == id).map(|b| b.name)
    }

    /// Act on one engine-produced action. Runs after `process` returns, so mutating the engine here (selection)
    /// never races a pass in progress.
    fn handle(&mut self, action: Action) {
        match action {
            // A click is earned by the pointer tracker; we treat it as a selection toggle + a counted click.
            Action::Pointer(PointerSignal::Click { node, .. }) => {
                self.clicks += 1;
                self.toggle(node);
            }
            // Keyboard activation of the focused control selects it, exactly like a pointer click would.
            Action::Focus(FocusSignal::Activate(node)) => self.toggle(node),
            // Hover/press/focus transitions still drive colour; we read them from `state_of` in the bridge.
            _ => {}
        }
    }

    fn toggle(&mut self, id: NodeId) {
        if self.buttons.iter().any(|b| b.id == id) {
            let now = !self.engine.is_selected(id);
            self.engine.set_selected(id, now);
        }
    }

    fn status_line(&self) -> String {
        let hover = self.engine.hovered().and_then(|id| self.name_of(id));
        let focus = self.engine.focused().and_then(|id| self.name_of(id));
        let selected = self
            .buttons
            .iter()
            .filter(|b| self.engine.is_selected(b.id))
            .count();
        format!(
            "hover: {}   focus: {}   selected: {}   clicks: {}",
            hover.unwrap_or("—"),
            focus.unwrap_or("—"),
            selected,
            self.clicks,
        )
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
        self.build_scene(ctx.logical_size());
        println!("DVR interaction_demo: engine wired to scene, GPU surface at {phys:?}");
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

    // The Milestone-4 path: winit events have already been normalized by dvr-window's adapter. Queue them; the
    // engine interprets them against the scene during on_draw, keeping interpretation and rendering in step.
    fn on_normalized(&mut self, _ctx: &WindowContext, event: NormEvent) -> Result<()> {
        self.pending.push(event);
        Ok(())
    }

    fn on_draw(&mut self, ctx: &WindowContext) -> Result<()> {
        if self.renderer.is_none() {
            return Ok(());
        }
        let _ = ctx;

        // 1. Interpret this frame's input against the current structure (geometry + authored metadata). Colours
        //    we write below never change hit results, so one snapshot serves the whole drain.
        let structure = self.scene.snapshot();
        for event in std::mem::take(&mut self.pending) {
            for action in self.engine.process(event, &structure) {
                self.handle(action);
            }
        }

        // 2. Bridge interaction state -> authored appearance. Only write when a button's state changed, so idle
        //    frames stay clean and the renderer stays free of interaction policy.
        for b in self.buttons.iter_mut() {
            let state = self.engine.state_of(b.id);
            if state != b.applied {
                let _ = self.scene.update_appearance(b.id, style_for(state, b.base));
                b.applied = state;
            }
        }

        // 3. Refresh the status line only when its text actually differs from what is already authored.
        let status = self.status_line();
        if status != self.last_status {
            if let Some(s) = self.status {
                let _ = self.scene.update_text(s, status.clone());
            }
            self.last_status = status;
        }

        // 4. Project the final snapshot (with this frame's appearance edits) and paint through the pipelines.
        //    The renderer borrow is scoped to just here so it never overlaps the scene/engine work above.
        let snapshot = self.scene.snapshot();
        let images: HashMap<ResourceId, ImageHandle> = HashMap::new();
        let drew = {
            let renderer = self
                .renderer
                .as_mut()
                .expect("renderer present (checked at top)");
            renderer.clear_frame();
            renderer.paint_scene(&snapshot, &images);
            renderer.present()?
        };

        // 5. Acknowledge exactly what rendered, preserving any edits made while the frame was in flight.
        self.scene.acknowledge(&snapshot);

        if !self.announced && drew {
            self.announced = true;
            println!(
                "DVR interaction_demo: first interaction-driven frame presented (revision {})",
                snapshot.revision()
            );
        }
        Ok(())
    }
}

/// The renderer-independent style bridge: fold an authored base colour with transient interaction state into
/// the colour to author back. Priority: disabled > pressed > hover, then selection and focus tint on top.
fn style_for(state: InteractionState, base: Color) -> Color {
    if state.disabled() {
        return Color::rgb8(66, 68, 76);
    }
    let mut c = base;
    if state.pressed() {
        c = scale(c, 0.62);
    } else if state.hovered() {
        c = mix(c, Color::WHITE, 0.18);
    }
    if state.selected() {
        c = mix(c, Color::rgb8(255, 200, 70), 0.55);
    }
    if state.focused() {
        c = mix(c, Color::rgb8(96, 164, 255), 0.32);
    }
    c.clamp()
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    Color::rgba(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a,
    )
}

fn scale(c: Color, k: f32) -> Color {
    Color::rgba(c.r * k, c.g * k, c.b * k, c.a)
}

fn main() {
    let config = RuntimeConfig::new("DVR - interaction_demo", Size::new(820.0, 420.0))
        .with_clear_color(Color::rgb8(24, 24, 28));
    let mut demo = Demo::new(config.clone());
    if let Err(e) = run(config, &mut demo) {
        eprintln!("DVR error: {e}");
        std::process::exit(1);
    }
}
