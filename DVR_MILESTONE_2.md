# DVR — Milestone 2: Semantic Scene Engine

Milestone 1 proved DVR can put pixels on a real GPU. It did so by handing the renderer an **immediate**
display list every frame — the application itself decided what to draw, frame by frame. Milestone 2 moves
that responsibility into a **persistent, structured representation** of the application's visual objects: a
scene graph that is the *source of truth* for what exists, while GPU draw commands become a *derived output*
of projecting that scene through an immutable snapshot.

The scene engine is **GPU-independent by construction**: `dvr-scene` depends only on `dvr-core`'s plain
geometry and names no wgpu, winit or windowing type anywhere. It can be built, mutated, snapshotted and
tested headless. `dvr-render` grows one downstream consumer of its snapshots; Milestone 1's pipelines and
shaders are reused untouched.

DVR is **not a separate project**. It lives inside the single UAR repository (`d:\UAR`) as workspace members.
The `uar` kernel stays the root package; `default-members = ["."]` guarantees a bare `cargo build/test/
clippy/doc` at the root still targets only the kernel, so the existing **831-test** gate is byte-for-byte
unchanged. The new `dvr-scene` crate is added to `members` and built on demand with `cargo -p dvr-scene`.

```
d:\UAR\Cargo.toml
  [workspace]
  resolver = "3"
  default-members = ["."]                              # bare cargo commands = kernel only
  members = ["crates/dvr-core", "crates/dvr-scene", "crates/dvr-window",
             "crates/dvr-render", "crates/first_window"]
```

---

## 1. Scene architecture

The layers change independently, so each is replaceable and independently testable. The new edge is strictly
one-directional — the renderer reads the scene, the scene never reads the renderer.

```
first_window (bin + scene_demo example)  ── composition root: window + renderer + scene
     │
     ├── dvr-scene ── the semantic source of truth (NO wgpu, NO winit)
     │      │            depends on dvr-core only
     │      └── dvr-core
     │
     └── dvr-render ── wgpu backend + the scene→command bridge (NO winit)
              │           depends on wgpu + dvr-core + dvr-scene
              ├── dvr-scene      (consumes read-only SceneSnapshot)
              └── dvr-core
```

A frame now flows **scene → snapshot → commands → GPU**:

1. The application mutates the `Scene` through its validated engine (add / move / resize / re-parent / edit).
2. `Scene::snapshot()` projects an immutable, deterministically ordered `SceneSnapshot` at one `revision`.
3. `dvr-render` turns the snapshot into `SceneCommand`s and records them into the Milestone-1 display list
   (`Renderer::paint_scene`).
4. `Scene::acknowledge(&snapshot)` clears dirty state only for what actually rendered, so edits made while a
   frame was in flight survive.

### Module map (`crates/dvr-scene/src`)

| Module      | Responsibility |
|-------------|----------------|
| `id`        | `NodeId` — stable generational `(slot, generation)` identity. |
| `node`      | `Node` record: `NodeKind` (content) + `VisualState` (placement) + version + edges + dirty flags. |
| `tree`      | `Scene` — the arena, the hierarchy, the mutation engine, change tracking, snapshot projection. |
| `dirty`     | `DirtyFlags` — the five-category hand-rolled bitset. |
| `snapshot`  | `SceneSnapshot` / `SnapshotNode` / `Paint` — the GPU-free render view. |
| `error`     | `SceneError` — structural/identity refusals (distinct from `dvr_core::Error`). |

---

## 2. Node identity model

A `NodeId` is a `(index: u32, generation: u32)` pair — **never a raw pointer**. Identity is by value and is
`Copy`, `Hash`, `Ord`.

- **Slot reuse is safe.** When a node is removed its slot's generation is bumped and the index returns to a
  free list. A new node may reuse the same `index`, but the fresh generation makes the new `NodeId` compare
  *unequal* to every handle to the old occupant.
- **Stale-reference detection is a generation check.** `Scene::is_live(id)` / `Scene::get(id)` verify the slot
  is in range, occupied, and still at the id's generation; a dangling id resolves to `SceneError::Stale`
  rather than silently addressing a different node.
- **Duplicate identity is structurally impossible.** A slot holds at most one live node, and that node's
  `(slot, generation)` is unique for as long as it lives — so two live nodes can never share an id, with no
  registry lookup needed.

```rust
// slot_reuse_bumps_generation_so_old_ids_are_stale
s.remove_node(a);                 // a's slot frees; generation 0 -> 1
let b = s.add(Rectangle { .. });  // may reuse a's index at generation 1
assert_eq!(a.index(), b.index());
assert_ne!(a, b);                 // different generation => different identity
assert!(!s.is_live(a));           // the old handle is now stale
```

---

## 3. Memory / storage design

The scene is a **flat arena** (`Vec<Slot>`) plus a free list (`Vec<u32>`), chosen over `Box`/`Rc`/typed-tree
designs for three reasons:

1. **Contiguity** — nodes are laid out in a `Vec`, so snapshot traversal and scans are cache-friendly and
   allocation-free.
2. **Single ownership** — the `Scene` owns every node; there are no reference cycles, no `Rc`/`RefCell`
   aliasing, and dropping the scene drops everything. Parent/child edges are stored as `NodeId`s *inside* each
   node, so one arena cell holds a node's whole record.
3. **Generational handles** — the arena naturally provides the slot/generation split that makes `NodeId`
   safe across reuse (§2).

`Slot { generation: u32, node: Option<Node> }`; an occupied slot is live, an empty one is a vacancy awaiting
reuse. The **root** is always node `(0, 0)`: a `Container` that can never be removed or re-parented.

Node kinds are a closed `enum`, not a widget trait hierarchy — deliberately avoiding unnecessary widget
abstraction. Each kind carries only the content the renderer needs:

| `NodeKind` | Content |
|------------|---------|
| `Container` | none — grouping/coordinate space only, not paintable |
| `Rectangle` | `color` |
| `RoundedRectangle` | `color`, per-corner `Corners` |
| `Image` | `ResourceId` (a scene-side u64 handle, **not** a GPU texture) |
| `Text` | `FontId`, string, point `size`, `color` |
| `Button` | label, font, size, bg/fg colours, corners (an affordance to draw — no behaviour yet) |

---

## 4. Mutation lifecycle

Every operation is **validate-then-commit**: it either fully applies — bumping the target's `version`, the
scene `revision`, and the relevant `DirtyFlags` — or returns a `SceneError` having changed **nothing**. This
makes the scene trivially correct under partial failure and keeps version/revision monotonic.

```
create_node(parent, kind, state)   parent live? state+kind valid?  -> alloc slot, attach, mark(dirty), rev++
remove_node(id)                    id != root, live?              -> detach from parent, free subtree, rev++
set_parent(id, new_parent, index)  no cycle / self / stale / root -> detach+insert, mark subtree, bump, rev++
reorder(id, index)                 id has a parent                -> re-insert within parent, mark, bump, rev++
update_position/size/transform/... validate candidate on a COPY   -> commit, bump, mark, rev++
update_appearance/text/image       kind matches?                  -> edit content, mark(PAINT/RESOURCE), rev++
```

Guarantees the engine enforces:

- **Re-parenting the root** and **removing the root** are refused (`CannotRemoveRoot`).
- **Cycles** are refused: walking `new_parent`'s ancestors, hitting `id` means the move would make a node its
  own ancestor (`Cycle`). Self-parenting is the same guard.
- **Stale ids** never deref: every entry point checks liveness first (`Stale` / `InvalidParent`).
- **Wrong-kind edits** are refused (`WrongKind`) — `update_text` on a rectangle, `update_image` on text, etc.
- **`VisualState::validate` / `NodeKind::validate`** reject non-finite geometry/opacity, opacity outside
  `0..=1`, non-positive transform scale, and non-positive text/button font size — before any commit.

Geometry edits (position, size, transform) and visibility cascade to the affected node's **subtree**, because
descendants' world placement and paint depend on their ancestors.

---

## 5. Dirty-state mechanism

Five independent categories, matching the passes a runtime actually has, packed in one byte:

`LAYOUT · PAINT · RESOURCE · HIT · HIERARCHY`.

- **Local, not global.** A mutation sets flags on the target node only (plus the subtree for geometry), never
  the whole scene. `dirty_tracking_is_local_not_global` asserts a sibling of a moved node stays clean.
- **Proportional retrieval.** `Scene` keeps a `HashSet<u32>` of indices with outstanding flags, so
  `changed_nodes()` returns just what changed (sorted by slot for determinism), not an O(all nodes) scan.
- **Revision numbers.** `Scene::revision()` advances on every accepted mutation; a snapshot records the
  revision it was taken at.

**Acknowledge without losing updates.** `Scene::acknowledge(&snapshot)` clears dirty flags only for nodes
whose live `version` still equals the `version` captured in the snapshot. A node edited *after* the snapshot
(as if during rendering) has advanced its version, so its flags survive and it reappears in `changed_nodes()`
next frame. This is the snapshot-based mechanism the brief asks for — no lost invalidation, no whole-tree
rescan.

---

## 6. Snapshot design

`Scene::snapshot()` returns an owned, immutable `SceneSnapshot` that borrows nothing from the scene:

- **Consistent revision** — every node reflects one `revision`, never a torn mix of before/after edits.
- **Deterministic traversal** — depth-first, pre-order, children in insertion order (painter's algorithm).
- **Resolved world rects** — ancestor translations and transform offsets are folded in; each `SnapshotNode`
  carries a final screen-space `Rect`.
- **Inherited opacity baked in** — effective opacity is multiplied down the tree and folded into every
  `Paint` colour's alpha, so the renderer needs no further scene maths.
- **Invisible subtrees skipped** — a hidden node and everything under it contribute nothing to the frame.
- **No wgpu dependency** — the snapshot names only `dvr-core` geometry/colour and scene ids; it is a plain
  value safe to hand across the module boundary and to keep while the live scene keeps mutating.

`Paint` mirrors the scene's semantics one-to-one (`None` / `Solid` / `Rounded` / `Image` / `Text` / `Button`);
a `Button` is left un-decomposed in the snapshot so scene semantics and snapshot semantics stay identical —
the *renderer* decides how to draw the affordance.

---

## 7. Renderer integration

Milestone 1 is **not rewritten**. `dvr-render` gains one module, `scene.rs`, providing a two-step, one-way
bridge that reuses the existing rect / rrect / image / text pipelines and WGSL shaders exactly as they are.

```rust
pub enum SceneCommand { Rect{..} | RRect{..} | Image{..} | Text{..} }

// GPU-free projection — assertable in a headless test (no window, no adapter)
pub fn snapshot_commands(&SceneSnapshot) -> Vec<SceneCommand>

// GPU-side recording onto the existing display list
impl Renderer {
    pub fn paint_scene(&mut self, snapshot: &SceneSnapshot, images: &HashMap<ResourceId, ImageHandle>);
}
```

- **Why an intermediate command list?** It keeps the conversion **headless-testable**: `snapshot_commands`
  names no wgpu type, so the mapping is covered by unit tests that run without a GPU. `paint_scene` is the
  thin consumer that appends each command to the frame via the Milestone-1 `rect`/`rrect`/`image`/`text`
  methods.
- **Resource indirection.** The scene's `ResourceId` (u64) is mapped to the renderer's `ImageHandle` through
  the caller-supplied `HashMap`; an un-uploaded resource is skipped, so a scene can reference an image the
  GPU has not received yet without crashing the frame.
- **Composable.** `paint_scene` only *appends* — the caller still owns `clear_frame`/`present` — so scene
  content mixes with any hand-recorded drawing.

The `scene_demo` example (`cargo run -p first_window --example scene_demo`) exercises the full loop on real
hardware: it authors a panel + title + image + button + animated rectangle as scene nodes, mutates the scene
each frame (moving the rectangle, breathing the panel opacity, pushing the click count into the button's
label through the mutation engine), snapshots it, paints it, and acknowledges.

---

## 8. Testing

`cargo test -p dvr-scene` — **34 passed** (`node`/`id`/`dirty`/`error`/`snapshot` unit tests + the `tree`
mutation/hierarchy/dirty/snapshot suite):

- node creation and retrieval; create rejects stale parents and invalid state/kind
- removal makes ids stale; root cannot be removed; subtree removal frees every descendant
- **generational reuse** bumps the generation so old handles go stale; **stale-reference rejection**
- parent/child edges; **cycle prevention** (self + descendant re-parent); re-parenting moves edges; reorder
  does not duplicate a child reference
- mutations bump `version`/`revision` **only on success** (a failed validate changes nothing)
- **dirty tracking is local**, and a geometry change dirties only the subtree
- snapshot resolves world rects + folds inherited opacity, skips invisible subtrees, is an **independent
  owned copy** (mutating the live scene afterwards leaves the snapshot unchanged)
- **acknowledge** clears what rendered but keeps edits made during rendering
- wrong-kind updates refused; buttons carry both fill and label updates

`cargo test -p dvr-render` — **21 passed**, including the **5 new headless renderer-integration tests** in
`scene.rs`: containers emit no command (children still do), each shape maps onto its pipeline, a button
expands to fill + centred label, invisible subtrees emit nothing, and command order follows draw order.

Invalid-operation and edge cases are covered directly: stale ids, cycles, root operations, non-finite
geometry, opacity out of range, zero font size, wrong-kind edits.

### Validation results (Windows, `d:\UAR`)

| Check | Result |
|-------|--------|
| `cargo test` (kernel, root, `default-members`) | **831 passed / 0 failed / 2 ignored** — baseline intact |
| `cargo test -p dvr-scene` | 34 passed / 0 failed |
| `cargo test -p dvr-render` | 21 passed / 0 failed (16 Milestone-1 + 5 scene bridge) |
| `cargo fmt` (dvr-scene / dvr-render / first_window) | clean |
| `cargo clippy --examples --all-targets -- -D warnings` | **0 warnings** |
| `cargo build -p first_window --example scene_demo` | success |
| `cargo build -p first_window` (Milestone-1 bin) | success — unaffected |

---

## 9. Known limitations (by design for Milestone 2)

- **No layout engine.** Position and size are authored, not solved; there is no flex/box/grid pass. The
  transform composes **translation** down the tree but not accumulated scale/rotation — world-rect maths stay
  simple until a real transform stack lands.
- **No interaction/input engine.** A `Button` is a drawable affordance with a label; hit-testing and event
  routing are later milestones. (The `Scene` already tracks a `HIT` dirty flag as the seam.)
- **Button label centring is approximate** — Milestone 2 has no text-measurement pass, so the label is nudged
  toward centre from an estimated advance width. A measuring seam will replace it.
- **Text and images inherit Milestone-1 limits** — horizontal runs only (no shaping/kerning/bidi); images are
  opaque/alpha PNG/JPEG with no mipmaps or atlas packing.
- **Clip / mask / scroll not modelled yet.** `SnapshotNode.depth` anticipates clip-layer grouping.
- **GPU correctness of the scene path is validated by the live `scene_demo` run**; the scene engine itself and
  the snapshot→command projection are fully headless-tested.

---

## 10. Repository layout

```
Cargo.toml                         # uar kernel (root pkg, unchanged) + [workspace] wrapper
crates/
  dvr-core/                        # dependency-free vocabulary
  dvr-scene/                       # Milestone-2 semantic scene (no wgpu, no winit)
    src/{id,node,tree,dirty,snapshot,error,lib}.rs
  dvr-window/                      # winit → DVR events (no GPU)
  dvr-render/                      # wgpu backend + scene bridge (no winit)
    src/{instance,pack,text,renderer,scene,lib}.rs
    shaders/{rect,rrect,image,text}.wgsl
  first_window/                    # Milestone-1 demo + Milestone-2 scene_demo example
    src/main.rs
    examples/scene_demo.rs
```

## 11. Next milestones

The seams are placed for what comes next: a layout pass feeding authored geometry; a transform stack with
accumulated scale/rotation; hit-testing and input routed through the `HIT` flag into the scene; DVR-IR
feeding the scene graph; clip/mask/scroll layers; a text-measurement seam for exact button/label layout; and
wiring the first real DVR scene into the UAR application shell — all without disturbing the kernel.
