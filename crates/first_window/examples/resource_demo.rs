//! # resource_demo
//!
//! Milestone 6's resource and asset lifecycle engine, running in front of a real surface. Every tile in the
//! window is backed by a *logical* resource owned by a [`ResourceHost`] — an id, a state, a version, a byte
//! count — and the texture it draws with is owned by [`Renderer`]'s GPU store, which the logical engine never
//! names. That split is the whole point of the milestone, so this example shows both halves at once: the tiles
//! are the device side, the HUD is the logical side, and the keys move resources through the states an ordinary
//! application only hits in production.
//!
//! ## How a tile gets its pixels
//!
//! ```text
//! register(Image) ─▶ Unregistered ─▶ submit_file ─▶ Loading ─▶ poll() ─▶ Decoded
//!        │                                                              │
//!        │  referenced by a scene node                   sync_resources ┴─▶ UploadPending ─▶ Ready
//!        ▼                                                                          │
//!    (the scene id is the handle packed into a u64: no conversion table, anywhere)  │
//!                                                                                   ▼
//!                            budget or explicit eviction ◀── EvictionPending ── reconcile() ──▶ reload
//! ```
//!
//! Each tile's rounded plate is painted in the colour of its resource's current [`ResourceState`], and the
//! texture is drawn over it as soon as one exists. So **the plate colour you can see is the lifecycle**: blue
//! means a worker is decoding, amber means the bytes are in the CPU store with no texture yet, green means
//! realized. Nothing is simulated — the colour comes out of the registry.
//!
//! ## What to look at
//!
//! * At startup 13 resources are registered. Twelve tiles load from PNG files written to the temp directory
//!   through two worker threads and a 32-deep queue, and they share only **four** distinct contents, so the
//!   store makes four textures: the sync report's uploads plus reuses add up to twelve, and the dedup line
//!   counts the bytes that were never allocated. The hero tile is different on purpose — its pixels were
//!   generated in memory and retained synchronously, so it has nothing to re-read.
//! * `N` registers four more tiles while you watch. They arrive over the following frames and cost **no**
//!   decodes and **no** textures, because their content already exists.
//! * `E` asks the eviction policy what it would do under the live budget, then tightens it so the question has to
//!   be answered. With every tile still drawn the answer is "nothing": a referenced resource is not a candidate,
//!   and the plan's skip counts report that. Press `H` first and the hidden tiles become victims — their
//!   textures are destroyed, their CPU copies go, and `reconcile()` re-reads the file they came from, so the
//!   tile comes back on its own with the same id and a higher version.
//! * `G` un-guards the hero for the length of one eviction. The policy *can* name its CPU copy — a texture is
//!   resident, so the bytes look redundant — and the host then declines to drop them. The copy stays, the budget
//!   stays unmet, and both are counted rather than hidden. That declination is the rule which stops an asset from
//!   being forgotten into permanent undrawability.
//! * `U` replaces one tile's bytes with another file's. The tile keeps drawing the *old* picture until the new
//!   decode lands — an update never shows a half-loaded asset — and then the version bump arrives in the
//!   frame's resource damage, which is Milestone 5's own accounting rather than a second one.
//! * `F` swaps the font resource's bytes. The face index every text node refers to does not move; the shapes
//!   behind it are retired and re-rasterized, and the text that used them is damaged.
//! * `D` runs the device-loss boundary in both halves: every texture is given up, every logical resource
//!   survives, the device is rebuilt, and the next sync re-realizes the tiles. The pictures blink out and come
//!   back without a single id changing.
//! * `X` retires tiles for good: the nodes go, the references go, the resource is unregistered and the next
//!   sync destroys the texture — while any tile sharing that texture keeps drawing.
//! * `I` switches between the incremental frame loop (where resource changes become damaged regions) and the
//!   classic clear/paint/present loop, which caches nothing and so owes no resource damage.
//!
//! Keys: `N` add tiles · `H` hide (drop references) · `S` show again · `E` force eviction · `G` declination
//! without a reload · `X` retire tiles · `U` replace content · `F` replace font · `D` device loss and recovery ·
//! `I` incremental on/off · `R` print the engine's full report.
//!
//! ## Smoke run
//!
//! `DVR_DEMO_FRAMES=260` renders that many frames, prints the report and exits 0. `DVR_DEMO_FLAGS=auto` scripts
//! the keys above onto fixed frames, so the whole lifecycle — load, dedup, hide, evict, reload, update, font
//! swap, device loss, declination, retire — runs with nobody at the window. `classic` starts on the Milestone-1
//! frame loop.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dvr_core::{Color, Corners, Error, Result, RuntimeConfig, Size, Vec2};
use dvr_input::{InputEvent as NormEvent, Key};
use dvr_render::{
    AssetBudget, AssetOrigin, DecodedImage, DeviceStats, EvictionPolicy, GpuSyncReport,
    ImageHandle, IncrementalConfig, IncrementalPipeline, LoaderConfig, MemoryBudget, MergeConfig,
    Renderer, ResourceHandle, ResourceHost, ResourceKind, ResourceState, SchedulerConfig,
    SubmitOutcome,
};
use dvr_scene::{NodeId, NodeKind, ResourceId, Scene, VisualState};
use dvr_window::{WindowContext, WindowDelegate, run};

/// Tiles at startup. Twelve of them over four contents: the reuse the HUD reports is arithmetic, not luck.
const TILES: usize = 12;
/// Distinct generated images. Tile `i` draws variant `i % VARIANTS`.
const VARIANTS: usize = 4;
/// The most tiles the layout has room for.
const MAX_TILES: usize = 16;
/// Tiles added, hidden or retired per keypress, so one press changes something visible.
const STEP: usize = 4;
/// Tile edge in scene units. The PNGs are the same size, so a tile samples 1:1.
const CELL: f32 = 96.0;
/// Hero edge. Its pixels are generated at this size, which no tile shares.
const HERO: u32 = 180;
/// Grid origin and spacing, in the same authored units as everything else.
const MARGIN: f32 = 26.0;
const GRID_Y: f32 = MARGIN + 86.0;
const GAP: f32 = 14.0;
/// How often the HUD text is rewritten. It is a scene node, so each rewrite is real damage to its own box.
const HUD_PERIOD: Duration = Duration::from_millis(250);

/// Plate colour per lifecycle state: the visible form of the registry's answer.
fn state_color(state: ResourceState) -> Color {
    match state {
        ResourceState::Unregistered => Color::rgb8(74, 78, 90),
        ResourceState::Loading => Color::rgb8(70, 130, 240),
        ResourceState::Decoded => Color::rgb8(232, 180, 70),
        ResourceState::UploadPending => Color::rgb8(240, 140, 60),
        ResourceState::Ready => Color::rgb8(78, 196, 120),
        ResourceState::EvictionPending => Color::rgb8(170, 110, 220),
        ResourceState::Failed => Color::rgb8(210, 80, 90),
        ResourceState::Released => Color::rgb8(40, 42, 50),
    }
}

/// One tile: the scene nodes that show it and the logical resource that feeds them.
///
/// The two are deliberately separate fields. Node ids mean nothing to the engine and a handle means nothing to
/// the scene; only this demo relates them, which is exactly the relationship an application has.
struct Tile {
    resource: ResourceHandle,
    /// The id the *scene* uses: the handle packed into a `u64`. No conversion table exists anywhere.
    scene_id: ResourceId,
    plate: NodeId,
    image: NodeId,
    /// Which generated file this tile asks for, or `None` for content retained in memory.
    variant: Option<usize>,
    /// The origin the engine recorded, so a reload after eviction needs no application memory.
    origin: Option<String>,
    /// Whether this demo still holds the reference its nodes earn.
    referenced: bool,
    hidden: bool,
    /// The plate colour last written, so an idle frame writes nothing and therefore damages nothing.
    painted: Option<ResourceState>,
    /// The texture drawn last frame, so a replacement is counted rather than asserted.
    shown: Option<ImageHandle>,
}

/// A lifecycle operation, reachable by key or by the smoke script so both paths run the same code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cmd {
    Add,
    Hide,
    Show,
    Evict,
    Refuse,
    Retire,
    Update,
    Font,
    Loss,
    Report,
}

struct Demo {
    config: RuntimeConfig,
    renderer: Option<Renderer>,
    host: ResourceHost,
    pipe: IncrementalPipeline,
    scene: Scene,
    tiles: Vec<Tile>,
    /// The font is a resource like any other: nodes hold its face index, the engine holds its bytes.
    font: Option<ResourceHandle>,
    face: Option<u32>,
    hud: [Option<NodeId>; 3],
    hud_text: [String; 3],
    /// The budget the demo runs under, so a forced eviction can put it back exactly.
    budget: MemoryBudget,
    paths: Vec<String>,
    dir: PathBuf,
    fonts: Vec<(String, PathBuf)>,
    font_at: usize,
    pending: Vec<NormEvent>,
    // ---- demo switches and measurement state ----
    incremental: bool,
    auto: bool,
    last_sync: GpuSyncReport,
    sync_us: f64,
    retired: usize,
    work: String,
    plan: String,
    regions: usize,
    changed: usize,
    /// Nodes the last frame owed a repaint to, because a resource moved under them (§16).
    damage: usize,
    announced: bool,
    hud_at: Instant,
    fps_at: Instant,
    frames: u64,
    drawn: u64,
    fps: f64,
}

impl Demo {
    fn new(config: RuntimeConfig, flags: Flags) -> Self {
        // Explicit budgets, because an example that never runs out of memory never shows an eviction.
        let budget = MemoryBudget {
            max_cpu_bytes: 6 * 1024 * 1024,
            max_gpu_bytes: 8 * 1024 * 1024,
            max_resource_bytes: 1024 * 1024,
        };
        let assets = AssetBudget {
            max_total_bytes: 8 * 1024 * 1024,
            max_asset_bytes: 2 * 1024 * 1024,
        };
        let host = ResourceHost::with_memory(budget, assets, EvictionPolicy::LeastRecentlyUsed)
            .with_loader(LoaderConfig {
                workers: 2,
                queue_capacity: 32,
                limits: Default::default(),
            });
        Demo {
            config,
            renderer: None,
            host,
            pipe: IncrementalPipeline::new(IncrementalConfig {
                merge: MergeConfig {
                    gap: 8,
                    blowup: 1.6,
                    max_regions: 24,
                },
                scheduler: SchedulerConfig {
                    full_redraw_fraction: 0.5,
                    max_regions: 24,
                },
                scale: 1.0,
                cache_budget: 4 * 1024 * 1024,
            }),
            scene: Scene::new(),
            tiles: Vec::new(),
            font: None,
            face: None,
            hud: [None, None, None],
            hud_text: [String::new(), String::new(), String::new()],
            budget,
            paths: Vec::new(),
            dir: PathBuf::new(),
            fonts: Vec::new(),
            font_at: 0,
            pending: Vec::new(),
            incremental: !flags.repaint,
            auto: flags.auto,
            last_sync: GpuSyncReport::default(),
            sync_us: 0.0,
            retired: 0,
            work: "—".into(),
            plan: "—".into(),
            regions: 0,
            changed: 0,
            damage: 0,
            announced: false,
            hud_at: Instant::now(),
            fps_at: Instant::now(),
            frames: 0,
            drawn: 0,
            fps: 0.0,
        }
    }

    /// The temp directory the tiles load from. Real files, because the asynchronous path — read, decode,
    /// validate, hand back over a channel — is the thing being demonstrated.
    fn asset_dir() -> PathBuf {
        std::env::temp_dir().join("dvr_resource_demo")
    }

    /// Write the source images once. Each is unmistakably its own picture, so a wrong texture on a tile is
    /// visible on screen rather than a subtle pixel difference.
    fn write_assets(dir: &Path) -> std::io::Result<Vec<String>> {
        std::fs::create_dir_all(dir)?;
        let mut out = Vec::with_capacity(VARIANTS);
        for v in 0..VARIANTS {
            let path = dir.join(format!("tile_{v}.png"));
            std::fs::write(&path, tile_png(v))?;
            out.push(path.display().to_string());
        }
        Ok(out)
    }

    /// Every font this demo can swap between, so `F` has somewhere to go.
    fn system_fonts() -> Vec<(String, PathBuf)> {
        let root = std::env::var("WINDIR")
            .or_else(|_| std::env::var("SystemRoot"))
            .unwrap_or_else(|_| "C:\\Windows".to_string());
        let dir = Path::new(&root).join("Fonts");
        let mut found = Vec::new();
        for name in [
            "segoeui.ttf",
            "arial.ttf",
            "georgia.ttf",
            "verdana.ttf",
            "tahoma.ttf",
            "cour.ttf",
        ] {
            let path = dir.join(name);
            if path.is_file() {
                found.push((name.to_string(), path));
            }
        }
        found
    }

    /// The engine's own answer to "what do I have": counts, bytes, dedup, reuse, evictions, device numbers.
    fn print_report(&self, why: &str) {
        let device = match self.renderer.as_ref() {
            Some(r) => r.device_stats(),
            None => DeviceStats::default(),
        };
        println!("DVR resource_demo: {why}");
        for line in self.host.report(device).lines() {
            println!("  {line}");
        }
    }

    /// Grid position of tile `i`: four columns, then a new row.
    fn slot_at(i: usize) -> Vec2 {
        let x = MARGIN + HERO as f32 + 24.0;
        Vec2::new(
            x + (i % 4) as f32 * (CELL + GAP),
            GRID_Y + (i / 4) as f32 * (CELL + GAP),
        )
    }

    /// Author the chrome. Tiles add their own nodes as they are registered, which is the point.
    fn build_scene(&mut self, viewport: Size, face: u32) {
        let mut scene = Scene::new();
        let root = scene.root();
        let m = MARGIN;
        scene
            .update_size(root, Size::new(viewport.width, viewport.height))
            .expect("root resizes");
        scene
            .add(
                NodeKind::Rectangle {
                    color: Color::rgb8(22, 24, 30),
                },
                VisualState::at(Vec2::ZERO, viewport),
            )
            .expect("background");
        let lines: [(&str, f32, f32, Color); 3] = [
            ("DVR Resource Lifecycle", 28.0, 34.0, Color::WHITE),
            (
                "N add · H hide · S show · E evict · G refuse · X retire · U update · F font · D device loss · I incremental · R report",
                14.0,
                20.0,
                Color::rgba(1.0, 1.0, 1.0, 0.55),
            ),
            (
                "plate colour = resource state: grey unregistered · blue loading · amber decoded · orange uploading · green ready · purple evicting · red failed",
                13.0,
                18.0,
                Color::rgba(1.0, 1.0, 1.0, 0.4),
            ),
        ];
        for (i, (text, size, height, color)) in lines.into_iter().enumerate() {
            scene
                .add(
                    NodeKind::Text {
                        font: face,
                        text: text.into(),
                        size,
                        color,
                    },
                    VisualState::at(
                        Vec2::new(m, m + i as f32 * 22.0),
                        Size::new((viewport.width - 2.0 * m).max(1.0), height),
                    ),
                )
                .expect("header");
        }
        scene
            .add(
                NodeKind::Text {
                    font: face,
                    text: "generated in memory".into(),
                    size: 13.0,
                    color: Color::rgba(1.0, 1.0, 1.0, 0.5),
                },
                VisualState::at(
                    Vec2::new(m, GRID_Y + HERO as f32 + 8.0),
                    Size::new(200.0, 18.0),
                ),
            )
            .expect("hero caption");

        // The HUD strip, pinned to the bottom of the viewport.
        let y = (viewport.height - 92.0).max(GRID_Y + HERO as f32 + 40.0);
        for (i, hud) in self.hud.iter_mut().enumerate() {
            let node = scene
                .add(
                    NodeKind::Text {
                        font: face,
                        text: String::new(),
                        size: 14.0,
                        color: Color::rgba(1.0, 1.0, 1.0, 0.75),
                    },
                    VisualState::at(
                        Vec2::new(m, y + i as f32 * 22.0),
                        Size::new((viewport.width - 2.0 * m).max(1.0), 18.0),
                    ),
                )
                .expect("hud line");
            *hud = Some(node);
        }
        self.scene = scene;
    }

    /// Register one resource, draw it at `slot`, and ask the loader for a file.
    ///
    /// The reference is taken before the load rather than after it: the node exists from now on, so the
    /// resource must not be evictable while it is on screen — which is what makes `E` a no-op until `H` says
    /// otherwise.
    fn add_tile(&mut self, index: usize, variant: usize, path: String) -> Option<()> {
        let id = self.host.register(ResourceKind::Image);
        let scene_id = self.host.scene_id(id)?;
        let _ = self.host.reference(id);
        let at = Self::slot_at(index);
        let plate = self
            .scene
            .add(
                NodeKind::RoundedRectangle {
                    color: state_color(ResourceState::Unregistered),
                    corners: Corners::uniform(10.0),
                },
                VisualState::at(at, Size::new(CELL, CELL)),
            )
            .ok()?;
        let image = self
            .scene
            .add(
                NodeKind::Image { resource: scene_id },
                VisualState::at(at, Size::new(CELL, CELL)),
            )
            .ok()?;
        let how = match self.host.submit_file(id, path.clone()) {
            Ok(SubmitOutcome::Scheduled) => "decode scheduled",
            Ok(SubmitOutcome::Retained { .. }) => "content already retained",
            Ok(SubmitOutcome::Waiting { .. }) => "sharing an in-flight decode",
            Err(e) => {
                println!("DVR resource_demo: tile {index} refused at submission: {e}");
                "refused"
            }
        };
        self.tiles.push(Tile {
            resource: id,
            scene_id,
            plate,
            image,
            variant: Some(variant),
            origin: Some(path.clone()),
            referenced: true,
            hidden: false,
            painted: Some(ResourceState::Unregistered),
            shown: None,
        });
        println!(
            "DVR resource_demo: tile {index} registered as {id} — {how} from {}",
            short(&path)
        );
        Some(())
    }

    /// Retain the hero's pixels without a loader: the embedded-asset path, and the one asset in the window that
    /// eviction must never drop the CPU copy of, because there is nothing to copy them back from.
    fn add_hero(&mut self) -> Option<()> {
        let id = self.host.register(ResourceKind::Image);
        let scene_id = self.host.scene_id(id)?;
        let decoded = DecodedImage::new(HERO, HERO, hero_rgba(HERO)).ok()?;
        let encoded = u64::from(HERO) * u64::from(HERO) * 4;
        self.host.store_image(id, decoded, None, encoded).ok()?;
        let _ = self.host.reference(id);
        let at = Vec2::new(MARGIN, GRID_Y);
        let plate = self
            .scene
            .add(
                NodeKind::RoundedRectangle {
                    color: state_color(ResourceState::Unregistered),
                    corners: Corners::uniform(12.0),
                },
                VisualState::at(at, Size::new(HERO as f32, HERO as f32)),
            )
            .ok()?;
        let image = self
            .scene
            .add(
                NodeKind::Image { resource: scene_id },
                VisualState::at(at, Size::new(HERO as f32, HERO as f32)),
            )
            .ok()?;
        self.tiles.push(Tile {
            resource: id,
            scene_id,
            plate,
            image,
            variant: None,
            origin: None,
            referenced: true,
            hidden: false,
            painted: Some(ResourceState::Unregistered),
            shown: None,
        });
        println!(
            "DVR resource_demo: hero registered as {id} and retained synchronously (no origin)"
        );
        Some(())
    }

    // ---- lifecycle operations -------------------------------------------------

    /// `N`: register and load more tiles. The content they share already exists, so the interesting number is
    /// how few uploads the next sync makes.
    fn add_tiles(&mut self) {
        // The hero has no variant: it is not part of the grid, so it does not count against the layout.
        let start = self.tiles.iter().filter(|t| t.variant.is_some()).count();
        if start >= MAX_TILES {
            println!("DVR resource_demo: {MAX_TILES} tiles is all the layout has room for");
            return;
        }
        for index in start..(start + STEP).min(MAX_TILES) {
            let variant = index % VARIANTS;
            let Some(path) = self.paths.get(variant).cloned() else {
                println!("DVR resource_demo: variant {variant} has no file on disk");
                continue;
            };
            if self.add_tile(index, variant, path).is_none() {
                println!("DVR resource_demo: tile {index} could not be laid out");
            }
        }
    }

    /// `H` / `S`: stop and start drawing tiles. The resources survive untouched — hiding a tile is not
    /// unloading one — but the reference count is what the policy reads, so this decides what `E` may do.
    fn set_hidden(&mut self, hidden: bool) {
        let mut moved = 0;
        for tile in self
            .tiles
            .iter_mut()
            .filter(|t| t.variant.is_some() && t.hidden != hidden)
        {
            if moved >= STEP {
                break;
            }
            let _ = self.scene.update_visibility(tile.image, !hidden);
            let _ = self.scene.update_visibility(tile.plate, !hidden);
            tile.hidden = hidden;
            if hidden && tile.referenced {
                let _ = self.host.release(tile.resource);
                tile.referenced = false;
                moved += 1;
            } else if !hidden && !tile.referenced {
                let _ = self.host.reference(tile.resource);
                tile.referenced = true;
                moved += 1;
            }
        }
        if moved == 0 {
            println!(
                "DVR resource_demo: tiles already {}",
                if hidden { "hidden" } else { "shown" }
            );
            return;
        }
        println!(
            "DVR resource_demo: {moved} tile(s) {} — references {}, so the policy sees them as {}",
            if hidden { "hidden" } else { "shown" },
            if hidden { "dropped" } else { "taken" },
            if hidden { "evictable" } else { "protected" }
        );
    }

    /// `E`: ask the policy what it would do under the live budget, then tighten it so the answer is forced.
    ///
    /// Two rules are on show. A referenced resource is never a candidate, which is why the skip counts can be
    /// non-zero while the budget is breached; and dropping reloadable content is cheap and reversible — the tile
    /// loses its texture, its origin brings the bytes back, and no id changes on the way.
    fn evict(&mut self) {
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        let before = self.host.stats(renderer.device_stats());
        let plan = self.host.plan();
        println!(
            "DVR resource_demo: budget {:.2} MiB cpu, {:.2} MiB held — within budget {}; proposal {} victim(s) of {} considered, skipped referenced {} in-flight {} sole-copy {} empty {}",
            before.budget_cpu_bytes as f64 / (1024.0 * 1024.0),
            before.cpu_bytes as f64 / (1024.0 * 1024.0),
            before.within_budget(),
            plan.len(),
            plan.considered,
            plan.skipped.referenced,
            plan.skipped.in_flight,
            plan.skipped.sole_copy,
            plan.skipped.empty,
        );
        // Force the shortfall: half of what is retained, which no plan can meet without dropping something.
        let tiny = MemoryBudget {
            max_cpu_bytes: (before.cpu_bytes / 2).max(1),
            max_gpu_bytes: (before.estimated_gpu_bytes / 2).max(1),
            max_resource_bytes: u64::MAX,
        };
        let refusals = self.host.counters().retention_refusals;
        self.host.set_budget(tiny);
        let dropped = self.host.evict_to_fit();
        let report = renderer.sync_resources(&mut self.host);
        self.host.set_budget(self.budget);
        println!(
            "DVR resource_demo: eviction released {dropped} CPU copy/copies, destroyed {} texture(s) ({} charge(s) moved instead), {} left holding {} KiB; {} declination(s) were content with nothing to re-read",
            report.releases,
            report.charges_moved,
            report.objects,
            report.bytes_held / 1024,
            self.host.counters().retention_refusals - refusals,
        );
        if dropped == 0 {
            println!(
                "DVR resource_demo: nothing could be dropped — every asset is referenced or irreplaceable. Press H, then E."
            );
        } else if report.releases == 0 {
            // The other thing an eviction demo has to get right: reclaiming an asset a neighbour is still drawing
            // takes the bytes, never the picture.
            println!(
                "DVR resource_demo: no texture was destroyed — the tiles that shared that content are still drawing it, so the object stays and only its CPU copy went."
            );
        }
        self.last_sync = report;
    }

    /// `G`: the one asset nothing can re-read, un-guarded under a ceiling it cannot meet.
    ///
    /// The policy is allowed to propose this drop — while the texture is resident the CPU copy looks redundant —
    /// and the host refuses it, because the device object is not durable: a loss, an eviction or a budget change
    /// would leave a resource that exists in the registry and can never be drawn again. So the bytes stay, the
    /// budget stays breached, and the breach is reported instead of being paid for with content.
    fn refuse(&mut self) {
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        let Some(index) = self.tiles.iter().position(|t| t.variant.is_none()) else {
            println!("DVR resource_demo: the hero is gone, so every asset here can be re-read");
            return;
        };
        let id = self.tiles[index].resource;
        let before = self.host.stats(renderer.device_stats());
        let refusals = self.host.counters().retention_refusals;
        // Dropping the reference is what stopping to draw the tile would do. It is held again the moment the
        // eviction is over, so the only window in which the hero is a candidate is the measurement itself.
        let _ = self.host.release(id);
        let tiny = MemoryBudget {
            max_cpu_bytes: (before.cpu_bytes / 4).max(1),
            max_gpu_bytes: u64::MAX,
            max_resource_bytes: u64::MAX,
        };
        self.host.set_budget(tiny);
        let dropped = self.host.evict_to_fit();
        let resident = self.host.assets().used_bytes();
        let declined = self.host.counters().retention_refusals - refusals;
        self.host.set_budget(self.budget);
        let _ = self.host.reference(id);
        let after = self.host.stats(renderer.device_stats());
        println!(
            "DVR resource_demo: {id} unguarded against a {} KiB ceiling — {} CPU copy/copies dropped, {declined} declination(s), {:.1} KiB still resident, {} new unmet budget(s)",
            tiny.max_cpu_bytes / 1024,
            dropped,
            resident as f64 / 1024.0,
            after.unmet_budgets - before.unmet_budgets,
        );
        println!(
            "DVR resource_demo: the copy that cannot be re-read was named by the plan and declined by the host — the budget went unmet loudly rather than the asset going undrawable quietly"
        );
    }

    /// `X`: retire tiles completely. This is the application's decision, so references are not a precondition.
    fn retire(&mut self) {
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        let mut done = 0;
        while done < STEP {
            let Some(index) = self.tiles.iter().rposition(|t| t.variant.is_some()) else {
                break;
            };
            let tile = self.tiles.remove(index);
            let _ = self.scene.remove_node(tile.image);
            let _ = self.scene.remove_node(tile.plate);
            match self.host.unregister(tile.resource) {
                Ok(entry) => println!(
                    "DVR resource_demo: tile retired — {id} ended in {} holding {} cpu bytes, with {} reference(s) cut short",
                    entry.state,
                    entry.cpu_bytes,
                    entry.reference_count,
                    id = tile.resource
                ),
                Err(e) => println!(
                    "DVR resource_demo: unregistering {} reported {e}",
                    tile.resource
                ),
            }
            self.retired += 1;
            done += 1;
        }
        let report = renderer.sync_resources(&mut self.host);
        println!(
            "DVR resource_demo: sync after retirement — {} texture(s) destroyed, {} held, {} KiB estimated{}",
            report.releases,
            report.objects,
            report.bytes_held / 1024,
            if report.releases == 0 {
                " (nothing these tiles had was uniquely theirs: another tile draws the same content)"
            } else {
                ""
            },
        );
        // A handle this demo remembered may have named a texture that no longer exists.
        for tile in self.tiles.iter_mut() {
            tile.shown = None;
        }
        self.last_sync = report;
    }

    /// `U`: replace one tile's content. The old texture keeps drawing until the new bytes arrive.
    fn update_content(&mut self) {
        let Some(index) = self
            .tiles
            .iter()
            .position(|t| t.origin.is_some() && !t.hidden)
        else {
            println!("DVR resource_demo: no updatable tile — press S first");
            return;
        };
        let (id, variant) = (
            self.tiles[index].resource,
            self.tiles[index].variant.unwrap_or(0),
        );
        let next = (variant + 1) % VARIANTS;
        let Some(path) = self.paths.get(next).cloned() else {
            return;
        };
        let before = self.host.version(id).unwrap_or(0);
        let still_drawing = self
            .host
            .state(id)
            .map(|s| s.to_string())
            .unwrap_or_else(|| "?".into());
        match self.host.update_file(id, path.clone()) {
            Ok(outcome) => println!(
                "DVR resource_demo: tile {index} ← {} (version {before}, bumped when the bytes land; still drawing {still_drawing} content; {})",
                short(&path),
                match outcome {
                    SubmitOutcome::Scheduled => "scheduled",
                    SubmitOutcome::Retained { .. } => "content already retained",
                    SubmitOutcome::Waiting { .. } => "sharing a decode",
                }
            ),
            Err(e) => println!("DVR resource_demo: update of {id} refused: {e}"),
        }
    }

    /// `F`: put different bytes under the same font resource.
    fn swap_font(&mut self) {
        let Some(id) = self.font else { return };
        if self.fonts.len() < 2 {
            println!("DVR resource_demo: only one readable system font — nothing to swap to");
            return;
        }
        self.font_at = (self.font_at + 1) % self.fonts.len();
        let (name, path) = self.fonts[self.font_at].clone();
        let Ok(bytes) = std::fs::read(&path) else {
            println!("DVR resource_demo: {name} could not be read");
            return;
        };
        let before = self.host.version(id).unwrap_or(0);
        match self.host.update_memory(id, bytes) {
            Ok(_) => println!(
                "DVR resource_demo: font resource {id} ← {name} (version {before} → next; face index stays {})",
                self.face.unwrap_or(u32::MAX)
            ),
            Err(e) => println!("DVR resource_demo: font update refused: {e}"),
        }
    }

    /// `D`: the device-loss boundary, both halves.
    fn device_loss(&mut self) {
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        let lost = renderer.handle_device_loss(&mut self.host);
        println!(
            "DVR resource_demo: loss handled — {} texture(s) given up, {} resource(s) pulled out of a realized state, {} batch(es) dropped, {} glyph(s) kept on the CPU side",
            lost.textures, lost.resources, lost.batches, lost.glyphs_retained
        );
        match renderer.recover_device(&mut self.host) {
            Ok(_) => println!(
                "DVR resource_demo: device rebuilt (generation {}) — every texture is remade by the next syncs, and {} logical resource(s) never moved",
                renderer.device_generation(),
                self.host.len()
            ),
            Err(e) => println!("DVR resource_demo: recovery failed: {e}"),
        }
        // Every handle this demo remembered named an object on the device that is gone.
        for tile in self.tiles.iter_mut() {
            tile.shown = None;
        }
        renderer.wait_gpu();
    }

    // ---- per-frame work -------------------------------------------------------

    /// Write the plates whose state moved, and count the tiles whose texture changed. Both are change-only, so
    /// an idle frame touches no node and therefore damages nothing.
    fn refresh_tiles(&mut self, images: &HashMap<ResourceId, ImageHandle>) -> usize {
        let mut changed = 0;
        for tile in self.tiles.iter_mut() {
            let state = self.host.state(tile.resource);
            if state != tile.painted {
                if let Some(s) = state {
                    let _ = self.scene.update_appearance(tile.plate, state_color(s));
                    tile.painted = Some(s);
                }
            }
            let now = images.get(&tile.scene_id).copied();
            if now != tile.shown {
                tile.shown = now;
                changed += 1;
            }
        }
        self.changed = changed;
        changed
    }

    /// The HUD, built from the engine plus the frame before this one — the sync numbers are known, the plan's are
    /// not until it has been drawn. Written only when it differs, because a HUD that repainted itself every frame
    /// would be the busiest thing on screen.
    fn refresh_hud(&mut self) {
        if self.hud_at.elapsed() < HUD_PERIOD {
            return;
        }
        self.hud_at = Instant::now();
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        let device = renderer.device_stats();
        let stats = self.host.stats(device);
        let gpu = renderer.resource_stats();
        let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
        let lines = [
            format!(
                "resources {} live / {} slots | unreg {} loading {} decoded {} uploading {} ready {} evicting {} failed {} | unreferenced {}",
                stats.logical_resources,
                stats.arena_slots,
                stats.unregistered_resources,
                stats.loading_resources,
                stats.decoded_resources,
                stats.upload_pending_resources,
                stats.ready_resources,
                stats.eviction_pending_resources,
                stats.failed_resources,
                stats.unreferenced_resources,
            ),
            format!(
                "memory {:.2}/{:.2} MiB cpu, {:.2} MiB gpu estimated (budget {:.2}) | dedup {} groups, {} hits, {} KiB saved | textures {} live, {} uploads, {} releases",
                mib(stats.cpu_bytes),
                mib(stats.retained_asset_bytes),
                mib(stats.estimated_gpu_bytes),
                mib(stats.budget_gpu_bytes),
                stats.deduplication_groups,
                stats.deduplication_hits,
                stats.deduplication_saved_bytes / 1024,
                device.gpu_resources,
                gpu.uploads,
                gpu.releases,
            ),
            format!(
                "frame {} | sync {} {} uploads, {} attaches, {} releases, {} deferred in {:.0} us | {} tile(s) drawn | resource damage {} | plan {} {} | {:.0} fps",
                self.drawn,
                self.work,
                self.last_sync.uploads,
                self.last_sync.reuses,
                self.last_sync.releases,
                self.last_sync.deferred,
                self.sync_us,
                self.changed,
                self.damage,
                self.plan,
                self.regions,
                self.fps,
            ),
        ];
        for (i, text) in lines.into_iter().enumerate() {
            let Some(node) = self.hud[i] else { continue };
            if self.hud_text[i] == text {
                continue;
            }
            if self.scene.update_text(node, text.clone()).is_ok() {
                self.hud_text[i] = text;
            }
        }
    }

    /// The run's totals, from the engine's own numbers: what was made, what was reused, what was reclaimed.
    fn summary(&self) -> String {
        let Some(renderer) = self.renderer.as_ref() else {
            return "DVR resource_demo: no renderer was built".into();
        };
        let device = renderer.device_stats();
        let stats = self.host.stats(device);
        let gpu = renderer.resource_stats();
        let attaches = gpu.uploads + gpu.reuses;
        let reuse = if attaches == 0 {
            0.0
        } else {
            gpu.reuses as f64 * 100.0 / attaches as f64
        };
        let needed = stats.cache_hits + stats.cache_misses;
        let decoded = if needed == 0 {
            0.0
        } else {
            stats.cache_hits as f64 * 100.0 / needed as f64
        };
        format!(
            "DVR resource_demo: {} frames, {} resources over {} contents, {} textures holding {} KiB, {} uploads / {} attaches ({:.0}% reused) / {} releases, {:.0}% of requests needed no decode, {} KiB never allocated, {} eviction(s), {} tile(s) retired, device generations {}",
            self.drawn,
            stats.logical_resources,
            stats.deduplication_groups,
            device.gpu_resources,
            gpu.bytes_held / 1024,
            gpu.uploads,
            gpu.reuses,
            reuse,
            gpu.releases,
            decoded,
            stats.deduplication_saved_bytes / 1024,
            stats.evictions,
            self.retired,
            renderer.device_generation(),
        )
    }
}

/// A PNG whose picture is obvious at a glance, so a wrong texture is visible on screen.
fn tile_png(variant: usize) -> Vec<u8> {
    const PALETTE: [(u8, u8, u8); VARIANTS] = [
        (236, 96, 88),
        (86, 176, 240),
        (120, 214, 132),
        (232, 176, 74),
    ];
    let (r, g, b) = PALETTE[variant % PALETTE.len()];
    let size = CELL as u32;
    let img = image::RgbaImage::from_fn(size, size, |x, y| {
        let band = ((x / 12 + y / 12) % 2 == 0) as u8;
        let edge = (x.min(y).min(size - x - 1).min(size - y - 1) < 6) as u8;
        let k = (40 + 90 * band + 125 * edge) as f32 / 255.0;
        image::Rgba([
            (r as f32 * k) as u8,
            (g as f32 * k) as u8,
            (b as f32 * k) as u8,
            255,
        ])
    });
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        use image::ImageEncoder;
        let _ = image::codecs::png::PngEncoder::new(&mut cursor).write_image(
            img.as_raw(),
            size,
            size,
            image::ExtendedColorType::Rgba8,
        );
    }
    cursor.into_inner()
}

/// The hero's pixels, generated rather than decoded: a ring pattern at an extent no tile shares.
fn hero_rgba(size: u32) -> Vec<u8> {
    let c = (size as f32 - 1.0) / 2.0;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - c;
            let dy = y as f32 - c;
            let d = (dx * dx + dy * dy).sqrt();
            let ring = ((d / 12.0).sin() * 0.5 + 0.5) * 255.0;
            let i = ((y * size + x) * 4) as usize;
            out[i] = 40 + ring as u8 / 2;
            out[i + 1] = 60 + ring as u8 / 3;
            out[i + 2] = 90 + ring as u8;
            out[i + 3] = 255;
        }
    }
    out
}

/// A path printed as its file name, because the temp directory is long and uninformative.
fn short(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

impl WindowDelegate for Demo {
    fn on_ready(&mut self, ctx: &WindowContext) -> Result<()> {
        if self.renderer.is_some() {
            return Ok(());
        }
        let phys = ctx.physical_size();
        let mut renderer = Renderer::new(ctx.window().clone(), phys, &self.config)?;
        self.dir = Demo::asset_dir();
        self.paths = Demo::write_assets(&self.dir).map_err(|e| Error::io("tile assets", e))?;
        self.fonts = Demo::system_fonts();
        let (name, path) = self.fonts.first().cloned().ok_or_else(|| {
            Error::io(
                "system font",
                std::io::Error::other("no readable system font"),
            )
        })?;
        let bytes = std::fs::read(&path).map_err(|e| Error::io(name.clone(), e))?;

        // The font is a resource before it is a face: register, retain, reference, then ask what index it parses
        // to. The origin is the full path, so an eviction may read the face back without the demo remembering it.
        let font = self.host.register(ResourceKind::Font);
        self.host
            .store_font(
                font,
                bytes,
                Some(AssetOrigin::path(path.display().to_string())),
            )
            .map_err(|e| Error::Config(format!("font {name}: {e}")))?;
        // Text nodes are using it from the first frame, so it is referenced like any tile: unreferenced, the
        // eviction demo would reclaim the face's bytes instead of an image's.
        let _ = self.host.reference(font);
        let face = renderer
            .font_of(&self.host, font)
            .ok_or_else(|| Error::Config(format!("{name} did not parse as a font")))?;
        self.font = Some(font);
        self.face = Some(face);

        let viewport = ctx.logical_size();
        self.build_scene(viewport, face);
        renderer.set_incremental(self.incremental);
        self.host.tick();
        for i in 0..TILES {
            let variant = i % VARIANTS;
            if let Some(path) = self.paths.get(variant).cloned() {
                self.add_tile(i, variant, path);
            }
        }
        self.add_hero();
        println!(
            "DVR resource_demo: {name} → face {face}; {} resources registered, {} tile(s) loading from {} through a 2-worker, 32-deep queue",
            self.host.len(),
            TILES,
            self.dir.display()
        );
        self.renderer = Some(renderer);
        Ok(())
    }

    fn on_resize(&mut self, ctx: &WindowContext) -> Result<()> {
        let (w, h) = ctx.physical_size();
        if let Some(r) = self.renderer.as_mut() {
            r.resize(w, h);
        }
        let size = ctx.logical_size();
        let root = self.scene.root();
        let _ = self
            .scene
            .update_size(root, Size::new(size.width, size.height));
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

        // 1. Keys first, so a lifecycle operation shows up in the frame it was asked for.
        for event in std::mem::take(&mut self.pending) {
            if let NormEvent::KeyDown { key, .. } = event {
                self.on_key(key);
            }
        }
        if self.auto {
            if let Some(cmd) = scripted(self.drawn) {
                self.apply(cmd);
            }
        }

        // 2. Drain the loader. `poll` runs on the render thread and only *applies* what a worker finished:
        //    reading, decoding and validating happened elsewhere, and no device work happens on a worker.
        self.host.tick();
        let applied = self.host.poll();
        for (id, error) in self.host.take_failures() {
            println!("DVR resource_demo: {id} failed: {error}");
        }
        if applied > 0 && self.drawn > 2 {
            println!(
                "DVR resource_demo: {applied} decode(s) applied on frame {}",
                self.drawn
            );
        }

        // 3. Realize what is ready and retire what is not. This is the only place the two halves meet.
        let started = Instant::now();
        let (report, fonts) = {
            let Demo { renderer, host, .. } = self;
            let renderer = renderer.as_mut().expect("renderer built in on_ready");
            let report = renderer.sync_resources(host);
            let fonts = renderer.sync_fonts(host);
            (report, fonts)
        };
        self.sync_us = started.elapsed().as_secs_f64() * 1_000_000.0;
        if fonts.replaced > 0 || fonts.failed > 0 {
            println!(
                "DVR resource_demo: font sync — {} face(s) rebuilt from new bytes, {} glyph(s) retired, {} refused to parse",
                fonts.replaced, fonts.glyphs_retired, fonts.failed
            );
        }
        if report.deferred > 0 {
            println!(
                "DVR resource_demo: {} upload(s) deferred by the per-frame ceiling — a budget, not a failure",
                report.deferred
            );
        }
        self.last_sync = report;

        // 4. Put back what eviction legitimately took. Idempotent, and it converges across frames.
        let reloads = self.host.reconcile();
        if reloads > 0 {
            println!(
                "DVR resource_demo: {reloads} evicted asset(s) scheduled for reload from their origin"
            );
        }

        // 5. The scene follows the engine: plates report state, image nodes draw whatever is realized.
        let images = {
            let Demo { renderer, host, .. } = self;
            renderer
                .as_mut()
                .expect("renderer built in on_ready")
                .resource_images(host)
        };
        let changed = self.refresh_tiles(&images);
        if !self.announced && changed >= TILES {
            self.announced = true;
            let stats = self.host.stats(DeviceStats::default());
            println!(
                "DVR resource_demo: {changed} tile(s) drew a texture on frame {} — {} resources in the engine, {} of them sharing existing content ({} group(s), {} KiB never allocated)",
                self.drawn,
                self.host.len(),
                stats.deduplication_hits,
                stats.deduplication_groups,
                stats.deduplication_saved_bytes / 1024,
            );
        }
        self.refresh_hud();

        // 6. One frame, either shape. The resource map is the same argument the pre-Milestone-6 loop took.
        let snapshot = self.scene.snapshot();
        let auto = self.auto;
        {
            let Demo {
                renderer,
                pipe,
                incremental,
                work,
                plan,
                regions,
                damage,
                ..
            } = self;
            let renderer = renderer.as_mut().expect("renderer built in on_ready");
            if *incremental {
                let outcome = pipe.render(renderer, &snapshot, &images)?;
                *work = match outcome.report.work {
                    dvr_render::GpuWork::NoOp => "noop",
                    dvr_render::GpuWork::Partial { .. } => "partial",
                    dvr_render::GpuWork::Full => "full",
                    dvr_render::GpuWork::Skipped => "skipped",
                }
                .into();
                *plan = format!("{:?}", outcome.plan.kind).to_ascii_lowercase();
                *regions = outcome.plan.regions.len();
                *damage = outcome.resource_damage;
                if outcome.resource_damage > 0 && !auto {
                    println!(
                        "DVR resource_demo: this frame owed {} node(s) a repaint because a resource changed under them",
                        outcome.resource_damage
                    );
                }
            } else {
                // The classic loop caches nothing, so it can never be holding a stale texture id.
                renderer.clear_frame();
                renderer.paint_scene(&snapshot, &images);
                renderer.present()?;
                *work = "repaint".into();
                *plan = "full".into();
                *regions = 0;
                // A path that caches nothing cannot be holding a stale realization, so it owes no damage.
                *damage = 0;
            }
        }

        // 7. Acknowledge exactly what rendered, keeping edits made while the frame was in flight.
        self.scene.acknowledge(&snapshot);
        self.frames += 1;
        self.drawn += 1;

        let dt = self.fps_at.elapsed();
        if dt >= Duration::from_millis(1000) {
            self.fps = self.frames as f64 / dt.as_secs_f64();
            println!(
                "DVR resource_demo: {:.0} fps | {}",
                self.fps,
                self.summary_for_log()
            );
            self.frames = 0;
            self.fps_at = Instant::now();
        }

        if let Some(limit) = frame_limit() {
            if self.drawn >= limit {
                println!("{}", self.summary());
                self.print_report("final engine report");
                // Deterministic shutdown: the workers are joined, nothing is left in the queue.
                self.host.shutdown();
                return Err(Error::Config(SMOKE_DONE.into()));
            }
        }
        Ok(())
    }
}

impl Demo {
    fn on_key(&mut self, key: Key) {
        match key {
            Key::Char('i') => {
                self.incremental = !self.incremental;
                if let Some(r) = self.renderer.as_mut() {
                    r.set_incremental(self.incremental);
                }
                println!(
                    "DVR resource_demo: frame loop is now {}",
                    if self.incremental {
                        "incremental — resource changes fold into the plan as damaged regions"
                    } else {
                        "the classic clear/paint/present loop"
                    }
                );
            }
            Key::Char(c) => {
                if let Some(cmd) = command_for(c) {
                    self.apply(cmd);
                }
            }
            _ => {}
        }
    }

    fn apply(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Add => self.add_tiles(),
            Cmd::Hide => self.set_hidden(true),
            Cmd::Show => self.set_hidden(false),
            Cmd::Evict => self.evict(),
            Cmd::Refuse => self.refuse(),
            Cmd::Retire => self.retire(),
            Cmd::Update => self.update_content(),
            Cmd::Font => self.swap_font(),
            Cmd::Loss => self.device_loss(),
            Cmd::Report => self.print_report("engine report"),
        }
    }

    /// A one-line version of the totals for the per-second log, so `fps` arrives with its context. The sync
    /// figures are the most recent frame's — the zero case is the point — while `held` is what the device
    /// currently owns.
    fn summary_for_log(&self) -> String {
        let s = &self.last_sync;
        format!(
            "last frame: {} uploads / {} attaches / {} releases, {} held, {} deferred",
            s.uploads, s.reuses, s.releases, s.objects, s.deferred
        )
    }
}

fn command_for(c: char) -> Option<Cmd> {
    Some(match c {
        'n' => Cmd::Add,
        'h' => Cmd::Hide,
        's' => Cmd::Show,
        'e' => Cmd::Evict,
        'g' => Cmd::Refuse,
        'x' => Cmd::Retire,
        'u' => Cmd::Update,
        'f' => Cmd::Font,
        'd' => Cmd::Loss,
        'r' => Cmd::Report,
        _ => return None,
    })
}

/// The scripted lifecycle a smoke run follows, one operation per window of frames.
fn scripted(frame: u64) -> Option<Cmd> {
    Some(match frame {
        30 => Cmd::Add,
        55 => Cmd::Hide,
        70 => Cmd::Evict,
        95 => Cmd::Show,
        110 => Cmd::Update,
        135 => Cmd::Font,
        160 => Cmd::Loss,
        175 => Cmd::Refuse,
        190 => Cmd::Retire,
        215 => Cmd::Report,
        _ => return None,
    })
}

const SMOKE_DONE: &str = "demo frame limit reached";

/// Start-state overrides for scripted runs: `DVR_DEMO_FLAGS=auto,classic`. Both switches are also live keys, so
/// this exists only so the alternate paths can be exercised with nobody at the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Flags {
    repaint: bool,
    auto: bool,
}

fn flags() -> Flags {
    let raw = std::env::var("DVR_DEMO_FLAGS").unwrap_or_default();
    let mut out = Flags::default();
    for word in raw.split([',', ';', ' ']) {
        match word.trim().to_ascii_lowercase().as_str() {
            "repaint" | "classic" | "off" => out.repaint = true,
            "auto" | "script" => out.auto = true,
            _ => {}
        }
    }
    out
}

/// Optional frame limit for scripted smoke runs. Reaching it exits through the only channel a delegate has: an
/// `Err` from a callback, which `main` turns back into a clean exit code.
fn frame_limit() -> Option<u64> {
    std::env::var("DVR_DEMO_FRAMES")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
}

fn main() {
    let config = RuntimeConfig::new("DVR - resource_demo", Size::new(980.0, 660.0))
        .with_clear_color(Color::rgb8(22, 24, 30));
    let mut demo = Demo::new(config.clone(), flags());
    let limit = frame_limit().unwrap_or(0);
    if let Err(e) = run(config, &mut demo) {
        if format!("{e}").contains(SMOKE_DONE) {
            println!("DVR resource_demo: smoke run complete ({limit} frames)");
            return;
        }
        eprintln!("DVR error: {e}");
        std::process::exit(1);
    }
}
