//! `incremental_demo` — the DVR Milestone-5 demonstration: incremental rendering in a live window.
//!
//! Where `scene_demo` (Milestone 2) proved mutate → snapshot → paint → acknowledge and `interaction_demo`
//! (Milestone 4) proved input interpretation, this example puts the *damage-driven* frame loop in front of a
//! real surface: a persistent [`Scene`] is mutated each frame, [`IncrementalPipeline::render`] diffs it against
//! the snapshot it drew last, merges the changed boxes into regions, asks the [`crate::Scheduler`] for a
//! no-op/partial/full plan, and the compositor patches only those regions of the intermediate target before
//! blitting it to the window.
//!
//! It is deliberately the same scene every milestone drew — title, buttons, an animated rectangle — so the only
//! variable is *how the frame is drawn*. Everything the demo prints is measured from the frame that just ran:
//! the plan the scheduler chose, the work the compositor reported executing, the damage it measured, the nodes
//! it rebuilt versus reused, and the render cache's own counters.
//!
//! ## What to look at
//!
//! * The bottom status lines are the HUD. While the rectangle orbits, `plan` should read `partial` and `nodes`
//!   should be a handful out of the whole scene — that *is* incremental rendering happening, not a claim about
//!   it. Press `P` to freeze the animation and the HUD goes `noop`: nothing changed, so nothing was drawn.
//! * `I` switches the whole frame loop back to the Milestone-1…4 path (clear, repaint every node, present).
//!   With incremental off, `nodes` becomes every node in the scene. Same content, same windows, two frame
//!   shapes — the fps figure is there to be compared, and behaviour with incremental off is unchanged by
//!   design.
//! * `D` outlines the damaged regions of the last frame in yellow. Outlines live *on top of* the target, so
//!   changing them invalidates it and the next frame repaints in full: that is the honest cost of a
//!   visualisation mode, and you can watch `full` climb in the HUD while it is on. The refresh is rate-limited
//!   so the effect is visible without swamping the loop.
//! * `[` and `]` move the scheduler's damage threshold live (no target invalidation — it only changes future
//!   decisions), which is how you see the crossover the benchmark sweeps: push it low and small edits plan a
//!   full repaint; push it high and large edits stay partial.
//! * `C` throws away the planning cache, the diff baseline and the target's pixels: the next frame is a full
//!   repaint from an empty cache, which is the fallback path a resize takes too.
//!
//! Keys: `I` incremental · `D` damage outlines · `P` pause animation · `[` / `]` threshold · `C` clear caches.
//!
//! ## Smoke run
//!
//! The window closes like any other, or a script can bound it: `DVR_DEMO_FRAMES=180` makes the demo render
//! exactly that many frames, print its report and exit with status 0. `DVR_DEMO_FLAGS` sets the same switches
//! the keys do (`repaint`, `paused`, `damage`), so each path can be run headlessly from a shell.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use dvr_core::{Color, Corners, Error, Rect, Result, RuntimeConfig, Size, Vec2};
use dvr_input::{InputEvent as NormEvent, Key};
use dvr_interaction::{Action, FocusSignal, InteractionEngine, InteractionState, PointerSignal};
use dvr_render::{
    CacheStats, CumulativeStats, DamageRegion, GpuWork, ImageHandle, IncrementalConfig,
    IncrementalPipeline, MergeConfig, PlanKind, Renderer, SceneCommand, SchedulerConfig,
};
use dvr_scene::{NodeId, NodeKind, ResourceId, Scene, VisualState};
use dvr_window::{WindowContext, WindowDelegate, run};

/// Damage outlines are refreshed at most this often (frames). Any refresh costs a full repaint — see the
/// module docs — so the visualisation is sampled rather than continuous.
const OVERLAY_EVERY: u64 = 10;
/// How often the HUD text is rewritten. It is a scene node like any other, so each rewrite is real damage to
/// its own box; refreshing it every frame would make the idle loop look busier than it is.
const HUD_PERIOD: Duration = Duration::from_millis(250);
/// Region outline thickness, in target pixels.
const STROKE: f32 = 2.0;

const EDGE: Color = Color::rgb8(255, 235, 59);
const WASH: Color = Color::rgba(1.0, 0.92, 0.23, 0.10);
const TILE: [Color; 4] = [
    Color::rgb8(60, 110, 220),
    Color::rgb8(220, 120, 60),
    Color::rgb8(90, 180, 120),
    Color::rgb8(180, 90, 190),
];

/// A control plus the interaction state last painted for it, so an idle frame writes nothing to the scene and
/// therefore damages nothing.
struct Button {
    id: NodeId,
    name: &'static str,
    base: Color,
    applied: InteractionState,
}

/// What the last rendered frame did, as reported by the pipeline and the compositor.
#[derive(Clone, Copy, Debug)]
struct FrameReport {
    plan: PlanKind,
    work: GpuWork,
    damage: f32,
    regions: usize,
    redrawn: usize,
    nodes: usize,
    built: usize,
    kept: usize,
}

impl FrameReport {
    fn work_label(self) -> String {
        match self.work {
            GpuWork::NoOp => "noop".into(),
            GpuWork::Partial { regions } => format!("partial({regions})"),
            GpuWork::Full => "full".into(),
            GpuWork::Skipped => "skipped".into(),
        }
    }
}

struct Demo {
    config: RuntimeConfig,
    renderer: Option<Renderer>,
    pipe: IncrementalPipeline,
    scene: Scene,
    buttons: Vec<Button>,
    mover: Option<NodeId>,
    ticker: Option<NodeId>,
    hud_a: Option<NodeId>,
    hud_b: Option<NodeId>,
    engine: InteractionEngine,
    pending: Vec<NormEvent>,
    // ---- demo switches (all live, none of them rebuilt by hand) ----
    incremental: bool,
    show_damage: bool,
    paused: bool,
    fraction: f32,
    // ---- measurement state ----
    phase: f32,
    ticks: u64,
    /// Frames drawn since the last throughput report (reset by the fps window).
    frames: u64,
    /// Frames drawn since the window opened: the cadence and the smoke-run limit both read this.
    drawn: u64,
    report: Option<FrameReport>,
    last_hud: String,
    last_outline: Vec<DamageRegion>,
    hud_at: Instant,
    fps_at: Instant,
    fps: f64,
    announced: bool,
}

impl Demo {
    fn new(config: RuntimeConfig, flags: Flags) -> Self {
        Demo {
            config,
            renderer: None,
            pipe: IncrementalPipeline::new(pipeline_config(0.5)),
            scene: Scene::new(),
            buttons: Vec::new(),
            mover: None,
            ticker: None,
            hud_a: None,
            hud_b: None,
            engine: InteractionEngine::new(),
            pending: Vec::new(),
            incremental: !flags.repaint,
            show_damage: flags.damage,
            paused: flags.paused,
            fraction: 0.5,
            phase: 0.0,
            ticks: 0,
            frames: 0,
            drawn: 0,
            report: None,
            last_hud: String::new(),
            last_outline: Vec::new(),
            hud_at: Instant::now(),
            fps_at: Instant::now(),
            fps: 0.0,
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

    /// Author the UI. Only the mover, the ticker and the HUD are ever mutated, so the rest of the scene is
    /// reusable forever — which is exactly what the damage report should show.
    fn build_scene(&mut self, viewport: Size) {
        let mut scene = Scene::new();
        let root = scene.root();
        let m = 28.0;
        scene
            .update_size(root, Size::new(viewport.width, viewport.height))
            .expect("root resizes");
        // A full-bleed background: it changes never, yet it is re-emitted inside every damaged region because
        // it contributes to those pixels. That is what makes a patch pixel-identical to a repaint.
        scene
            .add(
                NodeKind::Rectangle {
                    color: Color::rgb8(24, 26, 32),
                },
                VisualState::at(Vec2::ZERO, viewport),
            )
            .expect("background");

        scene
            .add(
                NodeKind::Text {
                    font: 0,
                    text: "DVR Incremental Rendering".into(),
                    size: 30.0,
                    color: Color::WHITE,
                },
                VisualState::at(Vec2::new(m, m), Size::new(560.0, 38.0)),
            )
            .expect("title");

        scene
            .add(
                NodeKind::Text {
                    font: 0,
                    text: "I incremental · D damage outlines · P pause · [ ] threshold · C clear caches".into(),
                    size: 15.0,
                    color: Color::rgba(1.0, 1.0, 1.0, 0.6),
                },
                VisualState::at(Vec2::new(m, m + 42.0), Size::new(viewport.width - 2.0 * m, 22.0)),
            )
            .expect("hint");

        // A row of buttons: hover, press and selection each damage one small box.
        let specs: [(&str, Color); 3] = [
            ("Accept", Color::rgb8(46, 160, 67)),
            ("Cancel", Color::rgb8(206, 74, 84)),
            ("Toggle", Color::rgb8(92, 112, 220)),
        ];
        let bw = 168.0;
        let bh = 52.0;
        let gap = 18.0;
        let row_y = m + 84.0;
        let mut buttons = Vec::new();
        for (i, (name, base)) in specs.into_iter().enumerate() {
            let x = m + i as f32 * (bw + gap);
            let id = scene
                .add(
                    NodeKind::Button {
                        label: name.into(),
                        font: 0,
                        size: 20.0,
                        bg: base,
                        fg: Color::WHITE,
                        corners: Corners::uniform(12.0),
                    },
                    VisualState::at(Vec2::new(x, row_y), Size::new(bw, bh)),
                )
                .expect("button");
            scene.set_focusable(id, true).expect("focusable");
            buttons.push(Button {
                id,
                name,
                base,
                applied: InteractionState::NONE,
            });
        }

        // The animated element: one rounded tile orbiting inside its own area.
        let mover = scene
            .add(
                NodeKind::RoundedRectangle {
                    color: Color::rgb8(70, 130, 240),
                    corners: Corners::uniform(14.0),
                },
                VisualState::at(Vec2::new(m, row_y + bh + 40.0), Size::new(96.0, 96.0)),
            )
            .expect("mover");

        // A text node whose *content* changes: a text edit damages its box, not the window.
        let ticker = scene
            .add(
                NodeKind::Text {
                    font: 0,
                    text: "ticks 0".into(),
                    size: 22.0,
                    color: Color::rgb8(255, 200, 70),
                },
                VisualState::at(
                    Vec2::new(m + 240.0, row_y + bh + 74.0),
                    Size::new(320.0, 30.0),
                ),
            )
            .expect("ticker");

        // A static decorative block, never touched again: this is the pixels a partial frame must survive.
        let block_x = viewport.width - m - 3.0 * 64.0;
        for i in 0..9 {
            scene
                .add(
                    NodeKind::RoundedRectangle {
                        color: TILE[i % 4],
                        corners: Corners::uniform(10.0),
                    },
                    VisualState::at(
                        Vec2::new(
                            block_x + (i % 3) as f32 * 68.0,
                            row_y + (i / 3) as f32 * 68.0,
                        ),
                        Size::new(56.0, 56.0),
                    ),
                )
                .expect("tile");
        }

        let hud_y = viewport.height - 76.0;
        let hud_a = scene
            .add(
                NodeKind::Text {
                    font: 0,
                    text: "warming up…".into(),
                    size: 16.0,
                    color: Color::rgba(1.0, 1.0, 1.0, 0.85),
                },
                VisualState::at(
                    Vec2::new(m, hud_y),
                    Size::new(viewport.width - 2.0 * m, 22.0),
                ),
            )
            .expect("hud a");
        let hud_b = scene
            .add(
                NodeKind::Text {
                    font: 0,
                    text: String::new(),
                    size: 16.0,
                    color: Color::rgba(1.0, 1.0, 1.0, 0.6),
                },
                VisualState::at(
                    Vec2::new(m, hud_y + 24.0),
                    Size::new(viewport.width - 2.0 * m, 22.0),
                ),
            )
            .expect("hud b");

        self.scene = scene;
        self.buttons = buttons;
        self.mover = Some(mover);
        self.ticker = Some(ticker);
        self.hud_a = Some(hud_a);
        self.hud_b = Some(hud_b);
    }

    fn name_of(&self, id: NodeId) -> Option<&'static str> {
        self.buttons.iter().find(|b| b.id == id).map(|b| b.name)
    }

    fn name_of_or_none(&self, id: Option<NodeId>) -> &'static str {
        id.and_then(|i| self.name_of(i)).unwrap_or("—")
    }

    fn handle(&mut self, action: Action) {
        match action {
            Action::Pointer(PointerSignal::Click { node, .. }) => self.toggle(node),
            Action::Focus(FocusSignal::Activate(node)) => self.toggle(node),
            _ => {}
        }
    }

    fn toggle(&mut self, id: NodeId) {
        if self.buttons.iter().any(|b| b.id == id) {
            let now = !self.engine.is_selected(id);
            self.engine.set_selected(id, now);
        }
    }

    /// The per-frame HUD. Rewritten only when it actually differs, and it stops changing when the demo is
    /// paused and idle — which is precisely when the pipeline should report a no-op.
    fn refresh_hud(&mut self) {
        if self.hud_at.elapsed() < HUD_PERIOD {
            return;
        }
        self.hud_at = Instant::now();
        let cache = self.pipe.cache_stats();
        let totals = self.pipe.totals();
        let line = match (self.incremental, self.report) {
            (false, _) => "incremental OFF — every node repainted each frame".to_string(),
            (true, None) => "waiting for the first incremental frame".to_string(),
            (true, Some(r)) => format!(
                "plan {:?} | gpu {} | damage {:.2}% of target | regions {} | nodes {}/{} redrawn",
                r.plan,
                r.work_label(),
                r.damage * 100.0,
                r.regions,
                r.redrawn,
                r.nodes,
            ),
        };
        let fps = if self.paused { 0.0 } else { self.fps };
        let second = if self.incremental {
            format!(
                "batches built {} kept {} | cache {} entries {:.0} KiB hits {} miss {} ev {} | reuse {:.1}% | frames {} full {} | thr {:.2}{} | hover {} focus {} | fps {:.0}",
                self.report.map_or(0, |r| r.built),
                self.report.map_or(0, |r| r.kept),
                cache.entries,
                cache.bytes_held as f64 / 1024.0,
                cache.hits,
                cache.misses,
                cache.evictions,
                reuse(&totals, &cache),
                totals.frames,
                totals.fulls,
                self.fraction,
                if self.paused { " PAUSED" } else { "" },
                self.name_of_or_none(self.engine.hovered()),
                self.name_of_or_none(self.engine.focused()),
                fps,
            )
        } else {
            format!(
                "threshold {:.2} | damage outlines {} | fps {:.0}",
                self.fraction,
                if self.show_damage {
                    "need incremental"
                } else {
                    "off"
                },
                fps,
            )
        };
        let text = format!("{line}\n{second}");
        if text == self.last_hud {
            return;
        }
        self.last_hud = text;
        // Two nodes, two boxes: the HUD damages only the strip it draws into. Because it is authored scene
        // state like any other text, its own damage shows up in the very numbers it reports.
        if let Some(n) = self.hud_a {
            let _ = self.scene.update_text(n, line);
        }
        if let Some(n) = self.hud_b {
            let _ = self.scene.update_text(n, second);
        }
    }

    fn summary(&self, cache: &CacheStats, totals: &CumulativeStats) -> String {
        let r = self.report.unwrap_or(FrameReport {
            plan: PlanKind::Full,
            work: GpuWork::Skipped,
            damage: 0.0,
            regions: 0,
            redrawn: 0,
            nodes: 0,
            built: 0,
            kept: 0,
        });
        format!(
            "DVR incremental_demo: {} draws | plans partial {} full {} noop {} (fell back {}) | last plan {:?} gpu {} | damage {:.2}% | regions {} | nodes {}/{} | reuse {:.1}% | batches built {} kept {} | cache {} entries {:.0} KiB hits {} miss {} ev {} | {}",
            self.drawn,
            totals.partials,
            totals.fulls,
            totals.noops,
            self.pipe.fallbacks(),
            r.plan,
            r.work_label(),
            r.damage * 100.0,
            r.regions,
            r.redrawn,
            r.nodes,
            reuse(totals, cache),
            r.built,
            r.kept,
            cache.entries,
            cache.bytes_held as f64 / 1024.0,
            cache.hits,
            cache.misses,
            cache.evictions,
            if self.incremental {
                "incremental on"
            } else {
                "incremental off — classic clear/paint/present loop"
            },
        )
    }
}

/// A reuse percentage from the two sources that agree on it: the pipeline's node tallies, or the cache's
/// hit/miss counters when no frame has been tallied yet.
fn reuse(totals: &CumulativeStats, cache: &CacheStats) -> f64 {
    if totals.frames > 0 {
        totals.reuse_ratio() as f64 * 100.0
    } else {
        let t = cache.hits + cache.misses;
        if t == 0 {
            0.0
        } else {
            cache.hits as f64 * 100.0 / t as f64
        }
    }
}

/// Hollow outlines plus a light wash over each damaged region, in target pixels.
fn outline(regions: &[DamageRegion]) -> Vec<SceneCommand> {
    let mut out = Vec::with_capacity(regions.len() * 5);
    for r in regions {
        let (w, h) = (r.width as f32, r.height as f32);
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        let (x, y) = (r.x as f32, r.y as f32);
        out.push(SceneCommand::Rect {
            rect: Rect::new(x, y, w, h),
            color: WASH,
        });
        out.push(SceneCommand::Rect {
            rect: Rect::new(x, y, w, STROKE),
            color: EDGE,
        });
        out.push(SceneCommand::Rect {
            rect: Rect::new(x, y + h - STROKE, w, STROKE),
            color: EDGE,
        });
        out.push(SceneCommand::Rect {
            rect: Rect::new(x, y, STROKE, h),
            color: EDGE,
        });
        out.push(SceneCommand::Rect {
            rect: Rect::new(x + w - STROKE, y, STROKE, h),
            color: EDGE,
        });
    }
    out
}

fn no_images() -> HashMap<ResourceId, ImageHandle> {
    HashMap::new()
}

/// Pipeline tuning for the demo. `scale` is 1.0 because the renderer draws snapshot coordinates straight into
/// target pixels; damage is therefore measured in the same space it is patched in.
fn pipeline_config(full_redraw_fraction: f32) -> IncrementalConfig {
    IncrementalConfig {
        merge: MergeConfig {
            gap: 8,
            blowup: 1.6,
            max_regions: 24,
        },
        scheduler: SchedulerConfig {
            full_redraw_fraction,
            max_regions: 24,
        },
        scale: 1.0,
        cache_budget: 4 * 1024 * 1024,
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
        // The target the compositor patches only exists when incremental rendering is on.
        renderer.set_incremental(self.incremental);
        self.build_scene(ctx.logical_size());
        println!(
            "DVR incremental_demo: incremental pipeline live on a {}x{} surface (I toggles, D outlines, P pauses)",
            phys.0, phys.1
        );
        self.renderer = Some(renderer);
        Ok(())
    }

    fn on_resize(&mut self, ctx: &WindowContext) -> Result<()> {
        let (w, h) = ctx.physical_size();
        if let Some(r) = self.renderer.as_mut() {
            r.resize(w, h);
        }
        // The background and the HUD strip are pinned to the viewport, so the scene follows the window.
        let size = ctx.logical_size();
        let root = self.scene.root();
        let _ = self
            .scene
            .update_size(root, Size::new(size.width, size.height));
        let m = 28.0;
        let hud_y = size.height - 76.0;
        for (i, n) in [self.hud_a, self.hud_b].into_iter().enumerate() {
            if let Some(n) = n {
                let _ = self
                    .scene
                    .update_position(n, Vec2::new(m, hud_y + i as f32 * 24.0));
            }
        }
        // A resize changed the target's shape, so no pixel of the old frame is reusable. The compositor already
        // dropped validity; clearing the cache keeps the reported numbers honest about why the next frame is full.
        self.last_outline.clear();
        Ok(())
    }

    fn on_scale_factor(&mut self, ctx: &WindowContext) -> Result<()> {
        self.on_resize(ctx)
    }

    fn on_normalized(&mut self, _ctx: &WindowContext, event: NormEvent) -> Result<()> {
        self.pending.push(event);
        Ok(())
    }

    fn on_draw(&mut self, ctx: &WindowContext) -> Result<()> {
        let _ = ctx;
        if self.renderer.is_none() {
            return Ok(());
        }

        // 1. Interpret queued input against the current structure, then react outside the engine.
        let structure = self.scene.snapshot();
        for event in std::mem::take(&mut self.pending) {
            if let NormEvent::KeyDown { key, .. } = event {
                self.on_key(key);
            }
            for action in self.engine.process(event, &structure) {
                self.handle(action);
            }
        }

        // 2. Interaction state → authored appearance, written only on change so idle frames stay clean.
        for b in self.buttons.iter_mut() {
            let state = self.engine.state_of(b.id);
            if state != b.applied {
                let _ = self.scene.update_appearance(b.id, style_for(state, b.base));
                b.applied = state;
            }
        }

        // 3. Animation: one orbiting tile, plus a text node rewritten on a cadence so a text edit's damage is
        //    visible as its own small region rather than as a full-window repaint.
        if !self.paused {
            self.phase += 0.025;
            self.ticks += 1;
            if let Some(m) = self.mover {
                let x = 28.0 + (self.phase.cos() * 0.5 + 0.5) * 260.0;
                let y = 250.0 + (self.phase.sin() * 0.5 + 0.5) * 120.0;
                let _ = self.scene.update_position(m, Vec2::new(x, y));
            }
            if let Some(t) = self.ticker {
                if self.ticks % 15 == 0 {
                    let _ = self.scene.update_text(t, format!("ticks {}", self.ticks));
                }
            }
        }

        // 4. HUD, built from the previous frame's measurements so it never needs a second snapshot.
        self.refresh_hud();

        // 5. One frame, either shape. `renderer` and `pipe` are separate fields, and the pipeline needs both
        //    at once, so this step borrows them by destructuring rather than through `self`.
        let snapshot = self.scene.snapshot();
        let images = no_images();
        {
            let Demo {
                renderer,
                pipe,
                report,
                announced,
                last_outline,
                show_damage,
                drawn,
                incremental,
                ..
            } = self;
            let renderer = renderer.as_mut().expect("renderer built in on_ready");
            if *incremental {
                let outcome = pipe.render(renderer, &snapshot, &images)?;
                let now = FrameReport {
                    plan: outcome.plan.kind,
                    work: outcome.report.work,
                    damage: outcome.stats.damage_ratio,
                    regions: outcome.plan.regions.len(),
                    redrawn: outcome.stats.nodes_redrawn,
                    nodes: outcome.stats.nodes_total,
                    built: outcome.batches_built,
                    kept: outcome.batches_kept,
                };
                // The compositor's report is the authority: a plan the GPU could not honour arrives here as
                // `full`, with `fell_back` set, never as a partial that quietly drew nothing.
                if now.work != GpuWork::Skipped {
                    *report = Some(now);
                }
                if !*announced && now.work != GpuWork::Skipped {
                    *announced = true;
                    println!(
                        "DVR incremental_demo: first incremental frame — plan {:?}, gpu {}, {} region(s), {} of {} nodes redrawn, batches built {} kept {}",
                        now.plan,
                        now.work_label(),
                        now.regions,
                        now.redrawn,
                        now.nodes,
                        now.built,
                        now.kept,
                    );
                }
                // Outlines are drawn over the target, so refreshing them is a full-repaint event by design.
                if *show_damage && *drawn % OVERLAY_EVERY == 0 {
                    let regions = &outcome.plan.regions;
                    if regions.as_slice() != last_outline.as_slice() {
                        let commands = outline(regions);
                        renderer.set_overlay(&commands, &images);
                        *last_outline = regions.clone();
                    }
                }
            } else {
                // The Milestone-1…4 loop, unchanged: clear, project every node, present.
                renderer.clear_frame();
                renderer.paint_scene(&snapshot, &images);
                renderer.present()?;
            }
        }

        // 6. Acknowledge exactly what rendered, keeping edits made while the frame was in flight.
        self.scene.acknowledge(&snapshot);
        self.frames += 1;
        self.drawn += 1;

        // 7. Throughput report, so `I` off/on can be compared on the same content.
        let dt = self.fps_at.elapsed();
        if dt >= Duration::from_millis(1000) {
            self.fps = self.frames as f64 / dt.as_secs_f64();
            println!(
                "DVR incremental_demo: {:.0} fps | {}",
                self.fps,
                self.pipe_frame_label()
            );
            self.frames = 0;
            self.fps_at = Instant::now();
        }

        if let Some(limit) = frame_limit() {
            if self.drawn >= limit {
                let cache = self.pipe.cache_stats();
                let totals = self.pipe.totals();
                println!("{}", self.summary(&cache, &totals));
                return Err(Error::Config(SMOKE_DONE.into()));
            }
        }
        Ok(())
    }
}

impl Demo {
    /// A short label for the console report: what the last frame's GPU work was.
    fn pipe_frame_label(&self) -> String {
        match (self.incremental, self.report) {
            (false, _) => "repaint".into(),
            (true, Some(r)) => r.work_label(),
            (true, None) => "—".into(),
        }
    }

    fn on_key(&mut self, key: Key) {
        match key {
            Key::Char('i') => {
                self.incremental = !self.incremental;
                if let Some(r) = self.renderer.as_mut() {
                    r.set_incremental(self.incremental);
                }
                self.last_outline.clear();
                println!(
                    "DVR incremental_demo: incremental {} (the other path is the pre-Milestone-5 frame loop)",
                    if self.incremental {
                        "on — damaged regions only"
                    } else {
                        "off — every node repainted"
                    }
                );
            }
            Key::Char('d') => {
                self.show_damage = !self.show_damage;
                if !self.show_damage {
                    self.last_outline.clear();
                    if let Some(r) = self.renderer.as_mut() {
                        r.set_overlay(&[], &no_images());
                    }
                }
                println!(
                    "DVR incremental_demo: damage outlines {}{}",
                    if self.show_damage {
                        "on — each refresh costs a full repaint"
                    } else {
                        "off"
                    },
                    if self.show_damage && !self.incremental {
                        " (needs incremental on to be drawn)"
                    } else {
                        ""
                    },
                );
            }
            Key::Char('p') => {
                self.paused = !self.paused;
                println!(
                    "DVR incremental_demo: animation {} — with nothing changing, frames should plan noop",
                    if self.paused { "paused" } else { "running" }
                );
            }
            Key::Char('c') => {
                {
                    let Demo { renderer, pipe, .. } = self;
                    if let Some(r) = renderer.as_mut() {
                        pipe.invalidate(r);
                    }
                }
                self.last_outline.clear();
                println!(
                    "DVR incremental_demo: caches, baseline and target pixels dropped — next frame is full"
                );
            }
            Key::Char('[') | Key::Char(']') => {
                let step = if key == Key::Char('[') { -0.05 } else { 0.05 };
                self.fraction = (self.fraction + step).clamp(0.01, 0.95);
                self.pipe.set_scheduler(SchedulerConfig {
                    full_redraw_fraction: self.fraction,
                    max_regions: 24,
                });
                println!(
                    "DVR incremental_demo: full-repaint threshold now {:.2} of the target (no target invalidation)",
                    self.fraction
                );
            }
            _ => {}
        }
    }
}

/// Renderer-independent style bridge: authored base plus transient interaction state.
fn style_for(state: InteractionState, base: Color) -> Color {
    if state.disabled() {
        return Color::rgb8(66, 68, 76);
    }
    let mut c = base;
    if state.pressed() {
        c = Color::rgba(c.r * 0.62, c.g * 0.62, c.b * 0.62, c.a);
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

const SMOKE_DONE: &str = "demo frame limit reached";

/// Start-state overrides for scripted runs: `DVR_DEMO_FLAGS=repaint,paused,damage`. Every one of these is also
/// a live key, so this exists purely so the alternate paths can be exercised with nobody at the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Flags {
    repaint: bool,
    paused: bool,
    damage: bool,
}

fn flags() -> Flags {
    let raw = std::env::var("DVR_DEMO_FLAGS").unwrap_or_default();
    let mut out = Flags::default();
    for word in raw.split([',', ';', ' ']) {
        match word.trim().to_ascii_lowercase().as_str() {
            "repaint" | "classic" | "off" => out.repaint = true,
            "paused" | "pause" => out.paused = true,
            "damage" | "outlines" | "viz" => out.damage = true,
            _ => {}
        }
    }
    out
}

/// Optional frame limit for scripted smoke runs. Reaching it exits through the only channel a delegate has
/// (an `Err` from a callback), which `main` turns back into a clean exit code.
fn frame_limit() -> Option<u64> {
    std::env::var("DVR_DEMO_FRAMES")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
}

fn main() {
    let config = RuntimeConfig::new("DVR - incremental_demo", Size::new(900.0, 620.0))
        .with_clear_color(Color::rgb8(24, 26, 32));
    let mut demo = Demo::new(config.clone(), flags());
    let limit = frame_limit().unwrap_or(0);
    if let Err(e) = run(config, &mut demo) {
        if format!("{e}").contains(SMOKE_DONE) {
            println!("DVR incremental_demo: smoke run complete ({limit} frames)");
            return;
        }
        eprintln!("DVR error: {e}");
        std::process::exit(1);
    }
}
