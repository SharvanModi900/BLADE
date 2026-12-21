# DVR — Milestone 4: Native Interaction Engine

Milestone 1 put pixels on a real GPU. Milestone 2 made the scene the source of truth. Milestone 3 computed
*where* every node sits. None of them yet answered the question a user asks first: **what happens when I move
the pointer over a node, click it, or press Tab?** Milestone 4 adds that — a native interaction engine that
turns raw platform input into structured results: hit testing, three-phase event propagation, pointer
lifecycle (enter/leave/down/up/**earned** click/double-click/capture), keyboard focus traversal, and the
transient interaction *states* a renderer reads to give feedback.

The engine is **GPU- and window-independent by construction**. `dvr-input` (the normalized event vocabulary)
and `dvr-interaction` (the whole engine) name no `wgpu` and no `winit`; they depend only on `dvr-core` and
`dvr-scene`, so the entire subsystem is built and tested **headless**. A small backend adapter (`dvr-window`)
translates the platform stream into the normalized vocabulary; a renderer observes the engine's state. The
pipeline is explicit and each stage is independently testable:

```
Input sources → dvr-input (normalize) → hit-test → dispatch → pointer/focus → interaction state → application
```

DVR is **not a separate project**. It lives inside the single UAR repository (`d:\UAR`) as workspace members.
The `uar` kernel stays the root package; `default-members = ["."]` guarantees a bare `cargo build/test/clippy`
at the root still targets only the kernel — the existing **831-pass / 2-ignored** gate is byte-for-byte
unchanged (re-measured this milestone). The two new crates are added to `members` and built on demand with
`cargo -p dvr-input` / `cargo -p dvr-interaction`.

```
d:\UAR\Cargo.toml
  [workspace]
  resolver = "3"
  default-members = ["."]                              # bare cargo commands = kernel only
  members = ["crates/dvr-core", "crates/dvr-scene", "crates/dvr-layout",
             "crates/dvr-input", "crates/dvr-interaction",   # ← Milestone 4
             "crates/dvr-window", "crates/dvr-render", "crates/first_window"]
```

### The governing principle

> The interaction engine computes **meaning, not pixels**. The scene owns authored structure *and* authored
> interaction metadata; the engine owns all *transient* state (hover / press / focus / selection) and never
> writes it back into authored style. Input never reaches the GPU, and the GPU never reaches input. A click is
> earned, focus is deterministic, and every stage is testable without a window.

---

## 1. Architecture

The dependency direction is strictly acyclic, and the two new crates sit exactly where the pipeline needs them
— between the platform adapter above and the geometry-producing scene below.

```
first_window (bin + scene_demo + interaction_demo)     ── composition root: window + renderer + engine
     │
     ├── dvr-window  ── winit window + the winit → dvr-input adapter  (ONLY crate that names winit)
     │      ├── dvr-input   (normalized events, produced by the adapter)
     │      └── dvr-core
     │
     ├── dvr-interaction ── the engine: hit / dispatch / pointer / focus / state  (NO wgpu, NO winit)
     │      ├── dvr-input   (consumes normalized InputEvent)
     │      ├── dvr-scene   (reads immutable SceneSnapshot geometry + authored metadata)
     │      └── dvr-core
     │
     ├── dvr-input  ── the winit-free event model both sides point at (pure data, depends only on dvr-core)
     │      └── dvr-core
     │
     ├── dvr-scene  ── extended: authored `Interaction` per node + `parent`/`interaction` in the snapshot
     │      └── dvr-core
     │
     └── dvr-render ── wgpu backend + scene→command bridge  (UNCHANGED by Milestone 4)
```

Two rules keep the layers honest:

* **Authored metadata is separate from transient state.** A node declares an
  [`Interaction`](#9-scene-integration-dvr-scene) record (hit-test policy, focusable, disabled, focus order) as
  *input*. Hover/press/focus/selection live **only** in `dvr-interaction` as an `InteractionState`
  the engine computes. Writing a transient state can never corrupt the authored record, and vice-versa — this is
  what lets a hover highlight change visuals without disturbing the geometry the layout engine reads.
* **Input never reaches the GPU; the GPU never reaches input.** `dvr-input` and `dvr-interaction` compile and
  test headless; `dvr-render` does not depend on either. The only bridge upward is the immutable
  [`SceneSnapshot`](#9-scene-integration-dvr-scene), which is already the renderer's sole view of the scene.

### Module map (responsibilities)

| Crate / module             | Responsibility |
|----------------------------|----------------|
| `dvr-input::event`         | `InputEvent` — one normalized enum every backend collapses into (pointer move/down/up/cancel/enter/leave, wheel, key down/up, text input, window focus gain/loss). Logical-px positions, monotonic `at` µs timestamps. |
| `dvr-input::key`           | `PointerButton`, `ScrollDelta` (line vs pixel), `Key` (the logical keys interaction branches on) + `is_activation` / `is_navigation`. |
| `dvr-input::modifier`      | `Modifiers` bitset (`SHIFT`/`CTRL`/`ALT`/`LOGO`) with `shift()`/`ctrl()`/… predicates. |
| `dvr-scene::node`          | **Extended:** the authored `Interaction { hit_test, focusable, disabled, focus_order }` + `HitTestPolicy` enum; carried on every `Node`. |
| `dvr-scene::snapshot`      | **Extended:** `SnapshotNode` gains `parent: Option<NodeId>` and `interaction: Interaction` — the engine's only window onto the tree. |
| `dvr-scene::tree`          | **Extended:** `set_interaction` / `set_hit_test` / `set_focusable` / `set_disabled` / `set_focus_order`; snapshot populates the new fields; `HIT` dirty flag drives invalidation. |
| `dvr-interaction::hit`     | `HitTester` / `hit_test` — pointer → topmost node + the full root→target route, honouring policy and disable, over a snapshot (no layout recompute). |
| `dvr-interaction::event`   | DOM-style three-phase `dispatch` (capture → target → bubble) + `EventControl` / `DispatchOutcome`. |
| `dvr-interaction::pointer` | `PointerTracker` — hover / press / **earned** click / double-click / capture / cancel → `PointerSignal`s. |
| `dvr-interaction::focus`   | `FocusManager` — candidate ordering, traversal, stale reconciliation, keyboard activation → `FocusSignal`s. |
| `dvr-interaction::state`   | `InteractionState` — the transient, orthogonal, multi-label flag set a renderer reads. |
| `dvr-interaction::engine`  | `InteractionEngine` — wires the above into an ordered `Vec<Action>` per event plus a `state_of` view; the top-level seam. |

---

## 2. The event model (`dvr-input`)

A raw `InputEvent` names *what the user did*, independent of any
backend. It is deliberately **winit-free**: the platform's many event shapes collapse into one enum here, so the
engine has a single, testable vocabulary.

| Variant | Payload | Notes |
|---------|---------|-------|
| `PointerMove` / `PointerEnter` | `pos`, `modifiers`, `at` | Logical px, top-left origin. |
| `PointerDown` / `PointerUp` | `button`, `pos`, `modifiers`, `at` | Button is a `PointerButton` role, not a raw keycode. |
| `PointerLeave` / `PointerCancel` | `at` (cancel: `button`) | Leave ends hover; cancel aborts a press without a click. |
| `Wheel` | `delta`, `pos`, `modifiers`, `at` | `ScrollDelta::Line` (notched) vs `Pixel` (trackpad) preserved. |
| `KeyDown` / `KeyUp` | `key`, `modifiers`, `at` | `key` is a logical `Key`; auto-repeat is filtered in the adapter. |
| `TextInput` | `ch`, `at` | The resolved printable char (IME/layout-aware), delivered apart from key identity. |
| `FocusGained` / `FocusLost` | `at` | The **window** gained/lost keyboard focus. |

**Coordinates.** Every `pos` is in **logical pixels** — the exact frame `dvr-scene` places snapshot world rects
in — so the engine compares a pointer position against resolved geometry directly, with no second scaling step.
Any physical→logical conversion happens once, in the backend adapter, *before* an event is constructed.

**Time.** Each event carries a monotonic `at` in microseconds, supplied by the adapter (a single `Instant`
origin). Deterministic ordering and double-click timing read this field rather than any wall-clock or platform
heuristic.

**Keys.** `Key` enumerates only the logical keys interaction
branches on (Tab, Enter, Space, Escape, arrows, Home/End, PageUp/Down, modifiers, and `Char(c)` /
`Other(label)`); text *entry* is `TextInput`, so no backend keycode ever leaks upward.

---

## 3. Hit testing (`dvr-interaction::hit`)

Hit testing reads the geometry Milestone 3 already resolved — each `SnapshotNode.world` is a screen-space rect
composed with every ancestor transform — so **layout is never recomputed here**. The snapshot is a deterministic
pre-order (parent before children, children in draw order) that now also carries a `parent` link, giving the two
properties this module needs:

* **Draw order = stack order.** A later snapshot position paints on top, so scanning a node's children from the
  last backwards finds the topmost hit first.
* **Termination is structural.** A parent always occupies an earlier position than its children, so any walk
  down `children` or up `parent` moves monotonically and cannot loop — no visited-set or budget is required, and
  a cycle is impossible to build in a snapshot.

`Rect::contains` is **half-open** (`x < right() && y < bottom()`), so a zero-area rect never hits and the far
edge belongs to whatever is drawn next — locking the `point_inside_and_outside_a_single_rect` test.

### The four hit-test policies

| Policy | own box is a target | descendants searched |
|--------|:------------------:|:------------------:|
| `None`              | no  | no  |
| `Bounds`            | yes | no  |
| `ChildrenOnly`      | no  | yes |
| `BoundsAndChildren` | yes | yes |

`BoundsAndChildren` is the authored default (correct for leaves and interactive groups alike). A **disabled**
node is fully inert — neither a target nor reachable through its subtree — checked before the policy match.
Invisible nodes never reach a snapshot, so they can never be hit.

`HitTester` is built once per snapshot revision and answers
`hit(point)`, `hit_route(point)` (the full root→target dispatch route), `route(node)`, and `contains(node)` (a
cheap liveness check for a captured target). `hit_test(&snapshot, point)` is the ergonomic one-shot entry.

---

## 4. Event propagation (`dvr-interaction::event`)

`dispatch` turns one input event into a stream of
*deliveries* along a node route — **capture** from the root down to the target's parent, **target** exactly once,
then **bubble** back up — handing each to a caller-supplied handler and honouring the two controls it returns:
`EventControl::stop_propagation` and `EventControl::prevent_default`.

```rust
pub fn dispatch<F>(source: InputEvent, route: &[NodeId], mut handler: F) -> DispatchOutcome
where F: FnMut(&DispatchEvent) -> EventControl;   // route is ordered root → … → target
```

* **Runs no scene mutation and holds no scene borrow.** It walks an already-computed route (from `HitTester` or
  the focused node's ancestors) and calls the handler — so application code is confined to that handler, never
  inside a low-level scene edit. This is the spec's "dispatch must not run app code inside scene mutations",
  structurally guaranteed.
* **Structured result.** `DispatchOutcome { visited: Vec<(NodeId, EventPhase)>, propagated, default_prevented }`
  records every delivery actually made and the aggregate controls, so the caller can act on the outcome without
  the engine guessing.
* `EventControl` exposes `PROPAGATE`, `STOP`, and `PREVENT_DEFAULT` constants; an empty route delivers nothing.

---

## 5. Pointer lifecycle (`dvr-interaction::pointer`)

`PointerTracker` consumes raw pointer events (resolved
against the current frame by a `HitTester`) and emits higher-level `PointerSignal`s: `Enter`, `Leave`, `Down`,
`Up`, `Click`, `DoubleClick`, `Cancel`. It owns only transient pointer state (what is hovered, what is pressed,
the last click, an active capture) and never touches the scene. Two correctness rules the spec demands are
encoded directly:

* **A click is earned, not implied.** `Click` fires only when the release resolves to the *same*, still-present,
  not-disabled node that took the press. Releasing outside the target, or over a target that has since been
  removed or disabled, produces no `Click` — "a click must not automatically occur simply because a pointer-up
  event happens." (Guarded by `release_outside_target_yields_no_click`.)
* **Double-click is deterministic.** A second qualifying click within both a time window
  (`double_click_interval_us`, default 400 ms) and a distance window (`double_click_distance`, default 6 logical
  px) — measured from the event timestamps and positions — emits `DoubleClick`; no platform heuristic is
  consulted. A completed double clears the chain, so a stream reads click, double, click, double, as in the DOM.

**Pointer capture.** `set_capture(node)` pins every pointer event to that node (and freezes hover) until it is
released — the primitive for drags that must keep receiving events off-target. A capture whose node has vanished
from the frame is dropped automatically, falling back to normal hit testing.

---

## 6. Focus management (`dvr-interaction::focus`)

`FocusManager` stores exactly one thing — the focused
`NodeId` — and derives the ordered *candidate set* on demand from a snapshot, so it always reflects the current
revision and can never outlive the nodes it names.

* **Candidates** are the snapshot's `focusable`, non-`disabled` nodes, ordered by `(focus_order, scene pre-order)`.
  Because the snapshot is a stable pre-order and the sort is stable, equal `focus_order` (default `0`) falls back
  to deterministic scene order, while negatives/positives pull a control forward (`focus_order_overrides_scene_order`).
* **Traversal.** `focus_next` / `focus_previous` (Tab / Shift+Tab) walk the candidate list and **wrap**; with no
  current focus, Tab lands on the first and Shift+Tab on the last.
* **Reconciliation.** A focused node that disappears, is disabled, or is made unfocusable is blurred on the next
  `reconcile` — a stale id can never remain focused (`removed_focused_node_blurs_on_reconcile`).
* **Keyboard activation.** Enter / Space activate the focused node through a **down/up latch**: the first
  `KeyDown` arms activation and auto-repeat downs are ignored, so holding the key fires `Activate` exactly once
  per press; a stray `KeyUp` with no armed press does nothing (`activation_latches_on_down_up_once`). Escape blurs.

---

## 7. Interaction state model (`dvr-interaction::state`)

`InteractionState` is an 8-bit flag set: `HOVERED`,
`PRESSED`, `FOCUSED`, `SELECTED`, `DISABLED` (plus `NONE`). The states are **orthogonal and composable** — a
node can be simultaneously `HOVERED | FOCUSED | DISABLED` — so they are a set union, not an enum with one active
case. They are **transient**: the engine computes them from pointer/focus/selection state plus the authored
`disabled` flag, and never writes them back into the scene's authored `VisualState`. A renderer reads them for
one-stop feedback via `state.hovered()`, `state.pressed()`, etc.

---

## 8. The top-level engine (`dvr-interaction::engine`)

`InteractionEngine` owns the transient pieces (a
`PointerTracker`, a `FocusManager`, the selection/disable caches) and, given a fresh snapshot per event, produces
an ordered `Vec<Action>` while keeping an `InteractionState` view.

```rust
pub fn process(&mut self, event: InputEvent, snapshot: &SceneSnapshot) -> Vec<Action>;
pub fn state_of(&self, node: NodeId) -> InteractionState;
pub fn focused(&self) -> Option<NodeId>;   pub fn hovered(&self) -> Option<NodeId>;
pub fn set_selected(&mut self, node: NodeId, bool);  pub fn is_selected(&self, node: NodeId) -> bool;
pub fn set_capture(&mut self, node: Option<NodeId>); pub fn capture(&self) -> Option<NodeId>;
```

`Action` is the application-facing result enum: `Pointer(PointerSignal)`, `Focus(FocusSignal)`,
`Wheel { node, delta }`, and `TextInput { node, ch }`. The engine runs **no application code and mutates no
scene**: it reads an immutable snapshot and returns data, so re-entrancy cannot arise inside `process`.

* **Click hands focus to a focusable target** (deterministic, DOM-like), and a completed click is emitted only
  when earned by the pointer tracker.
* **Scene-derived sets are rebuilt only when the snapshot `revision` changes**, so a stream of pointer-moves
  against a static frame does no O(n) rebuilds (see [Performance](#13-performance-measurements)).
* **Wheel** is aimed at the node under the pointer (the app performs the scroll); **TextInput** is delivered to
  the focused node — the text-input foundation the spec calls for (the app edits its own model).

---

## 9. Scene integration (`dvr-scene`)

Milestone 4 **extends** `dvr-scene` without rewriting it. Preserved unchanged: generational `NodeId`s, mutation
safety, hierarchy validation, `revision` numbering, the existing `DirtyFlags`, and immutable-snapshot behaviour.
Added:

* `Node.interaction: Interaction` — authored metadata (hit-test policy, focusable, disabled, focus order).
  Defaulting to an inert-but-hit-testable record leaves every existing scene behaving exactly as before.
* `SnapshotNode.parent: Option<NodeId>` and `SnapshotNode.interaction: Interaction` — the snapshot is the
  engine's *only* window onto structure and eligibility; it never touches the mutable scene.
* Setters `set_interaction` / `set_hit_test` / `set_focusable` / `set_disabled` / `set_focus_order`, each
  validate-then-commit (no-op if unchanged; bump `version` + `revision`). A metadata change marks the **`HIT`**
  dirty flag (reused from Milestone 2's vocabulary); toggling `disabled` also marks `PAINT`, because a disabled
  control reads as greyed-out. `interaction(id)` reads it back.

Guarded by `interaction_metadata_commits_and_marks_appropriately` (asserts `HIT`-only vs `HIT | PAINT`, and that
the snapshot carries the parent link + authored metadata).

---

## 10. Window adapter (`dvr-window`)

`dvr-window` is the one crate that names winit. Its `InputTranslator`
is the single place the platform `WindowEvent` stream becomes normalized `dvr-input` events, and it is what a
one-shot mapping cannot be:

* **Tracks modifier state** (winit announces keyboard-modifier changes only via a dedicated
  `ModifiersChanged` event) and stamps the current mask onto every produced event.
* **Carries the last cursor position**, so press/release/wheel — which winit delivers without a position — get the
  logical-px point the engine hit-tests against.
* **Filters auto-repeat** for text while still forwarding the logical key transition; maps `Key`,
  `NamedKey`, `MouseButton`, and `MouseScrollDelta` into the `dvr-input` identities; and turns
  `CursorEntered` / `CursorLeft` / `Focused(bool)` into pointer-enter/leave and window-focus events.
* **Physical vs logical:** winit reports the cursor in logical px, the same frame the snapshot uses, so
  conversion is a plain `f64 → f32` cast with **no DPI rescaling here** — the window layer already works logically
  and the renderer maps logical→physical separately. No double scaling (confirmed by `interaction_demo`, whose
  820×420 logical window reports a 1025×525 physical surface at 1.25×).

**Backward compatibility is preserved.** The legacy `InputEvent` / `WindowDelegate::on_input` (cursor, mouse
buttons, wheel) used by `first_window` and `scene_demo` are untouched. The normalized path is purely **additive**:
a new `WindowDelegate::on_normalized` callback that **defaults to a no-op**, delivered alongside `on_input` for
the same window event. Pointer-only apps are unaffected.

---

## 11. Renderer integration

**No `dvr-render` pipeline is touched and no interaction style lives in the renderer** — the spec's requirement
that button/hover/focus styles not be hardcoded into the GPU layer is honoured by keeping the bridge at the
**application** level. The `interaction_demo` example owns the whole feedback loop:

```
on_normalized(ev)  →  queue the event
on_draw:
    snapshot (structure)  →  engine.process(event, &snapshot)  →  Vec<Action>   (interpret)
    handle(actions)                                                        (app reacts, outside the engine)
    for each authored control: state = engine.state_of(id)
                             if state != last { scene.update_appearance(id, style_for(state, base)) }
    snapshot (final)  →  renderer.paint_scene(&snapshot, &images)  →  present  →  acknowledge
```

`style_for(state, base)` folds an authored base colour with the transient state (disabled → grey, pressed →
darken, hovered → lighten, selected → amber, focused → blue tint) and is written back through the existing
`Scene::update_appearance` mutation **only when the state actually changed**, so idle frames mark nothing dirty
and authored base colours are never clobbered. The existing rectangle / rounded-rectangle / text / image
pipelines then carry the result to screen unchanged.

Run it (it opens a real window and drives colour off the live engine):

```
cargo run -p first_window --example interaction_demo
```

Hovering lightens, holding darkens, clicking selects (amber) and increments a counter, Tab / Shift+Tab move
focus (blue tint), Enter / Space activate, Esc blurs, and the fourth control is authored disabled — inert to
pointer and focus, greyed independently. On the author's machine it reported *"first interaction-driven frame
presented (revision 13)"*.

---

## 12. Public API at a glance

```rust
use dvr_core::Vec2;
use dvr_input::{InputEvent, PointerButton, Modifiers};
use dvr_interaction::{InteractionEngine, Action, HitTester, dispatch, EventControl, EventPhase};
use dvr_scene::{Scene, SceneSnapshot};

// 1. Hit test a snapshot (no layout recompute).
let snapshot: SceneSnapshot = scene.snapshot();
let tester = HitTester::new(&snapshot);
let route  = tester.hit_route(Vec2::new(15.0, 15.0));            // Option<Vec<NodeId>>, root → target

// 2. Three-phase dispatch along a route — app code lives only in the handler.
if let Some(route) = route {
    let outcome = dispatch(click_event, &route, |ev| {
        // `ev.phase` tells you capture vs target vs bubble; `ev.current_target` is this leg.
        EventControl::PROPAGATE
    });
    let _ = outcome.propagated && outcome.visited.iter().any(|(_, p)| *p == EventPhase::Target);
}

// 3. The engine end-to-end: interpret input, read state, drive the renderer.
let mut engine = InteractionEngine::new();
let actions = engine.process(InputEvent::PointerDown {
    button: PointerButton::Primary, pos: Vec2::new(15.0, 15.0), modifiers: Modifiers::NONE, at: 10,
}, &snapshot);
for a in actions {
    if let Action::Pointer(_) = a { /* react to click / enter / … */ }
}
let state = engine.state_of(button);          // HOVERED | PRESSED | FOCUSED | SELECTED | DISABLED
```

---

## 13. Performance measurements

The benchmark is an ordinary dependency-free example — `crates/dvr-interaction/examples/interaction_bench.rs` —
using only `std::time::Instant` and a counting `#[global_allocator]`. No `criterion`, no new dependencies:

```
cargo run --release -p dvr-interaction --example interaction_bench
```

**Workload.** A flat frame of N authored hit-testable, focusable rectangles under a full-size root (sibling
leaves — the structure that yields the longest topmost chain). A **miss point** is used for hit tests so each
query pays the worst-case topmost scan; every figure is a **median** of repeated runs. "Cached" reuses one
`HitTester` across queries; "rebuild" reconstructs it per query (the pointer-move-against-a-changing-frame
worst case). Figures below are one `--release` run on the author's machine (Windows; absolute µs vary per
machine — rerun to reproduce):

| Nodes | Hit (cached) | Hit (rebuild) | Reuse ratio | Dispatch (3-phase) | Focus candidates | Heap: scene / +snapshot |
|------:|-------------:|--------------:|:-----------:|-------------------:|-----------------:|:-----------------------:|
| 101    | 0.5 µs   | 1.6 µs     | 3.2× | 0.1 µs | 0.8 µs   | 54 / 68 KiB    |
| 1 001  | 4.5 µs   | 10.9 µs    | 2.4× | 0.1 µs | 4.2 µs   | 434 / 575 KiB  |
| 10 001 | 52.7 µs  | 321.8 µs   | 6.1× | 0.1 µs | 258.8 µs | 6 864 / 8 270 KiB |

**Honest reading of the numbers.** Hit testing and focus-candidate collection scale **linearly** with node count
(as expected: a worst-case scan of the frame). The **cached** reuse ratio (2.4–6.1×) is the headline: a pointer
stream against a static frame amortises the O(n) adjacency build once and then answers each move in O(depth).
**Dispatch is O(route length, not frame size** — flat ~0.1 µs regardless of N — because it walks only the
root→target chain, never the whole snapshot. The engine's `revision`-gated rebuild means ordinary pointer-move
traffic triggers **zero** scene-derived rebuilds until the frame actually changes. Heap grows linearly, and the
snapshot costs ~15–20% over the live scene (the transient `parent`/`interaction` copy plus child adjacency).
**No performance claim is made beyond what these instrumented timings record.**

---

## 14. Testing

Four layers, all green (counts re-measured this milestone):

* **`dvr-input` — 7 tests.** Event accessors (`position`/`modifiers`/`timestamp`), modifier-mask algebra, and
  the `Key` classification (`is_activation` / `is_navigation`).
* **`dvr-interaction` — 38 tests.**
  * `hit` (8): empty, inside/outside (half-open edge), topmost sibling, child-over-parent, all four policies,
    disabled-inert, root→target route, stale-id-not-in-snapshot.
  * `event` (6): capture→target→bubble ordering, stop-propagation short-circuit, prevent-default aggregation,
    empty route, single-node route.
  * `pointer` (6): hover enter/leave, **click needs same-target down+up**, release-outside yields no click,
    double-click within window, capture pins target & freezes hover, cancel clears press.
  * `focus` (8): scene-order candidates, next wraps + emits transitions, Shift+Tab backwards, focus_order override,
    disabled/unfocusable skipped & blurred, removed-focused blurs on reconcile, non-candidate ignored,
    activation latches once.
  * `state` (3) + `engine` (7): click focuses a focusable button + marks state, hover updates state, disabled not
    hit + surfaces DISABLED, wheel/text route, Tab navigation, window-focus blur, independent selection flag.
* **`dvr-scene` — 39 tests.** The Milestone-2/3 suites **plus** the new interaction-metadata coverage added here
  (`interaction_defaults_are_hit_testable_but_unfocusable`,
  `interaction_metadata_commits_and_marks_appropriately`).
* **`dvr-window` — 12 tests.** The legacy input/window tests **plus** 5 adapter-mapping tests (buttons, keys,
  wheel, modifiers, printable-char rejection).
* **`dvr-core` (29) and `dvr-render` (21)** — untouched by Milestone 4, still green.

### Validation gates

```
cargo fmt --all --check                                        # clean (verified exit 0)
cargo test                                                     # kernel only — 831 pass / 2 ignored, unchanged
cargo test -p dvr-input -p dvr-interaction -p dvr-scene -p dvr-window   # 7 / 38 / 39 / 12 pass
cargo clippy --all-targets -p dvr-input -p dvr-interaction -p dvr-scene \
      -p dvr-window -p first_window -- -D warnings             # no warnings (verified exit 0)
cargo run -p first_window --example interaction_demo           # opens a window, presents a real frame
cargo run --release -p dvr-interaction --example interaction_bench
```

A bare `cargo test` / `cargo clippy` still checks out **only** the `uar` kernel, so the existing gate is untouched.

---

## 15. Documented deviations from the spec sketch

The spec permits fewer crates "if cleaner" provided deviations are documented:

* **Two crates, not three.** `dvr-focus` was folded into `dvr-interaction::focus`. Focus is inseparable from hit
  testing and dispatch (it reads the same snapshot, gates the same events) and too small to justify its own
  dependency edge; a module keeps the seam without the ceremony.
* **The engine returns `Action`s; three-phase `dispatch` is a separate primitive.** `InteractionEngine::process`
  surfaces ordered, high-level `Action`s (the shape most apps want). The capture/target/bubble `dispatch` is
  implemented and tested as the propagation primitive for handlers that need ancestor routing — an app (or a
  later engine mode) calls it with a `HitTester` route. Both are first-class, headless, and covered by tests.
* **Hit testing keys on authored visibility, not opacity.** Only invisible subtrees are excluded. A node at
  `opacity = 0` is still hit-testable, because the snapshot carries no clip/compositing semantics yet — and the
  spec says *do not silently approximate unsupported behaviour*, so no opacity-based hit filtering is invented.

---

## 16. Known limitations

Deliberate, documented boundaries — seams for a later milestone, not bugs:

* **Single logical pointer.** One hover/press/capture set. Multi-touch / per-pointer streams are out of scope.
* **No scrolling yet.** The engine aims a `Wheel` action at the node under the pointer, but there is no scroll
  offset in the snapshot (no clip / scroll containers produced by layout — inherited from Milestone 3), so the
  app performs any scroll itself.
* **Text input is a foundation, not an editor.** `TextInput` is routed to the focused node; there is no caret,
  selection, or IME composition — and the adapter delivers text only via winit's resolved character, not a full
  IME session.
* **No focus-follows-visual-tree beyond snapshot pre-order.** Traversal order is `(focus_order, snapshot
  pre-order)`; there is no notion of DOM tab-index gaps or a focus ring drawn by the engine.
* **Double-click relies on the down/up latch.** Because `dvr-input::KeyDown` carries no `repeat` flag (repeat is
  filtered in the adapter), activation and click chains use the tracker's own timestamps rather than a platform
  double-click setting; the windows are configurable via `PointerConfig` but not read from the OS.
* **Disabled ≠ hidden.** A disabled node is inert and surfaced through `InteractionState::DISABLED`, but the
  engine does not grey it out itself — the application's style bridge decides how disabled reads visually.

---

## 17. Future improvements

* **Scroll containers & clipping** landing with a layout/Milestone follow-up, giving `Wheel` a target with an
  offset and letting hit testing respect clip rects.
* **Multi-pointer / touch** by keying the transient state on a pointer id (the tracker is already a per-pointer
  object — generalize to a map).
* **Text editing primitives** (caret, selection, a real IME path) built on the `TextInput` seam already delivered.
* **Engine-driven dispatch:** an optional mode that runs `dispatch` automatically along the hit route and folds
  handler `prevent_default` into focus-stealing suppression during clicks.
* **OS-sourced double-click / caret metrics** surfaced through the window adapter into `PointerConfig`.
* **Clip- and transform-aware hit testing** once the snapshot carries accumulated scale/rotation (currently
  translation-only, inherited from Milestone 2).

---

## Completion criteria — status

| # | Criterion | Status |
|---|-----------|:------:|
| 1 | Mouse/keyboard/pointer events handled | ✅ `dvr-input::InputEvent` (pointer, keys, wheel, text, focus) + adapter |
| 2 | Hit testing over computed geometry | ✅ `HitTester` / `hit_test`, 4 policies, disabled-inert, no layout recompute |
| 3 | Event propagation (capture/target/bubble) | ✅ `dispatch` + `EventControl` / `DispatchOutcome`, no scene borrow |
| 4 | Pointer lifecycle incl. capture | ✅ enter/leave/down/up/**earned** click/double/capture/cancel |
| 5 | Click is earned, not implied by pointer-up | ✅ same-target-down-and-up rule, tested |
| 6 | Focus management + Tab traversal + keyboard activation | ✅ `FocusManager`, ordered candidates, wrap, down/up latch, stale blur |
| 7 | Interaction states (hover/pressed/focused/disabled/selected) | ✅ `InteractionState` composable set; `state_of` |
| 8 | Transient state kept separate from authored style | ✅ authored `Interaction` in scene; state only in `dvr-interaction` |
| 9 | Text-input foundations | ✅ `TextInput` → focused node (`Action::TextInput`) |
| 10 | Window adapter translates winit → dvr-input | ✅ modifiers/keyboard/focus/leave; logical px, no double scaling |
| 11 | Renderer integration without hardcoding styles | ✅ app-level `style_for` bridge in `interaction_demo`; GPU layer untouched |
| 12 | Engine runs no app code inside scene mutations | ✅ `process` returns data; handler is caller-supplied |
| 13 | Core is GPU-/window-independent (no winit/wgpu) | ✅ `dvr-input` + `dvr-interaction` compile & test headless |
| 14 | Determinism (fixed order, timestamps) | ✅ snapshot pre-order + stable sort + µs `at` |
| 15 | Benchmarks at 100/1k/10k (full vs cached) | ✅ released, measured (linear hit, O(route) dispatch) |
| 16 | Backward compatibility preserved | ✅ kernel 831 unchanged; legacy `on_input` intact; dvr-core/render green |
| 17 | Validation gates pass | ✅ fmt clean, tests pass, clippy `-D` clean on all touched crates |
