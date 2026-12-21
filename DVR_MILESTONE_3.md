# DVR — Milestone 3: Independent Layout Engine

Milestone 1 put pixels on a real GPU. Milestone 2 made the scene the source of truth and turned draw commands
into a derived snapshot. Both still required the application to author **where** every node sits. Milestone 3
removes that burden: nodes now declare *how they want to be sized and placed*, and a dedicated engine computes
the geometry — deterministically, incrementally, and with **no knowledge of the GPU at all**.

The layout engine is **GPU-independent by construction**: `dvr-layout` depends only on `dvr-core` (geometry +
the layout vocabulary) and `dvr-scene` (the node tree). It names no `wgpu`, no `winit`, no windowing type, and
runs headless — the `layout_demo` and `layout_bench` examples prove an entire solve-and-commit cycle with no
window. The renderer is **unchanged**: it keeps projecting plain `SceneSnapshot`s; layout simply fills in each
node's *resolved* box beforehand, and the snapshot (which already prefers resolved geometry) carries it.

DVR is **not a separate project**. It lives inside the single UAR repository (`d:\UAR`) as workspace members.
The `uar` kernel stays the root package; `default-members = ["."]` guarantees a bare `cargo build/test/
clippy/doc` at the root still targets only the kernel, so the existing **831-test** gate is byte-for-byte
unchanged. The new `dvr-layout` crate is added to `members` and built on demand with `cargo -p dvr-layout`.

```
d:\UAR\Cargo.toml
  [workspace]
  resolver = "3"
  default-members = ["."]                              # bare cargo commands = kernel only
  members = ["crates/dvr-core", "crates/dvr-scene", "crates/dvr-layout",
             "crates/dvr-window", "crates/dvr-render", "crates/first_window"]
```

### The governing principle

> The layout engine calculates **geometry, not pixels**. The scene owns declared structure. The engine owns the
> algorithms and the computed result. The renderer consumes resolved geometry. DVR is not a CSS clone — it is a
> focused layout system for native visual applications.

---

## 1. Architecture

The dependency direction is strictly acyclic. Layout *data* lives in the base crate so scene nodes can carry a
declared style without the scene depending back on the layout *engine* (which would form a cycle:
layout → scene → core).

```
first_window (bin + scene_demo)             ── composition root: window + renderer + scene
     │
     ├── dvr-layout ── the engine: measure / arrange / cache / commit  (NO wgpu, NO winit)
     │      │            depends on dvr-core + dvr-scene
     │      ├── dvr-scene   (reads the node tree, writes resolved boxes)
     │      └── dvr-core
     │
     ├── dvr-scene ── the semantic source of truth (carries a declared LayoutStyle per node)
     │      └── dvr-core    (geometry + the layout vocabulary: LayoutStyle & friends)
     │
     └── dvr-render ── wgpu backend + the scene→command bridge (UNCHANGED by Milestone 3)
              ├── dvr-scene   (consumes read-only SceneSnapshot, now carrying resolved geometry)
              └── dvr-core
```

Two rules keep the layers honest:

* **Declared intent is separate from computed result.** A node carries a [`LayoutStyle`](#2-layout-data-model)
  (what it wants). The engine writes a solved box into a *different* slot (`Node::resolved`). A node never reads
  its own solved frame back into its style — that is what prevents feedback oscillation.
* **Layout never reaches the GPU, and the GPU never reaches layout.** `dvr-layout` compiles and tests headless;
  `dvr-render` does not depend on `dvr-layout`. The only coupling is the *snapshot*, which is already the
  renderer's sole view of the scene.

### Module map

| Crate / module          | Responsibility |
|-------------------------|----------------|
| `dvr-core::layout`      | The **vocabulary** (plain, validated data types): `Dimension`, `TrackSize`, `Edges`, `Display`, `PositionMode`, `MainAxis`, `LayoutDirection`, `Alignment`, `Justification`, `Overflow`, `FlexItem`, `GridPlacement`, `LayoutStyle` + `validate()`. No algorithms. |
| `dvr-scene::node`       | Adds a `LayoutStyle` (declared) and a `ResolvedGeom` slot (computed) to every `Node`. |
| `dvr-scene::tree`       | `create_node_with_layout` / `set_layout` (validated mutations); `set_resolved` (engine write-back); `snapshot()` prefers resolved geometry. |
| `dvr-layout::frame`     | `ComputedLayout` — one node's solved parent-relative box (`origin`, `size`, `assigned`). The engine's output unit. |
| `dvr-layout::measurer`  | The `Measurer` seam: turns authored content + available space into an intrinsic leaf size. Ships `AuthoredMeasurer` (no text/GPU dependency). |
| `dvr-layout::flex`      | The single-line flex line solver (`flex_intrinsic`, `flex_arrange`). |
| `dvr-layout::grid`      | The grid track solver (`grid_intrinsic`, `grid_arrange`) with explicit placement + spans. |
| `dvr-layout::engine`    | The orchestrator: the scene mirror, `measure` / `arrange`, the fingerprint cache + invalidation, stats, and `commit`. |

---

## 2. Layout data model

Everything a node declares lives in `dvr-core::layout` as plain data. The engine reads it; nothing in the model
computes a position.

### Dimension kinds

| Variant | Meaning | Resolves against |
|---------|---------|------------------|
| `Dimension::Auto`     | Defer to content / fill (border-box inner). | — (engine decides) |
| `Dimension::Pixels(v)`| A literal length in logical px. | — |
| `Dimension::Percent(p)`| `p` (0..=100) of the containing block's **inner** size. | reference box |
| `TrackSize::Fr(f)`    | A fraction of the grid's leftover free space. | grid content box |

`FlexItem { grow, shrink, basis }` carries the flex coefficients; `basis` is itself a `Dimension`.

### Constraint & spacing fields

`min_width`/`max_width`/`min_height`/`max_height` (optional clamps), `margin`/`padding` (`Edges`), `gap`
(flex), `row_gap`/`column_gap` (grid). `Edges` is reused for margin and padding and offers `horizontal()`,
`vertical()` and `content(outer)` (the inner box after subtracting padding).

### Validation at the boundary

`LayoutStyle::validate()` is called by every scene mutation that accepts a style (`create_node_with_layout`,
`set_layout`), so **the engine never sees a poison value**. It rejects:

* non-finite (`NaN` / `±inf`) anywhere;
* `Dimension::Percent` / `TrackSize::Percent` outside `0..=100`;
* negative `Pixels` dimensions;
* negative padding, negative `gap` / `row_gap` / `column_gap`;
* `min > max` on either axis;
* negative `flex.grow` / `flex.shrink`, non-finite basis;
* zero / absurd grid spans (`col_span`/`row_span` of 0).

A rejected style returns `SceneError::Invalid` and the scene is left unchanged — validation happens before any
mutation commits.

---

## 3. Absolute positioning

A node with `PositionMode::Absolute` is pulled out of flow and placed against the padding box of its containing
block using its insets:

* width/height resolve from `Dimension` (pixel / percent / auto-stretch from opposing insets), clamped by
  min/max;
* `left`/`right` fix `x` (with auto stretch when both are given); `top`/`bottom` fix `y`;
* **right/bottom insets anchor to the far edge** (`x = ref − right − width`), so corner pinning works;
* nested absolutes resolve relative to their nearest laid-out ancestor box;
* visibility is honoured (an invisible node still occupies its slot in geometry queries; `Display::None` yields
  a zero box).

The scene's transform remains **translation-only** (a `Vec2` offset + scale composed at snapshot time) — this
limitation was inherited from Milestone 2 and is deliberately not expanded here; the engine produces the
layout origin, the transform is applied downstream at snapshot time.

---

## 4. Two-phase algorithm: measure then arrange

Layout is a recursive two-phase pass rooted at the scene root, which is arranged into the exact viewport box.

### Measure (top-down, produces sizes)

`measure(id, available)` computes and **caches** a node's border-box size:

1. Compute the content area (`available` minus padding).
2. Recurse into children, measuring each within that content area.
3. Derive this node's intrinsic content size by display:
   * **leaf** → `Measurer::measure(authored, available)` (default: the authored box — no text/GPU dependency);
   * **Flex** → `flex_intrinsic` (main = Σ bases + gaps, cross = max cross), oriented by axis;
   * **Grid** → `grid_intrinsic` (Σ fixed + intrinsic auto tracks, cross = max track);
   * **Block** → stacked children.
4. Apply declared `width`/`height` overrides (pixel/percent win over auto; auto width fills for block/grid).
5. Add padding back and clamp by min/max.

### Arrange (top-down again, with definite boxes, produces frames)

`arrange(id, border)` places every child by dispatching on the container's `display`:

* **Flex** → build `FlexItemIn`s from measured children (honouring basis, grow, shrink, min/max, margins, and
  the *container's* cross `align` unless a child sets `align_self`), run `flex_arrange`, write each item's frame;
* **Grid** → build `GridItemIn`s (explicit placement + spans), run `grid_arrange`, write frames;
* **Block** → relative children keep authored placement (the engine emits **no frame** for them — see backward
  compatibility below);
* **then** `arrange_absolutes` places any `PositionMode::Absolute` children by insets.

Neither phase names a GPU type, and `arrange` drives `measure` for its descendants, so no separate root measure
is required.

---

## 5. Flex implementation

`dvr-layout::flex` is a deterministic single-line flexbox solver (no wrap). It takes oriented
`FlexItemIn { base_main, base_cross, grow, shrink, min/max(main,cross), four margins, align }` values plus the
content box, and produces `FlexItemOut { main, cross, main_pos, cross_pos }`.

Pipeline:

1. **Resolve base main size** from `flex.basis` (pixel/percent) else the measured content box.
2. **Shrink** (when total base > available): distribute the deficit proportional to `shrink × base`, clamping
   each item at `min_main`. A single proportional pass is used; if a clamp "spends" less than its share, the
   remainder is *not* re-redistributed — this is the documented, oscillation-free simplification that lets a
   line overflow slightly rather than iterate to an exact fit.
3. **Grow** (when free space remains): distribute proportional to `grow`, clamped at `max_main`.
4. **Cross size**: `Stretch` fills the cross box (subject to min/max); `Start`/`Center`/`End` keep the measured
   cross and position it.
5. **Justify-content** offsets the run along the main axis: `Start`/`Center`/`End`, plus
   `SpaceBetween`/`SpaceAround`/`SpaceEvenly` computed from the leftover after gaps.
6. **RTL** (`LayoutDirection::Rtl`): the run is laid out left-to-right and then mirrored against the far edge,
   so margins stay on the correct logical side.

Gap, container padding, and per-item margins are all folded into positions. Deterministic rounding: all math is
`f32` with a fixed operation order; a given tree + viewport always yields identical frames.

---

## 6. Grid implementation

`dvr-layout::grid` solves an explicit-rows × explicit-columns grid:

* **track kinds**: `Fixed(px)`, `Percent(ref)`, `Auto` (intrinsic = the largest item placed in the track), and
  `Fr` (a share of the space left after the non-`fr` tracks and gaps are subtracted);
* **gaps**: independent `row_gap` and `column_gap`, encoded directly into the track offsets;
* **placement**: each item carries a `GridPlacement { col, row, col_span, row_span }`. Explicit lines win over
  order; items with `None` lines are auto-placed into the next free cell;
* **spanning**: a spanning item's size is the sum of the tracks it covers plus the interior gaps
  (`span_extent`); a spanning item also raises the intrinsic size of an `Auto` track it lands in.

### Documented grid limits

* **No `minmax()` and no named lines** — tracks are `Auto | Fixed | Percent | Fr` only.
* **Implicit tracks are `Auto`.** Content placed beyond the explicit template grows the grid with auto-sized
  tracks rather than erroring.
* **Automatic placement is row-major** and does not run the full CSS dense/backfill algorithms or `grid-auto-flow`
  policies — deliberate, since DVR wants a predictable native grid, not every CSS Grid feature.

---

## 7. Dependency invalidation & cache design

The engine keeps a private **mirror** of the scene — one `FNode` per live node holding exactly the inputs it
reads plus its cached outputs — and advances it incrementally across passes. It never re-derives from the scene
what it can diff against.

### The fingerprint

Each `FNode` stores an FNV-1a **fingerprint** over the layout-relevant inputs only:

```
fingerprint = fnv1a( style_hash,  authored content size,  visible,  child id-set )
```

Notably it **excludes** colour, text content, opacity, and any other visual-only attribute. A node is
`self_dirty` when its fingerprint changes.

### Dirtiness propagation

After refreshing the mirror (`sync`, a pre-order walk), dirtiness is propagated **bottom-up** into a
`subtree_dirty` flag over a post-order node list: a node is `subtree_dirty` if it is `self_dirty` **or any
descendant is**. Because a child's size feeds its parent's intrinsic size, **resizing a child dirties the
whole ancestor chain**, while unrelated sibling subtrees stay clean.

### The two caches

* **measure cache**: `measured = Some((available, size))` — reused only when the node is `!subtree_dirty` *and*
  the offered `available` is identical;
* **arrange cache**: `arranged = Some(border)` — reused when `!subtree_dirty` *and* the border box is unchanged,
  so the subtree keeps its previously assigned frames.

### What triggers what

| Change | Fingerprint? | Layout work | `RecalcReason` |
|--------|-------------|-------------|----------------|
| Colour / text / opacity edit | no | **zero** (pure cache hits) | `Clean` |
| A node's authored size | yes | its ancestor chain | `Content` |
| A `LayoutStyle` field | yes | its ancestor chain | `Style` |
| Add / remove / re-parent / reorder | yes (child-set) | affected ancestors | `Structure` |
| `update_visibility` | yes | its ancestor chain | `Visibility` |
| Viewport change | — (root avail) | whole tree | `Viewport` |
| No change on re-run | no | **zero** | `Clean` |
| First pass on a scene | — | whole tree | `Initial` |

### Instrumentation

Every pass returns `LayoutStats { nodes_measured, nodes_arranged, cache_hits, cache_misses, passes, reason }`.
`nodes_measured`/`nodes_arranged` count *actual* work only (a cache hit does not increment them), so the numbers
are honest evidence for the incremental claim rather than a restatement of the node count. See
[benchmark methodology](#10-benchmark-methodology) for measured figures.

---

## 8. Scene integration

Milestone 3 **extends** `dvr-scene` without rewriting it. Preserved unchanged: generational `NodeId`s, mutation
safety, hierarchy validation, scene `revision` numbering, the existing `DirtyFlags`, and immutable-snapshot
behaviour. Added:

* `Node.layout: LayoutStyle` — declared intent (default = a plain block, so existing scenes are unaffected);
* `Node.resolved: Option<ResolvedGeom>` — the engine's computed box, a distinct field from the authored
  `VisualState`;
* `Scene::create_node_with_layout` and `Scene::set_layout` — both run `LayoutStyle::validate()`;
* `Scene::set_resolved(id, position, size)` — writes **only** `resolved`; bumps `version` + revision; marks
  `PAINT | HIT` dirty but **not** `LAYOUT` (whether the *next* layout is needed is the engine's decision, not a
  scene mutation); a re-commit of an identical box is a no-op (no revision churn).

### Safe commit — never losing concurrent mutations

`LayoutEngine::layout` takes `&Scene` (read-only) and never mutates it. `commit(scene, output)` writes back
*selectively*:

* it writes only frames whose `assigned` flag is set, and
* for each node it re-checks the fingerprint against the current scene. If the node went stale, or its **authored**
  layout inputs changed after the pass, the frame is **skipped** (`CommitReport.skipped_stale`) rather than
  clobbering the newer edit; the next pass will pick the change up.

`CommitReport { written, skipped_unassigned, skipped_stale, revision_matched }` reports the outcome. Authored
fields are never overwritten by a resolved write. This is validated by the
`scene_mutation_during_layout_is_not_clobbered` test.

### Backward compatibility with Milestone 2

Flow frames are assigned **only** inside `Flex`/`Grid` containers and to `Absolute` children. A plain block tree
therefore produces **no frames**, so committing it writes nothing and the snapshot keeps every node's authored
geometry — a scene that declares no layout renders byte-for-byte as in Milestone 2. A flex/grid panel nested in
a block still lays its children out relative to its own authored box. Guarded by
`block_tree_commits_nothing_and_matches_authored`.

---

## 9. Renderer integration

No `dvr-render` pipeline is touched. The one change that makes rendering use resolved geometry is already in
`Scene::snapshot()`, which computes each node's base box as:

```rust
let base_pos  = node.resolved.map(|r| r.position).unwrap_or(node.state.position);
let base_size = node.resolved.map(|r| r.size).unwrap_or(node.state.size);
```

so once layout has committed a resolved box, the snapshot — and therefore the rectangle / rounded-rectangle /
image / text pipelines and the `ResourceId → ImageHandle` mapping — carry computed geometry automatically. The
`resolved_geometry_overrides_authored_in_snapshot` test locks this behaviour. The frame loop is:

```
mutate authored intent  →  engine.layout(&scene, viewport)  →  commit(&mut scene, output)
     →  scene.snapshot()  →  renderer.paint_scene(&snapshot, &images)  →  present  →  acknowledge
```

The `layout_demo` runs this exact loop headless (no window, no GPU) to show the geometry is fully resolved before
any renderer would see it.

---

## 10. Benchmark methodology

The benchmark is an ordinary example — `crates/dvr-layout/examples/layout_bench.rs` — using **only** the
standard library (`std::time::Instant` for timing, a counting `#[global_allocator]` for live-heap figures). No
`criterion`, no new dependencies, no hardcoded claims:

```
cargo run --release -p dvr-layout --example layout_bench
```

**Workload.** A branching flex tree (branching factor 4, alternating row/column) of ~100 / ~1 000 / ~10 000
nodes. Two timings per size, each a *median* of repeated runs:

* **cold full layout** — a brand-new engine (empty cache) lays out the whole tree and commits;
* **incremental update** — a warm engine (already laid out) after resizing **one** leaf, laid out and committed;
  reported with its cache-hit rate so the "only affected subtrees recompute" claim is checkable.

**Figures from one release run on the author's machine** (Windows, `--release`; absolute µs vary per machine,
the *ratio* is what matters — rerun the command to reproduce):

| Nodes | Cold full layout | Incremental update | Speedup | Scene heap | + engine heap |
|------:|-----------------:|-------------------:|:-------:|:----------:|:-------------:|
| 101   | 215.7 µs | 76.3 µs   | 2.8x  | 53 KiB  | 91 KiB   |
| 1 001 | 2 419.7 µs | 436.0 µs | 5.5x  | 426 KiB | 1 036 KiB |
| 10 001| 45 173.8 µs | 14 204.8 µs | 3.2x | 6 686 KiB | 11 595 KiB |

**Honest reading of the numbers.** The incremental *arrange* work after a single resize stays tiny (only the
ancestor chain re-places: `arranged` 6–9 nodes even at 10 000), which is the core incremental win. The
incremental *measure* count is higher than one would naively hope because this benchmark tree is sized almost
entirely by `100%`/`auto` dimensions — a content change at a leaf shifts the *available* space offered down the
whole relative tree, so re-measurement cascades wider. This is genuine, measured behaviour of a fully-relative
layout, not a defect; it is reported rather than hidden. A tree with pixel-sized ancestors shows a far lower
measure count. **No performance claim is made beyond what the instrumented `LayoutStats` and these timings
record.**

---

## 11. Testing

Three layers, all green:

* **`dvr-core`** (29 tests) — the data model and `validate()`: finite checks, `min > max`, percentage range,
  negative padding/gap, `Dimension`/`Edges` resolution.
* **`dvr-layout`** (35 tests) —
  * `flex` module: intrinsic sizing, grow, shrink-with-min, justify, `space_between`, stretch, margins + RTL;
  * `grid` module: equal `fr`, fixed+`fr` mix, gaps, **column span**, explicit placement, intrinsic;
  * `engine` (19 tests): absolute insets (left/top **and** right/bottom far-edge), fixed flex row, grow,
    justify-center, column stacking, padding offset, grid `fr` split, percentage resolution, `max_width` clamp,
    empty container, invisible child in flow, nested flex, **block-commits-nothing regression**, colour change
    triggers no layout, clean re-pass fully cached, resize dirties ancestor chain, viewport reason, and
    **scene-mutation-during-layout is not clobbered**.
* **`dvr-scene`** (21 tests, unchanged count) + **`dvr-render`** (37, unchanged) — the Milestone-2 suites still
  pass; the added `resolved_geometry_overrides_authored_in_snapshot` test locks the renderer bridge.

### Validation gates

```
cargo fmt --check                                   # clean
cargo test                                          # kernel only — 831/833 pass, unchanged
cargo clippy -p dvr-core -p dvr-scene -p dvr-layout -p dvr-window -p dvr-render -p first_window \
      --all-targets -- -D warnings                  # no warnings
cargo run -p dvr-layout --example layout_demo        # headless, runs
cargo run --release -p dvr-layout --example layout_bench
```

A bare `cargo test` / `cargo clippy` still checks out **only** the `uar` kernel (`Checking uar v0.1.0`), so the
existing gate is untouched.

---

## 12. Known limitations

Deliberate, documented boundaries — seams for a later milestone, not bugs:

* **Border-box sizing only.** Width/height include padding; there is no `box-sizing: content-box` toggle.
* **Single-line flex.** No `flex-wrap`; overflowing a line uses the documented single-pass shrink (may overflow
  rather than iterate to an exact fit).
* **No `margin: auto`.** Centering uses `justify`/`align`; auto margins are not honoured.
* **Grid is pragmatic, not complete.** No `minmax()`, no named lines, no `grid-auto-flow` policies; automatic
  placement is simple row-major; implicit tracks are `Auto`.
* **Intrinsic leaf sizing falls back to the authored box.** `AuthoredMeasurer` returns the node's authored size,
  so text/image auto-sizing is only as good as what was authored. The `Measurer` trait is the seam for a real
  text-measuring backend later.
* **Translation-only transform.** Rotation/skew are out of scope (inherited from Milestone 2).
* **Overflow is recorded, not clipped at the scene.** `Overflow::Hidden`/`Scroll` inform intrinsic sizing; the
  snapshot still carries the full subtree (no scissor rectangles produced by layout).
* **A relative tree re-measures broadly on a leaf change** because `100%`/`auto` sizing propagates available
  space downward — measured and reported above, not a correctness issue.
* **Layout direction `Inherit`/`Ttb`** are treated as default LTR flow; only `Rtl` changes flex ordering today.

---

## Completion criteria — status

| # | Criterion | Status |
|---|-----------|:------:|
| 1 | Layout declarations attach to semantic nodes | ✅ `Node.layout`, `create_node_with_layout` / `set_layout` |
| 2 | Absolute layout works | ✅ insets (incl. far-edge anchoring), nested, visibility-aware |
| 3 | Flex layout works | ✅ row/column, grow/shrink/basis, gap, padding, margins, align/justify, min/max, intrinsic |
| 4 | Grid layout works | ✅ fixed/`fr`/percent/auto tracks, row/col gaps, placement, spans |
| 5 | Nested layout works | ✅ `nested_flex_lays_out_within_its_own_box` |
| 6 | Computed geometry is deterministic | ✅ fixed-order `f32`, post-order `commit` |
| 7 | Incremental invalidation works | ✅ fingerprint + subtree_dirty; colour = 0 work; resize = ancestor chain |
| 8 | Layout is GPU-independent | ✅ no wgpu/winit in `dvr-layout`; headless examples |
| 9 | Scene snapshots contain resolved geometry | ✅ `snapshot()` prefers `Node::resolved` |
| 10 | Existing UAR and DVR tests remain green | ✅ kernel 831, dvr-scene 21, dvr-render 37 all pass |
