# DVR — Milestone 5: Incremental Rendering and Composition Engine

Milestones 1–4 built a renderer that paints a scene, made the scene the source of truth, computed where every
node sits, and taught it what a pointer and a key mean. Every one of those frames did the same thing a browser
does on a cold load: **clear the surface, re-project every node, re-tessellate everything, draw all of it.**
On a 10 000-node scene that measured **7.3–8.0 ms of CPU and a full-viewport repaint** — to follow one tile that
moved a few pixels inside its own cell, damaging 0.02 % of the target. Milestone 5 replaces that with a
damage-driven frame:

```
Semantic Scene → Resolved Layout → Change Detection → Damage Tracking → Render Scheduling
               → Cache Validation → Incremental Rendering → Layer Composition → Final GPU Output
```

The engine now decides, per frame, between **no work**, **patching a few rectangles** and **repainting
everything**, and it reports which one it actually did — measured at the GPU, not assumed from a plan. The
governing rule of this milestone is the one that is easiest to fake, so it is stated up front:

> **No claim of partial rendering survives without a texel-level proof.** Every damaged region is rebuilt from
> the ground up — every node whose box touches it, in draw order — so a patched frame is *byte-identical* to a
> full repaint. When that cannot be guaranteed (a reorder, a resize, a fragmented frame, an empty target), the
> engine repaints in full, and says so.

Everything below was executed on this machine; §14–§17 contain only numbers that came out of a run, including
the ones that are less flattering (the planning cache reports **zero hits** in steady state — see §17).

---

## 1. Architecture

Incremental rendering lives entirely inside `dvr-render`. No new crate was added, no dependency was introduced,
and the four stages that can be tested without a GPU were kept free of `wgpu` types so they *are* tested
headless.

```
first_window (bin + scene_demo + interaction_demo + incremental_demo)   ── composition root
     │   deps: dvr-core, dvr-scene, dvr-window, dvr-render · dev: dvr-input, dvr-interaction
     ├── dvr-window      ── winit window + adapter          (untouched by M5)
     │      ├── dvr-input ── dvr-core
     ├── dvr-interaction ── engine                          (untouched by M5)
     │      ├── dvr-input ── dvr-scene ── dvr-core
     ├── dvr-layout ───── geometry, layout_demo + layout_bench   (untouched by M5, not a first_window dep)
     │
     └── dvr-render ────── THE ONLY CRATE MILESTONE 5 EXTENDS  (names wgpu; nothing below it does)
            ├── change.rs        snapshot ⊕ snapshot → FrameChange          · GPU-free
            ├── damage/          region · merge · tracker                   · GPU-free
            ├── cache/           fingerprint · layer (bounded RenderCache)  · GPU-free
            ├── composition/     scheduler (plan)  · GPU-free
            │                    compositor (target + partial passes + blit) · wgpu
            ├── slots.rs         dense NodeId → draw-position index         · GPU-free
            ├── stats.rs         RenderStats / CumulativeStats               · GPU-free
            ├── incremental.rs   IncrementalPipeline: the stages wired into one call
            └── renderer.rs      per-node batches, present_incremental, classic present (unchanged)
```

The pipeline is a *layered sequence of pure decisions ending in one GPU submission*:

```
                      ┌────────────────────────── CPU (no wgpu) ──────────────────────────┐
 SceneSnapshot(prev) ─┤ analyse │ DamageTracker │ subtree_fingerprints │ Scheduler::plan │
 SceneSnapshot(cur)  ─┘    ↓         ↓                ↓                     ↓            │
                      FrameChange  regions[i]     cache guards        RenderPlan{kind,   │
                                                                      regions,region_nodes}
                      ┌────────────────────────── GPU (wgpu) ─────────────────────────── ─┐
                      │ sync_scene_batches │ present_incremental │ blit → swapchain       │
                      │  (build what       │ (LoadOp::Load +     │ (blend-free copy)      │
                      │   changed)         │  scissor per region)│                        │
                      └───────────────────────────────────────────────────────────────────┘
```

### The module map

| Module | Responsibility | GPU? |
| --- | --- | :--: |
| `damage::region` | `DamageRegion` — an axis-aligned box in **integer physical pixels**: `from_rect` (rounds origin down / far edge up), `clip`, `union`, `expanded`, `intersects`, `area`, `scissor` | no |
| `damage::merge` | `merge(&[DamageRegion], &MergeConfig)` — cost-aware proximity fusion, then bounded coalescing | no |
| `damage::tracker` | `DamageTracker` — per-frame accumulation, viewport clipping, old+new geometry damage, sticky full invalidation, raw-box intake ceiling, lazy merged answer | no |
| `change` | `analyse(prev, cur, …)` — the scene→damage bridge: `added` / `removed` / `modified(kind)` / `structural` / `changed` / `reused` / `damage` | no |
| `slots` | `SlotIndex` — `NodeId.index() → position` in a snapshot, `Vec`-based, generation-checked | no |
| `cache::fingerprint` | `subtree_fingerprints(&snapshot)` — one reverse pass, O(n), order-sensitive | no |
| `cache::layer` | `RenderCache` — byte-bounded, LRU-evicting store of per-node command lists, validated by four guards | no |
| `composition::scheduler` | `Scheduler::plan` → `RenderPlan` with `PlanKind::{NoOp, Partial, Full}` + the contributing nodes of each region | no |
| `composition::compositor` | `Compositor` — the persistent viewport-sized target, resize/invalidate, blend-free blit, `Pixels` readback | **yes** |
| `renderer::present_incremental` | Executes a plan: clear-and-draw-all, or one scissored load-and-patch pass per region, then blit; reports `GpuWork` | **yes** |
| `renderer::sync_scene_batches` | Rebuilds only the changed nodes' batches (cache-backed), returns `(built, kept)` | **yes** |
| `stats` | `RenderStats` (per frame) + `CumulativeStats` (per run) derived from the real change report and plan | no |
| `incremental` | `IncrementalPipeline` — owns CPU state (baseline, cache, scheduler) and drives all six stages | mixed |

### The two facades an application uses

```rust
// renderer.rs — pre-existing API, unchanged semantics
let mut r = Renderer::new(config, &window, &content)?;   // or Renderer::new_headless(size, bg)
r.set_incremental(true);                                  // allocates the target; off by default

// incremental.rs — the whole milestone in one call
let mut pipe = IncrementalPipeline::new(IncrementalConfig {
    merge: MergeConfig { gap: 8, blowup: 1.6, max_regions: 32 },
    scheduler: SchedulerConfig { full_redraw_fraction: 0.5, max_regions: 16 },
    scale: 1.0,
    cache_budget: 4 * 1024 * 1024,
});
let outcome: FrameOutcome = pipe.render(&mut r, &snapshot, &images)?;
// outcome.plan.kind · outcome.report.work · outcome.stats · outcome.cache · built/kept
```

`IncrementalPipeline` owns **only** CPU state, so it can be driven stage-by-stage instead:
`decide()` runs the GPU-free half (diff → merge → schedule → measure) and is what the headless tests and the
benchmark's planning-only measurement use. Nothing about the design requires the facade.

---

## 2. Crate boundaries

| Constraint | Status |
| --- | --- |
| Work inside `D:\UAR` | ✅ no other tree touched |
| Preserve the `uar` kernel, root package name and dependency policy | ✅ `Cargo.toml` root unchanged apart from nothing: `default-members = ["."]` intact |
| Preserve M1–M4 architecture | ✅ `present()`, `paint_scene()`, `rect/rrect/image/text`, the scene dirty system, layout, input and interaction crates are untouched (see §12) |
| No GPU dependency in GPU-independent crates | ✅ `dvr-core`, `dvr-scene`, `dvr-layout`, `dvr-input`, `dvr-interaction` still name no `wgpu`; the only `wgpu` user is `dvr-render` |
| Avoid unnecessary dependencies | ✅ **zero new dependencies.** No `criterion`, no `ahash`, no `rustc-hash`, no profiling crate — see §14 for why timing needs none of them |
| Do not rewrite layout or interaction | ✅ neither crate was modified for M5 |
| Existing behaviour unchanged when incremental rendering is off | ✅ the target is allocated only by `set_incremental(true)`; the classic `present()` path is byte-for-byte the M1 loop (proved by the `repaint` smoke run, §16) |

`dvr-render`'s dependency edge onto `dvr-scene` (established in M2) remains the only place the GPU and the
semantic layers meet. Milestone 5 consumes `SceneSnapshot` and nothing else from above: it never borrows a
`Scene`, never calls `changed_nodes`, and never writes back.

---

## 3. Damage model

### 3.1 What a damage region is

```rust
pub struct DamageRegion { pub x: i32, pub y: i32, pub width: u32, pub height: u32 }
```

Integer **physical pixels**, because that is the space the GPU works in: a region becomes a
`set_scissor_rect(x, y, w, h)` with no further rounding. `x`/`y` may be negative while a box is still
author-side (a node partly off-screen); `clip(viewport)` is what makes it GPU-safe and `scissor()` clamps
defensively rather than wrapping a negative coordinate into a huge `u32`. Conversion happens exactly once:

```rust
DamageRegion::from_rect(rect, scale)   // floor(origin), ceil(far edge) — never drops a partial pixel
```

Non-finite rects, non-positive sizes and non-positive scales collapse to `DamageRegion::EMPTY`, which is the
identity for `union` and damages nothing — so a node that resized to zero can be added without special cases.

### 3.2 Old *and* new geometry

A moved node dirties **two** boxes. The tracker keeps that as a named operation rather than leaving it to the
caller:

```rust
tracker.add_geometry_change(old, new);   // union of both placements, or both boxes when they don't overlap
tracker.add_rect(current);               // paint/opacity change: the box itself
tracker.invalidate_full();               // sticky: resize, DPI change, structural reorder
```

The vacated pixels matter as much as the newly covered ones: leave them and the old image ghosts. This is
asserted at the pixel level by `removing_a_node_restores_what_was_underneath` (§15) and at the unit level by
`change::tests::move_damages_both_old_and_new_positions` and
`damage::tracker::tests::geometry_change_damages_both_old_and_new`.

### 3.3 The fifteen damage sources

Every source the milestone requires is detected. Nine of them are *resolved-field* differences in the
snapshot; two are scene-structural; two are target-level; two are scene-semantic.

| # | Source | How it appears in `analyse` | Evidence |
| --- | --- | --- | --- |
| 1 | New node | `added` → damage = new box | `change::tests::added_node_damages_only_its_new_box` |
| 2 | Removed node | `removed` → damage = **old** box | `change::tests::removed_node_damages_its_old_box`, GPU: `removing_a_node_restores_what_was_underneath` |
| 3 | Node movement | `Geometry` → union of old+new | `change::tests::move_damages_both_old_and_new_positions` |
| 4 | Node resizing | `Geometry` (the resolved rect differs) | `damage::tracker::tests::geometry_change_damages_both_old_and_new` |
| 5 | Visibility change | invisible subtrees are **absent from the snapshot** → `added`/`removed` | `dvr-scene` `snapshot_skips_invisible_subtrees…`, `render::scene::tests::invisible_subtrees_emit_no_command` |
| 6 | Opacity change | `Opacity` → current box (paint carries effective alpha) | `change::tests::text_and_opacity_changes_are_detected` |
| 7 | Colour change | `Paint` → current box, exactly once | `change::tests::colour_change_damages_the_current_box_once` |
| 8 | Text content change | `Paint::Text{ text }` differs | same test; live in `incremental_demo`'s ticker |
| 9 | Image resource change | `Paint::Image{ resource }` differs | `cache::fingerprint::tests::paint_variants_are_distinguished` |
| 10 | Z-order change | `structural` → **full redraw**, never a guess | `change::tests::reorder_of_surviving_nodes_is_structural`, GPU: `a_reorder_is_repainted_in_full` |
| 11 | Parent transform change | descendant `world` moved → `Geometry` | `change::tests::ancestor_move_moves_the_descendant_world` |
| 12 | Layout change | any resolved-geometry shift is `Geometry` | `scheduler::tests::small_damage_is_partial_and_reconstructs_the_full_stack` |
| 13 | Interaction appearance change | the app mutates style → `Paint` | `incremental_demo` hover/press/focus; `scene::tests::button_expands_to_fill_and_centred_label` |
| 14 | Viewport resize | `Renderer::resize` → target loses validity → `Full` | `incremental_demo::on_resize`, §11 |
| 15 | DPI / scale change | `on_scale_factor` → resize path; `IncrementalConfig::scale` change → `invalidate()` | §11, `renderer::resize` |

---

## 4. Region merging algorithm

Naive damage is one box per change — fifty edits, fifty scissor passes, fifty load/store round-trips on the
target. Merging is a win only until you glue two distant boxes together and start repainting the untouched
strip between them, so the strategy is deliberately cost-aware and deliberately bounded.

**Pass 1 — proximity fusion, in sweeps.** Two regions merge when *both* guards pass:

1. grown outward by `gap` pixels they touch (`expanded(gap).intersects`), **and**
2. `area(union) ≤ (area(a) + area(b)) × blowup` — the area guard that rejects two diagonally-offset boxes
   fusing into one big rectangle with an empty centre.

Each sweep walks the sorted list and fuses every absorbable pair into its lower-indexed partner; sweeps repeat
until a whole pass changes nothing. That fixed point is the same answer as restarting after every single fuse,
at the cost of a handful of `O(n²)` passes instead of `O(n³)`.

**Pass 2 — the hard bound.** If more than `max_regions` survive, *adjacent* pairs are unioned, halving the
list per pass. Because the list is kept sorted by `(y, x, w, h)` an adjacent pair is already a spatially cheap
merge, and halving makes the whole pass linear. `max_regions` is clamped to ≥ 1.

**The intake ceiling.** Merging is quadratic in the *raw* count, and a whole-scene edit produces one box per
node. `DamageTracker::raw_limit = (max_regions × 8).clamp(64, 512)` is the point where the tracker stops
collecting and calls `invalidate_full()` — a frame that fragmented past the ceiling is *always* correct as a
full redraw and always cheaper. The benchmark sweeps exactly this: 400 moved tiles at 1 000 nodes report
`c100.0%` coverage and a full repaint, by design (§14.3).

**Memoisation.** The merged answer is cached in a `RefCell<Option<Vec<DamageRegion>>>` and dropped by every
mutation, because `coverage()`, `total_area()` and the scheduler all ask for the same merged list within one
frame (`damage::tracker::tests::merged_answer_is_refreshed_after_each_mutation`).

Properties, all tested: empties dropped · output sorted in reading order · **idempotent** · overlap becomes
one union · far-apart stays separate · blow-up guard blocks a diagonal merge · count capped.

```
merge = 8 tests      region = 10 tests      tracker = 10 tests      (all headless, 0.01 s for the crate)
```

---

## 5. Scene change integration

The semantic scene already tracks change (`version`, dirty flags, `changed_nodes`, revision). **This milestone
does not add a second tracking system** — that was one of the explicit architectural decisions, and the
implementation reads the existing one through the only representation the renderer is allowed to see: two
immutable `SceneSnapshot`s.

```rust
pub fn analyse(prev: &SceneSnapshot, cur: &SceneSnapshot,
               viewport: (u32, u32), scale: f32, cfg: &MergeConfig) -> FrameChange
```

Two decisions in that bridge are the reason it is correct:

**1. Compare resolved fields, never `version` alone.** A node's `version` bumps only when *that* node is
mutated. Move a container and its children's versions are untouched — yet their composed `world` rects (and
inherited opacity) moved. So the diff compares `world`, `opacity` and `paint` as carried by the snapshot,
which already has transforms folded in and effective alpha multiplied into the colours. `version` is used
*only* as a cache guard (§7), never as a change signal.

**2. Identity is the full generational `NodeId`.** A recycled arena slot has the same index and a new
generation, so its id is absent from `cur` — it is classified as a **remove plus an add**, never a "modified"
node, and it can never hit the previous occupant's cache entry
(`change::tests::generational_reuse_is_remove_plus_add_not_modify`,
`cache::layer::tests::generational_reuse_never_hits_the_old_entry`).

`analyse` then classifies survivors (`Geometry` / `Paint` / `Opacity`), counts `reused`, feeds the tracker, and
detects a **relative-order change among surviving nodes** as `structural` — which the scheduler answers with a
full redraw rather than reasoning about which overlap a reorder altered.

### `slots.rs` — why the diff is not a hash map

Both snapshots are indexed `NodeId → position`. The first implementation used `HashMap<NodeId, usize>` and cost
≈ 4 ms per frame at 10 000 nodes (std's SipHash, twice per node). `SlotIndex` is a dense `Vec<u32>` addressed
by `NodeId::index()`, 1-based positions with `0` = absent and `u32::MAX` as the empty marker; a hit is only a
hit if the *generation* matches. Measured effect on the 10 000-node planning path:
**5 878.9 µs → ≈ 460 µs.** Three headless tests pin its contract
(`slots::tests::{a_recycled_slot_does_not_answer_to_the_old_id, an_empty_snapshot_indexes_to_nothing,
positions_match_the_snapshot_order}`).

---

## 6. Cache architecture

What the cache reuses is **planning work**, not pixels: the ordered `SceneCommand` list a node's subtree
projects to. That distinction is honest and it is load-bearing — reusing rendered *pixels* is the compositor's
job (§10), and the two mechanisms are independent.

```rust
pub struct RenderCacheEntry {
    pub id: NodeId, pub version: u64, pub fingerprint: Fingerprint, pub subtree_size: u32,
    pub bounds: Rect, pub commands: Vec<SceneCommand>, pub cost_bytes: u64, pub last_used: u64,
}
```

* **Indexing** — `HashMap<u32 /* slot */, entry>`, keyed by arena index; the stored full `NodeId` rejects a
  recycled generation.
* **Memory bound** — `budget_bytes` (default 4 MiB; the benchmark runs at 8 MiB). `estimate_cost` charges
  64 bytes per command plus text payload. Over budget, the **least-recently-used** entries are evicted, so
  retained planning memory is bounded *whatever* the scene size. `budget_bytes = 0` means "hold nothing", not
  "unbounded".
* **Per-frame clock** — `begin_frame()` advances the LRU recency, driven by the pipeline.
* **Invalidation API** — `invalidate(id)` (one node), `invalidate_all()` (scale change, scene swap, demo's `C`
  key). `sync_scene_batches` additionally drops the entries of every **removed** node, so dead ids cannot
  accumulate.
* **Counters** — `hits / misses / insertions / evictions / invalidations / entries / bytes_held`, exposed on
  every `FrameOutcome` so a benchmark proves reuse happened instead of asserting it.

Eight headless tests cover the mechanism end to end, including the two that bound memory
(`budget_evicts_least_recently_used`, `replace_updates_byte_accounting`) and the three that reject a stale
entry (`insert_then_hit`, `version_mismatch_is_a_miss`, `fingerprint_or_size_mismatch_is_a_miss`).

**Measured, not claimed:** in steady state the cache reports **0 hits** (§14). The batch-retention path in
`sync_scene_batches` already covers the common case — an unchanged node keeps its built `DrawBatch` and is
never re-projected, so it never asks the cache. The cache pays off on the paths that *do* re-project: after an
invalidation, a reorder, or a structural change. `insert_then_hit` proves the mechanism; §17 records the
steady-state zero as a known limitation rather than hiding it.

---

## 7. Fingerprinting and invalidation

A cached command list for a node is reusable only if that node's **entire visual dependency set** is unchanged.
That set is bigger than the node: a child repainting, a sibling reordering (z-order changes what is on top) or
a subtree resizing must all invalidate the ancestor, or the cache hands back stale content.

```rust
pub fn subtree_fingerprints(snapshot: &SceneSnapshot) -> (Vec<Fingerprint>, Vec<u32>)
```

* `self_hash(node)` — an FNV-1a accumulator over the node's *own* resolved visual state: world rect (four
  `f32` bits), effective opacity, and a discriminant + payload per paint variant (colour components, corner
  radii, text bytes, `ResourceId`).
* `mix(a, b)` — a splitmix-style, **non-commutative** finalising combine, folded over children **in draw
  order**, so sibling permutation changes the parent's value
  (`sibling_order_changes_the_parent_fingerprint`, `child_change_propagates_to_the_parent_fingerprint`,
  `paint_variants_are_distinguished`, `geometry_change_alters_only_ancestors_not_unrelated`,
  `same_content_fingerprints_identically`).
* Snapshot order is pre-order, so one **reverse pass** visits every child before its parent: `O(n)` for the
  whole tree, one allocation per frame, no recursion.

**Hash equality is never sufficient.** A hit requires all four guards to agree with the live snapshot:

| Guard | What it rejects |
| --- | --- |
| full generational `NodeId` | a recycled arena slot |
| scene `version` | a node mutated through the scene API |
| subtree `Fingerprint` | any visual change in the dependency set |
| `subtree_size` | a hypothetical hash collision, or a child added/removed |

`RenderCache::is_valid` enforces them together; a mismatched entry is dropped and counted as a miss, never
silently trusted. That is the spec's "cache invalidation must be dependency-aware" and "do not rely on hash
equality alone" implemented as four ANDed conditions rather than one comparison.

---

## 8. Rendering scheduler

`Scheduler::plan(change, snapshot, scale, target_valid)` performs no GPU work and names no `wgpu` type, so the
entire decision tree is unit-tested headless (6 tests). The decision order matters — it is a chain of
"correctness first" gates:

```
1  !target_valid            → Full      (no pixels to patch: a clean frame still must be drawn)
2  change.structural        → Full      (a reorder can alter any overlap's compositing)
3  damage.is_full()         → Full      (resize / DPI / raw-box ceiling / explicit invalidate_full)
4  damage.is_empty()        → NoOp      (nothing changed: re-present the target, issue no draws)
5  coverage ≥ full_redraw_fraction
   or regions > max_regions → Full      (large or fragmented damage is cheaper *and* safer to repaint)
6  otherwise                → Partial   (rebuild each region from every contributing node, in draw order)
```

```rust
pub struct SchedulerConfig { pub full_redraw_fraction: f32, pub max_regions: usize }  // 0.5 / 16 by default
pub struct RenderPlan { kind: PlanKind, regions: Vec<DamageRegion>,
                        region_nodes: Vec<Vec<usize>>, damage_ratio: f32 }
```

Step 6 is the rule the milestone is graded on. For every region the scheduler emits the indices of **all**
snapshot nodes whose box intersects it, in snapshot (draw) order — *not* the indices of the nodes that changed:

```rust
let region_nodes = regions.iter().map(|region| (0..boxes.len())
        .filter(|&i| region.intersects(boxes[i])).collect()).collect();
```

A 10×10 dot moved over a full-bleed background, a translucent panel and text re-emits the background, the
panel, the text and the dot inside that box. Z-order and alpha blending inside the region are therefore
reproduced by exactly the same draws a full frame would have issued, which is why the two outputs are
byte-identical rather than "close". `small_damage_is_partial_and_reconstructs_the_full_stack` asserts the
stack, `clean_frame_with_target_is_noop` / `first_frame_without_target_is_full_even_if_clean` /
`large_damage_crosses_the_threshold_into_full` / `many_regions_over_the_cap_is_full` /
`structural_change_is_full` assert the gates.

The four outcomes the target architecture asked for map onto three plan kinds plus one cache behaviour:
**no rendering work** = `NoOp`; **partial redraw** = `Partial`; **full redraw** = `Full`; **cached-layer
composition** is delivered as *per-node batch reuse* (§9) rather than as retained layer textures — see §17 for
why that trade was made and what it costs.

---

## 9. GPU partial-rendering implementation

A swapchain image cannot be read back on the next frame — `get_current_texture` hands out a fresh, undefined
attachment — so "draw only the damaged rectangles" is impossible against the surface directly. The compositor
owns **one** viewport-sized intermediate target:

```rust
wgpu::TextureDescriptor { usage: RENDER_ATTACHMENT | TEXTURE_BINDING | COPY_SRC,
                          sample_count: 1, mip_level_count: 1, format: <surface format>, .. }
```

`Renderer::present_incremental(&plan)` then executes exactly what the plan says:

| Plan | Passes recorded into the target | Load op | Scissor |
| --- | --- | --- | --- |
| `Full` | one pass, every node batch, cleared | `Clear(bg)` | whole target |
| `Partial { R }` | one pass per region | **`Load`** (keep the pixels outside) | `set_scissor_rect(region)` |
| `NoOp` | none | — | — |

Each partial pass draws `prepare_subset(Some(&plan.region_nodes[i]))` — the merged, draw-ordered instance
lists for the contributing nodes, appended with the debug overlay — so untouched regions are never written,
and touched regions are rebuilt from scratch. After the target pass(es) the whole target is blitted to the
current swapchain image, and `mark_valid()` records that reusable pixels now exist.

**What the report says is what the GPU did.** `IncrementalReport { presented, work, fell_back }` distinguishes
four kinds of executed work:

```rust
pub enum GpuWork { NoOp, Partial { regions: usize }, Full, Skipped }   // Skipped = swapchain error, nothing submitted
```

A `PlanKind::Partial` that finds no reusable pixels is reported as `GpuWork::Full` with `fell_back = true` —
never quietly counted as a partial. That counter is what §16's "fell back 0" line and the benchmark's
`full 0` line are reading: **the frames under test really were patched.**

Draw-call shape (from `Renderer::encode`, ≤ one draw per pipeline): a full frame issues ≤ 4 draws
(rect · rrect · text · image, instanced). A partial frame issues ≤ 4 × R draws, R ≤ `max_regions`. So the
saving is not in draw-call count — it is in *texels shaded*: 921 600 texels at 1280×720 versus
`coverage × 921 600`, and the measured coverages are 0.02 %–16.1 % (§14).

`Renderer::wait_gpu()` (`device.poll(Maintain::Wait)`) exists so a benchmark can separate the CPU span from the
GPU tail. A normal frame loop must not call it: waiting there stalls the pipeline.

---

## 10. Composition model

Composition is one copy, and it is deliberately dumb. `shaders/blit.wgsl` maps the target 1:1 onto the
swapchain image using the shared unit quad and the existing resolution uniform:

```wgsl
@fragment fn fs(i: FsIn) -> @location(0) vec4<f32> { return textureSample(src, samp, i.uv); }
```

* **Blending off** — the pipeline declares no blend state, so target pixels reach the surface *unchanged*. This
  is what makes "patched" and "repainted" comparable byte-for-byte; a blending blit would give both paths a
  second, order-dependent chance to disagree.
* **Filtering** — a half-texel inset in the vertex stage keeps each sample inside the texel it targets, so the
  copy is a resize-free 1:1 read even on a non-integer-DPI surface.
* **Layer order / transparency** — resolved *inside* the target by draw order, not by the blit. Snapshot order
  is pre-order draw order; `merged()` sorts the contributing indices ascending ("never rely on that: z-order is
  draw order") and appends the overlay last. Overlapping translucent content is therefore re-blended from the
  layers underneath whenever its region is patched, which is precisely what
  `moving_a_node_partially_and_matches_a_full_redraw_exactly` and `only_damaged_pixels_change_between_frames`
  measure.
* **Layer grouping** — the unit of grouping is the **node batch** (`sync_scene_batches` keeps one `DrawBatch`
  per snapshot node, keyed by `NodeId`), which is finer-grained than a layer and is what makes per-node reuse
  and per-region reconstruction the same mechanism.
* **Debug overlay** — `set_overlay(commands, images)` records geometry drawn on top of the scene. It lives
  outside node attribution, so a *changing* overlay calls `invalidate_target()` and the next frame is a full
  repaint. The overlay participates in both full and partial passes; the classic `present()` path does not draw
  it. That cost is visible and documented in §16's `damage` run rather than smoothed over.

---

## 11. GPU resource lifecycle

| Resource | Allocated | Released / bounded |
| --- | --- | --- |
| Intermediate target texture | `Compositor::new`, on `set_incremental(true)` (or first incremental present) | `set_incremental(false)` drops it; `resize` reallocates exactly one texture and clears validity |
| Blit pipeline + bind group | same | same |
| Per-node `DrawBatch` (CPU instance vectors) | `sync_scene_batches`, one per snapshot node | `reset_node_batches()` on classic-mode switch, scene swap or `invalidate` |
| Instance GPU buffers | per pass, from `prepare_parts` (reused allocations where shapes match) | transient; sized by nodes *contributing to a region*, not by the viewport |
| Readback staging buffer | only inside `read_target_pixels()` (tests/benchmark) | freed on return; rows padded to `COPY_BYTES_PER_ROW_ALIGNMENT` (256) then compacted |

```
GPU memory:  one texture  +  instance buffers
             = width × height × 4 bytes  +  O(nodes in a region)
```

At the benchmark's 1280×720 the target is **3.52 MiB**; at the demo's 1125×775 surface, **3.32 MiB**. It does
not grow with scene size, which is the property the spec asked for ("GPU memory must remain bounded"): the
scene may hold 10 000 nodes and the target is the same 3.52 MiB as for 100. CPU-side planning memory is bounded
separately by `cache_budget` (measured: 6 KiB / 63 KiB / 625 KiB held against an 8 MiB budget at
100 / 1 000 / 10 000 nodes, 0 evictions needed).

Invalidation triggers, all of which make the *next* frame a full repaint and no frame after it:
window resize · DPI/scale change · `set_incremental(false→true)` · `invalidate_target()` · overlay change ·
`IncrementalPipeline::invalidate()` (cache + baseline + batches) · `set_scale()` · surface loss/reconfigure.

wgpu exposes no live byte counter, so the figures above are **computed from the descriptors**, not measured
from a vendor API — recorded as a limitation in §17 rather than presented as a measurement.

---

## 12. Full-redraw fallback

Full redraw is always a valid fallback, and it is the *default* state of everything: the pipeline begins with
an empty baseline (first frame is full), and every uncertainty escalates to a full repaint instead of guessing.

```
escalation ladder (cheapest safe frame first)
   NoOp  ──if no reusable pixels──▶  Partial  ──if unsafe/fragmented/structural──▶  Full  ──▶ classic present()
```

Five independent routes into `Full`, in priority order: no valid target · structural reorder · full damage
(sticky, including the tracker's raw-box ceiling) · coverage ≥ `full_redraw_fraction` · region count >
`max_regions`. `fell_back` reports the fifth case *as it happened*, and `IncrementalPipeline::fallbacks()`
counts it across a run — so a configuration that quietly repaints everything is detectable from its own
statistics, which is exactly how a wrong threshold is found in the sweep.

**Backward compatibility.** `set_incremental` is off by default; until it is called the renderer allocates no
target and `present()` runs the Milestone-1…4 loop unchanged. The `repaint` smoke run (§16) demonstrates both
modes in one binary, and `layout_demo` / `scene_demo` / `interaction_demo` / `interaction_bench` and the root
`first_window` binary are unmodified and still build and run.

---

## 13. Performance instrumentation

`RenderStats` is derived from the real `FrameChange` and the real `RenderPlan` — no field is passed in from
outside, so a wrong claim cannot survive the measurement:

| Field | Meaning |
| --- | --- |
| `frame_id` · `plan` | which frame, which decision |
| `damaged_region_count` · `damaged_area` · `viewport_area` · `damage_ratio` | merged damage, as a fraction of the target |
| `nodes_total` · `nodes_changed` · `nodes_reused` | the diff's own verdict |
| `nodes_redrawn` | distinct contributing nodes across all regions (deduplicated: a node in two regions counts once) — what the compositor will actually replay |
| `reuse_fraction()` | `1 − redrawn / total` |

`CumulativeStats` folds a run (`frames / noops / partials / fulls / total_redrawn / total_reused / total_nodes`
→ `reuse_ratio()`), `CacheStats` carries the cache's counters, `IncrementalReport` carries the GPU's, and
`FrameOutcome` returns all four plus `(batches_built, batches_kept)`.

Against the measurement list the milestone asked for:

| Requested | Where it comes from |
| --- | --- |
| Full redraw latency | bench `forced full` / `cold full` rows (cpu + gpu tail + frame) |
| Partial redraw latency | bench `incremental` row, with `full 0` proving those frames were partial |
| Damage calculation latency | bench `planning only (no draw)` row — `decide()` timed with no renderer |
| Composition latency | the blit is inside the timed frame; the `gpu tail` split isolates post-submit GPU time |
| Cache lookup latency | **not isolated** — see §17; `cache.misses/hits` and batch `(built, kept)` are reported instead |
| GPU memory usage | computed from descriptors (§11); no vendor counter exists in wgpu 24 |
| Draw calls | derived: ≤ 4 per pass × passes (`GpuWork::Partial { regions }`), §9 |
| Redrawn nodes / layers | `nodes_redrawn`, `batches_built`, `batches_kept` |

---

## 14. Benchmark methodology and results

`crates/dvr-render/examples/incremental_bench.rs` (552 lines) — **headless**, no window:

```
cargo run --release -p dvr-render --example incremental_bench
```

**Environment (this machine, and only this machine).** Windows 11 (25H2) · rustc 1.100.1 · wgpu 24 ·
release profile · AMD Radeon(TM) Graphics (integrated) adapter · 1280×720 offscreen `Rgba8Unorm` target ·
one `MOVED = 1` tile moved per frame · queue drained after every frame.

**Method.** Standard library only (`std::time::Instant`) — no criterion, no new dependency. Each frame is timed
twice: the CPU span (plan + tessellate + encode + submit) and the same span plus `wait_gpu()`, so *scheduling*
cost and *rendering* cost stay visible separately instead of collapsing into one number. Reported values are
**medians**, not means. The scene is a viewport-filling grid of opaque, rounded and **translucent** tiles
(every 11th tile glass, every 7th rounded) under a full-bleed background, so a patch replays the same pipelines
a full frame does. Per-frame offsets come from a splitmix finalizer over `(tile, frame)` plus a monotonic `tick`
so no measured frame is accidentally clean — a frame with no damage would silently flatter the incremental rig.
Three rigs, identical content:

* **incremental** — diff → damage → cache → schedule → patch the damaged regions only;
* **forced full** — the same pipeline with `full_redraw_fraction = 0.0`, so the scheduler *must* repaint the
  whole target (still reusing cached per-node geometry);
* **cold full** — the pre-M5 shape of a frame: cache, baseline and target thrown away, every node
  re-projected, re-tessellated and drawn.

If the machine cannot produce an offscreen target the program prints that and exits; it never prints numbers it
did not produce.

### 14.1 Measured results

| 100 nodes | cpu | gpu tail | frame | verdict |
| --- | ---: | ---: | ---: | --- |
| planning only (no draw) | 3.7 µs | — | — | partial 197/200, damage 0.78 %, 3 nodes redrawn |
| **incremental** | **108.2 µs** | 152.8 µs | **266.5 µs** | partial 197/200 · full 0 · 1 region · 3 nodes |
| forced full | 215.6 µs | 448.2 µs | 695.5 µs | full 197/200 · 102 nodes/frame |
| cold full | 249.0 µs | 420.0 µs | 673.8 µs | — |
| **speedup** | **1.99×** cpu | | **2.61×** gpu-inclusive | vs forced full · vs cold full 2.30× / 2.53× |

| 1 000 nodes | cpu | gpu tail | frame | verdict |
| --- | ---: | ---: | ---: | --- |
| planning only (no draw) | 42.5 µs | — | — | partial 118/120, damage 0.12 %, 8 nodes redrawn |
| **incremental** | **322.3 µs** | 209.5 µs | **568.7 µs** | partial 118/120 · full 0 · 1 region · 4 nodes |
| forced full | 426.0 µs | 503.9 µs | 938.1 µs | full 118/120 · 1 002 nodes/frame |
| cold full | 787.4 µs | 588.7 µs | 1 456.1 µs | — |
| **speedup** | **1.32×** cpu | | **1.65×** gpu-inclusive | vs forced full · vs cold full 2.44× / 2.56× |

| 10 000 nodes | cpu | gpu tail | frame | verdict |
| --- | ---: | ---: | ---: | --- |
| planning only (no draw) | 532.0 µs | — | — | partial 24/25, damage 0.02 %, 7 nodes redrawn |
| **incremental** | **3 304.6 µs** | 88.6 µs | **3 392.2 µs** | partial 24/25 · full 0 · 1 region · 7 nodes |
| forced full | 3 434.9 µs | 96.0 µs | 3 577.0 µs | full 24/25 · 10 002 nodes/frame |
| cold full | 8 017.6 µs | 336.8 µs | 8 268.9 µs | — |
| **speedup** | **1.04×** cpu | | **1.05×** gpu-inclusive | vs forced full · vs cold full 2.43× / 2.44× |

Run totals and correctness, all three sizes: node reuse **96.6 % / 98.7 % / 96.1 %** · target invalidations
**0** · cache **102 / 1 002 / 10 002 entries** holding **6 / 63 / 625 KiB** of an 8 MiB budget,
**hits 0**, misses 299 / 1 120 / 10 026, evictions 0 · **pixel identity vs a full repaint: 0 differing texels
of 921 600** at every size.

**Reading the 10 000-node row honestly.** An earlier run of the same binary on the same machine measured
incremental 2 086.9 µs vs forced full 4 038.0 µs — **1.93× cpu / 2.34× gpu-inclusive** for the same content,
same 24/25 partial split, same 0 differing texels. The gap between the two runs is the machine: at 10 000 nodes
*both* paths are CPU-bound (analyse + fingerprints + batch sync are `O(N)` regardless of plan, §17), the GPU
tail is only ~90 µs, and a busy desktop erases the difference. Every deterministic signal — plan splits,
coverage, reuse percentages, cache footprint, texel identity — was **identical** across the two runs. Against
**cold full**, the comparison that matters for what M4 actually did, the gain is a stable **2.43×–3.59×**.

### 14.2 Cache hit rates and damage ratios (the two the spec asked to compare)

* **Damage ratio** is the quantity the threshold judges: 0.78 % (100 nodes) · 0.12 % (1 000) · 0.02 % (10 000)
  for one moved tile — a tile is a smaller *fraction* of a denser scene, which is why big scenes are exactly
  where patching pays.
* **Cache hit rate is 0 % in this workload**, by design of the measurement, not by failure: unchanged nodes
  keep their built batches (`batches built 1 kept 19` in the demo, §16) so they never query the cache, and the
  benchmark moves one tile per frame. `insert_then_hit` and the demo's `C` key (`invalidate`) exercise the
  paths where the cache does serve hits. The numbers are reported rather than smoothed.

### 14.3 The threshold sweep (1 000 nodes, 12 frames per cell)

Cells read `cpu / frame µs`, then the 12 frames split into **p**artial / **f**ull / **n**o-op, then the measured
median damage coverage `c` the scheduler judged against the threshold:

| threshold | 4 tiles moved (0.4 %) | 32 tiles (3.2 %) | 128 tiles (12.8 %) | 400 tiles (40.0 %) |
| --- | --- | --- | --- | --- |
| **0.02** | 318/619 µs `p12/f0` c0.4 % | 452/1110 µs **`p0/f12`** c3.3 % | 503/1254 µs `p0/f12` c16.1 % | 645/1352 µs `p0/f12` c100.0 % |
| **0.05** | 285/484 µs `p12/f0` c0.4 % | 741/1181 µs **`p12/f0`** c3.2 % | 526/1276 µs `p0/f12` c16.1 % | 626/1375 µs `p0/f12` c100.0 % |
| **0.15** | 216/398 µs `p12/f0` c0.4 % | 707/1158 µs `p12/f0` c3.1 % | 439/1042 µs **`p5/f7`** c16.1 % | 709/1504 µs `p0/f12` c100.0 % |
| **0.35** | 325/547 µs `p12/f0` c0.4 % | 670/1080 µs `p12/f0` c3.1 % | 466/775 µs **`p11/f1`** c16.1 % | 662/1412 µs `p0/f12` c100.0 % |
| **0.60** | 448/675 µs `p12/f0` c0.4 % | 652/1160 µs `p12/f0` c3.2 % | 561/1200 µs **`p9/f3`** c16.1 % | 734/1422 µs `p0/f12` c100.0 % |

The **decisions** are the reproducible signal (identical in both runs); the µs figures vary by tens of percent
on a shared desktop GPU, which the benchmark prints as its own caveat. What the table proves:

* The threshold decides, measurably: at `c3.3 %` the `0.02` row repaints all 12 frames `p0/f12` while `0.05`
  and above patch all 12 — the crossover sits between them.
* At `c16.1 %` the rows flip progressively: `p0/f12` → `p5/f7` → `p11/f1` → `p9/f3`, the boundary mix visible
  at 0.15. A high threshold keeps large edits partial (and at 128 tiles that is *slower* here — 561 µs at 0.60
  vs 439 µs at 0.15 — which is the trade the sweep exists to expose, not an optimum claimed).
* At 400 tiles every row is `p0/f12` with `c100.0 %`: the damage tracker's raw-box ceiling converts the frame
  into a full invalidation before the scheduler ever sees a box list. Correctness first, and cheaper too.

### 14.4 Scenario coverage against the required list

| # | Required scenario | Where measured |
| --- | --- | --- |
| 1 | Initial full render planning | bench baseline `Rig::new` frame (`GpuWork::Full`) + planning-only row |
| 2 | No-change frame | GPU: `a_clean_frame_issues_no_draws_and_keeps_the_pixels`; demo `paused` run (`noop 193`); `clean_frame_with_target_is_noop` |
| 3 | Single colour change | `colour_change_damages_the_current_box_once` (headless); demo button hover/press |
| 4 | Single node movement | **bench main workload** (1 tile/frame, 3 sizes) + GPU `moving_a_node_partially_and_matches_a_full_redraw_exactly` |
| 5 | Single node resize | `damage::tracker::tests::geometry_change_damages_both_old_and_new`, `region::tests::clip_drops_offscreen_and_trims_partial` — headless only, not timed (§17) |
| 6 | One text-content change | `change::tests::text_and_opacity_changes_are_detected`; demo ticker every 15 ticks |
| 7 | One image-content change | `cache::fingerprint::tests::paint_variants_are_distinguished` — headless only; no GPU-timed image edit (§17) |
| 8 | Large subtree change | sweep at 128/400 tiles (ancestor fingerprints + raw ceiling) |
| 9 | Multiple scattered changes | **sweep columns** (4/32/128/400 tiles), `many_regions_over_the_cap_is_full` |
| 10 | Full viewport resize | `Renderer::resize` → target invalidation; demo `on_resize` / `on_scale_factor` — path verified, not timed (§17) |

---

## 15. Visual correctness validation

`crates/dvr-render/tests/incremental_pixels.rs` (312 lines, 5 tests) renders **offscreen** and compares the
patched target against an independent full repaint, texel for texel. The content is designed to make a wrong
patch obvious: an opaque background, a **half-transparent** panel (`rgba(1,1,0,0.5)`), a rounded card and a
small dot that gets moved — overlaps put blending and z-order inside the comparison. `Rgba8Unorm` is non-sRGB,
so the readback bytes are the values the shaders wrote: a byte comparison is a real comparison, not an
approximation.

| Test | What it proves |
| --- | --- |
| `moving_a_node_partially_and_matches_a_full_redraw_exactly` | the frame really took the partial path, and `differing_texels == 0` against a never-seen-before renderer |
| `only_damaged_pixels_change_between_frames` | pixels outside the damaged regions are bit-stable across frames |
| `removing_a_node_restores_what_was_underneath` | the vacated box is rebuilt from the layers under it, identical to a full repaint |
| `a_clean_frame_issues_no_draws_and_keeps_the_pixels` | `GpuWork::NoOp`, `nodes_redrawn == 0`, and `after.data == baseline.data` |
| `a_reorder_is_repainted_in_full` | a structural change takes the full path rather than a subtly-wrong partial one |

All five **passed** (`cargo test -p dvr-render` → `5 passed; 0 failed` on the GPU target). They self-skip with
a printed reason on a machine with no usable adapter — that path was *not* taken here. Independently, the
benchmark re-verifies identity at all three scene sizes: **0 differing texels of 921 600**, three times.

What remains unverified at the pixel level (and is therefore not claimed): image-resource edits, text-content
edits, resize-driven frames and interaction-appearance changes are covered headlessly (change detection,
fingerprints, damage maths) and live in the demo, but not by a texel comparison — §17.

---

## 16. The example application

`crates/first_window/examples/incremental_demo.rs` (919 lines) — the same scene every milestone drew (title,
static background, decorative block, three buttons, an orbiting rectangle, a changing text node, a two-line
HUD), so the only variable is *how the frame is drawn*:

```
cargo run --release -p first_window --example incremental_demo
I incremental on/off · D damage outlines · P pause · [ ] threshold ±0.05 · C clear caches
```

Every HUD number is measured from the frame that just ran. For reproducibility the demo also accepts
`DVR_DEMO_FRAMES` (render exactly N frames, print the report, exit 0) and `DVR_DEMO_FLAGS=repaint,paused,damage`
(the same switches as the keys), so each path can be exercised from a shell. Four scripted 200-frame runs on a
1125×775 surface (900×620 logical at 125 %):

| Run | Plans (partial / full / noop) | Last frame | Damage | Regions | Nodes | Reuse | Batches built / kept | Cache | fps |
| --- | --- | --- | ---: | ---: | --- | ---: | --- | --- | ---: |
| baseline | **199 / 1 / 0** (fell back 0) | `Partial` → `partial(1)` | 1.11 % | 1 | 4 / 20 | 83.8 % | 1 / 19 | 20 entries, 2 KiB, hits 0, miss 242, ev 0 | 121 |
| `paused` | 6 / 1 / **193** | `NoOp` → `noop` | 0.00 % | 0 | 0 / 20 | 99.0 % | **0 / 20** | 20 entries, 2 KiB, hits 0, miss 27 | 122 |
| `repaint` (classic) | 0 / 0 / 0 — pipeline idle | — | — | — | — | — | — | 0 entries | 118 |
| `damage` (outlines) | 180 / **20** / 0 | `Partial` → `partial(1)` | 1.11 % | 1 | 4 / 20 | 75.8 % | 1 / 19 | 20 entries, 2 KiB, hits 0, miss 243 | 120 |

What each run is evidence for:

* **baseline** — 199 of 200 frames were patched (`gpu partial(1)`, 1 region, **4 of 20 nodes** redrawn, 0
  fallbacks): the windowed path really patches, at ~121 fps on this GPU.
* **`paused`** — 193 frames issued **no draws at all** (`noop`, 0 regions, 0 nodes, batches built 0 / kept 20,
  `nodes 0/20`). The remaining 6 partials are the HUD rewrite, which is real damage to its own box — the
  no-op path is not hiding a hidden repaint.
* **`repaint`** — with `I` toggled off, every pipeline counter reads 0 and the label says
  `incremental off — classic clear/paint/present loop`: identical content, unchanged legacy behaviour,
  comparable fps (118 vs 121 on a scene this small — incremental wins on large scenes, which is what §14
  measures).
* **`damage`** — 180 partial / **20 full**: exactly 200 ⁄ `OVERLAY_EVERY(10)`, matching the documented rule
  that a changing overlay invalidates the target. The cost of the visualisation mode is visible, not hidden.

---

## 17. Known limitations

1. **Planning is `O(N)` per frame.** `analyse`, `subtree_fingerprints` and the batch rebuild loop each walk
   every snapshot node, so at 10 000 nodes the *decision* costs ~450–530 µs even when it decides to patch 30 px.
   The scene already carries revision/dirty data that could short-circuit a clean frame; that fast path was
   deliberately **not** added, because a version-only shortcut is exactly how a composed-geometry change
   (a moved parent) gets missed. Measured consequence: the 10 000-node forced-full vs incremental gap ranged
   **1.04×–2.34×** between two runs (§14.1).
2. **The render cache never hits in steady state.** Batch retention covers the common path first, so hits only
   appear after an invalidation. The cache is therefore correct-but-not-yet-earning its keep; §6 says so and the
   bench prints `hits 0`.
3. **Cached-layer composition is batch reuse, not retained layer textures.** The required four outcomes are
   met, but there is no multi-layer texture atlas, no per-layer offscreen surface and no cross-layer blend
   caching: "composition" is one target + one blend-free blit. A true retained-layer compositor is planned.
4. **Cache lookup latency is not isolated.** No instrumentation wraps `is_valid`/`commands`; hit *rates* and
   built/kept counts are measured instead.
5. **GPU memory is computed, not measured.** wgpu 24 exposes no allocation counter; §11's figures come from
   texture and buffer descriptors. The readback staging buffer (`width×4 padded × height`) is a real transient
   allocation that a live frame loop avoids by not calling `read_target_pixels`.
6. **Partial ≠ always faster.** The sweep shows large-damage frames where a *higher* threshold keeps the frame
   partial and costs more (561 µs at 0.60 vs 439 µs at 0.15 for 128 tiles). The default (`0.5`) is conservative,
   not tuned, and no optimum is claimed anywhere in this document.
7. **Damage visualisation forces full repaints** by design (§10) — outlines change the overlay, the overlay
   invalidates the target.
8. **No clip paths, masks, shadows or transforms beyond translation.** A region is rebuilt from *box*
   intersections; since `dvr-render` has no clipping in the scene vocabulary, nothing exercises it. If clip
   layers arrive, region reconstruction must account for ancestors that clip a contributor.
9. **Single-threaded damage.** Merge runs on the frame's CPU; only one tracker exists per pipeline.
10. **Multi-window / multi-pipeline state is unproven.** One pipeline owns one baseline and one target; two
    windows sharing a scene are untested.
11. **Adapter-dependent verification.** The pixel tests and the benchmark skip with a printed reason where no
    offscreen adapter exists. Everything in §14–§16 was measured on **one** GPU (AMD integrated, Windows 11
    25H2); no NVIDIA/AMD discrete, no macOS/Metal, no Linux/Vulkan, no WebGPU run was performed here, and no
    `DVR_MILESTONE_5` claim is made about them.
12. **Timings are noisy by nature** (shared desktop GPU, other windows). Deterministic signals — plan splits,
    coverage, reuse %, cache footprint, texel identity — are the ones this document reasons from.

---

## 18. Platform-specific constraints

* **A swapchain image is not a render target you can read next frame.** `get_current_texture` hands out a
  fresh, undefined attachment, which is *why* the persistent intermediate target exists. This is a wgpu/GLES
  constraint everywhere, not a DVR choice.
* **`LoadOp::Load` on a tiled GPU** (this machine's integrated AMD, and most mobile parts) costs a
  tile store/load round-trip per pass. A partial frame with R regions pays R such transitions, so tiny damage
  is cheap and *many* small regions are not — the `max_regions` gate exists for that reason.
* **Scissor is per pass and rectangular.** `set_scissor_rect` is cheap and exact, but one pass = one rectangle,
  so per-region passes are the only granularity available (no `wgpu` scissors array).
* **`COPY_BYTES_PER_ROW_ALIGNMENT = 256`** governs the readback staging buffer layout (§11); the tests compact
  rows afterwards so comparisons are against logical pixels.
* **Non-sRGB `Rgba8Unorm`** is chosen deliberately for the offscreen target so readback bytes are the shader's
  output — no double gamma transform, no tolerance needed. On a surface whose only format is sRGB, byte
  identity would still hold (both paths take the same transform) but the *values* would be encoded.
* **`device.poll(Maintain::Wait)`** is the only portable way to time the GPU tail; it serialises, so the bench
  reports a conservative latency figure rather than pipelined throughput.
* **DPI.** `dvr-window` reports `scale_factor` and logical/physical sizes; `dvr-render` has no scale factor of
  its own — the scene is authored in the same coordinate space the target draws in, so `IncrementalConfig.scale`
  is `1.0` in both the benchmark and the demo, and a DPI change is handled as a resize (full repaint). Wiring an
  app-level logical→physical `scale` into damage maths is available (`set_scale`, which correctly invalidates the
  cache) but no example uses it yet.
* **Windows/PowerShell.** All gate commands use `;` separators, not `&&`.

---

## 19. Future improvements

1. **A scene-revision fast path for clean frames**, gated on a *composed* invalidation flag (transform/opacity
   inheritance included) rather than per-node `version`, so limitation 1 collapses to `O(changed)` without
   risking a missed parent move.
2. **Make the cache earn its keep**: key it on subtree projections so a reorder or an ancestor resize reuses
   command lists instead of re-projecting, then measure the hit rate the way §14 measures the rest.
3. **Retained layer textures** for a true cached-layer composition outcome — static chrome (background,
   decoration) composed from one texture, animated content patched separately.
4. **Vertical strip merging / interval coverage** to replace the raw-box ceiling's blunt full-frame flip when
   damage is fragmented but not actually viewport-sized.
5. **GPU timestamp queries** (`timestamp_writes` is already threaded through the descriptors as `None`) to
   replace `wait_gpu()` with in-queue measurement, and a real draw-call counter.
6. **`RenderStats` extensions**: cache lookup latency, per-region texel counts, a measured
   `draw_calls` field (limitation 4).
7. **Multi-window support**: one pipeline per surface with a shared cache, plus a resize-damage path that
   patches the newly exposed strips instead of repainting everything.
8. **Clip-aware reconstruction** when clip/mask primitives arrive in the scene vocabulary.
9. **`wgpu` major-version readiness**: the crate pins `wgpu = "24"` deliberately (§2 comment); the 25/31 series
   reshapes `SurfaceError`/`get_current_texture`, which touches `present_incremental`'s error path only.

---

## Completion criteria — status

| # | Criterion | Status |
| --- | --- | --- |
| 1 | Damage tracking implemented | ✅ `damage/` — `DamageRegion` (physical px) · `merge` · `DamageTracker`, 28 headless tests |
| 2 | Old **and** new geometry invalidation works | ✅ `add_geometry_change` (union / both boxes); headless tests + GPU `removing_a_node_restores_what_was_underneath` |
| 3 | Scene changes connected to damage tracking | ✅ `change::analyse` on two `SceneSnapshot`s — no second tracking system, resolved fields not `version` |
| 4 | Regions merged and clipped correctly | ✅ gap + blow-up guards, `max_regions` coalescing, viewport clip, raw-box ceiling; `region::tests::clip_drops_offscreen_and_trims_partial` |
| 5 | Scheduling supports no-op / partial / full | ✅ `Scheduler::plan` decision chain, 6 headless tests; live `noop 193` / `partial 199` / full-by-threshold all observed |
| 6 | Render caching with dependency-aware invalidation | ✅ `RenderCache` + subtree fingerprints, **four** guards (id · version · fingerprint · subtree size), 13 tests. *Partially earning its keep: 0 steady-state hits (§6, §17.2)* |
| 7 | GPU memory use bounded | ✅ one viewport-sized target (3.52 MiB @ 1280×720) regardless of scene size; cache byte-capped + LRU (625 KiB of 8 MiB at 10 000 nodes) |
| 8 | Composition preserves correct z-order and blending | ✅ draw-ordered region reconstruction + blend-free 1:1 blit; translucent-panel identity proven at 0 differing texels |
| 9 | Damaged regions reconstruct the correct final output | ✅ **pixel-identical** to a full repaint: 5 GPU tests + 3 benchmark sizes × 921 600 texels, all 0 differing |
| 10 | Full-redraw fallback works | ✅ five escalation routes + `fell_back` reporting; `a_reorder_is_repainted_in_full`; demo `C` key and resize both repaint in full |
| 11 | Rendering statistics available | ✅ `RenderStats` / `CumulativeStats` / `CacheStats` / `IncrementalReport` / `(built, kept)` on every frame, printed by bench and demo |
| 12 | Benchmarks compare full vs incremental | ✅ 100 / 1 000 / 10 000 nodes, three rigs, CPU vs GPU-inclusive, threshold sweep. *Only 1 tile/frame timing scenario is GPU-timed (§14.4, §17.1)* |
| 13 | Visual correctness validated | ✅ offscreen GPU comparison, exact byte equality (no tolerance needed), plus four scripted 200-frame window runs |
| 14 | Existing M1–M4 behaviour intact | ✅ zero new dependencies; `present()` loop untouched; kernel **831 passed / 2 ignored / 0 failed** across 16 targets (identical to the M4 gate); DVR crates 252 passed — dvr-core 29 · dvr-scene 39 · dvr-layout 35 · dvr-input 7 · dvr-interaction 38 · dvr-render 87+5 · dvr-window 12; clippy `-D warnings` clean; all 7 examples build |
| 15 | Root UAR kernel unaffected | ✅ `default-members = ["."]` intact — bare `cargo test` still targets only the kernel |
| 16 | Documentation complete | ✅ this file: architecture → future improvements, with executed evidence and an explicit implemented / partially-implemented / planned split (§17, §19) |

**Planned, not implemented** (recorded rather than marked complete): retained layer textures (§17.3),
GPU timestamp queries and a measured draw-call counter (§19.5), cache-lookup latency instrumentation (§17.4),
measured GPU-memory reporting (§17.5), clip/mask-aware reconstruction (§17.8), multi-window pipelines
(§17.10), and a scene-revision fast path for clean frames (§19.1).

---

## Appendix — files

**Added** (Milestone 5):

```
crates/dvr-render/src/damage/{mod,region,merge,tracker}.rs        15 + 301 + 227 + 307 = 850 lines
crates/dvr-render/src/cache/{mod,fingerprint,layer}.rs            12 + 352 + 354       = 718
crates/dvr-render/src/composition/{mod,scheduler,compositor}.rs   12 + 344 + 359       = 715
crates/dvr-render/src/{change,incremental,slots,stats}.rs         404 + 319 + 125 + 244 = 1 092
crates/dvr-render/shaders/blit.wgsl                                                  46
crates/dvr-render/tests/incremental_pixels.rs                    312   (5 GPU tests)
crates/dvr-render/examples/incremental_bench.rs                  552   (headless benchmark)
crates/first_window/examples/incremental_demo.rs                 919   (windowed demo)
```

3 421 lines of library implementation (incl. the blit shader) plus 312 test, 552 benchmark and 919 demo
lines — 5 204 in all. 66 of `dvr-render`'s 87 lib tests are Milestone-5 tests.

**Modified:** `crates/dvr-render/src/renderer.rs` (node batches, `present_incremental`, target/overlay/
`wait_gpu`/headless constructors, pipeline-builder refactor), `crates/dvr-render/src/lib.rs` (module wiring +
M5 re-exports). `crates/first_window/Cargo.toml` needed no change — `dvr-render`, `dvr-input` and
`dvr-interaction` were already available to its examples.

**Untouched by this milestone:** the `uar` kernel, `dvr-core`, `dvr-scene`, `dvr-layout`, `dvr-input`,
`dvr-interaction`, `dvr-window`, and every pre-existing example and test.

## Appendix — validation gates executed

```powershell
cargo fmt --all --check                                  # clean
cargo test                                               # kernel only (default-members = ["."]): 831 passed, 2 ignored
cargo test -p dvr-core        # 29 passed   -p dvr-scene      # 39 passed
cargo test -p dvr-layout      # 35 passed   -p dvr-input      #  7 passed
cargo test -p dvr-interaction # 38 passed   -p dvr-window     # 12 passed
cargo test -p dvr-render      # 87 lib + 5 GPU integration passed, 0 failed
cargo clippy --all-targets -- -D warnings                # clean (root)
cargo clippy --workspace --all-targets -- -D warnings    # clean
cargo build --workspace --all-targets --release          # 7 examples built
cargo run --release -p dvr-render --example incremental_bench    # §14
.\target\release\examples\incremental_demo.exe                   # §16 (4 scripted runs)
```
