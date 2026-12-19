# DVR Stage 0 — Repository and Architecture Inspection

Requirement document: *Master Architecture Prompt: UAR + DVR Integration* (§9 Stage 0, §13).
This document changes no code. It states what exists, where each DVR responsibility would land,
what collides, and the smallest safe first step. Every claim carries a file reference that was read
for this report.

Verified baseline at the time of writing:

| Fact | Value | Evidence |
| --- | --- | --- |
| Rust files under `src/` | 98 files, 2.20 MB | `Get-ChildItem src -Recurse -Filter *.rs` |
| Modules | `cli compiler definition dependency diagnostic execution experience identity lifecycle memory transaction value` | `src/`, `src/lib.rs:217-228` |
| Dependencies | **2** — `serde`, `serde_json` | `Cargo.toml:13-15` |
| `unsafe` blocks in the kernel | **0** — the only occurrence of the word is a comment | `src/lifecycle/migrate.rs:504` |
| Tests | 724 passing (463 unit + 261 integration), 11 files in `tests/` | last gate run |
| Stored value cap | 1 MiB per field | `src/memory/codec.rs:56` (`MAX_BLOB`) |
| Journal frame cap | 4 MiB | `src/memory/journal.rs` (`MAX_FRAME`) |
| Element kinds a view may declare | `heading`, `field`, `table`, `button`, `status` | `src/definition/ir.rs:395-401` |

## 1. What UAR is today, in the terms §2 uses

The §2 pipeline already exists, end to end, and is tested:

```
UAR APPLICATION DEFINITION    examples/*.uar  (JSON, format "uar/1")
UAR SEMANTIC REPRESENTATION   src/definition/ir.rs  (ApplicationIr, 85 symbols for shop)
UAR EXECUTION ENGINE          src/execution/  (interpreter over the image)
UAR AUTHORITATIVE STATE       src/memory/  (Object, Relationship, Transaction regions)
DVR VISUAL PROJECTION   ----> src/experience/  (tree.rs, layout.rs, paint.rs)  ← the seam
GPU RENDERER            ✗ absent
NATIVE SCREEN PIXELS    ✗ absent
```

The reverse path also exists: a button press resolves to a declared operation
(`ui --press post → ledger.op.post_entry`), goes through `CAP.CHECK`, the transaction, and the
commit receipt. **Everything to the left of "DVR VISUAL PROJECTION" is built. Everything to the
right of it is not.** That is the true size of this request: not "extend UAR a little", but
"build a second, GPU-native half".

## 2. Requirement-to-code mapping

| § | Requirement | Where it lands | Status |
| --- | --- | --- | --- |
| 4.A | `VisualState`, `Screen{width,height,scale}` | new `crates/uar-dvr/src/state.rs` | ❌ nothing today; terminal width lives in `experience::layout::Ask.width` |
| 4.A | `VisualNodes` (Container/Image/Text/Button/**Input**) | `experience::tree::Node` is the analogue | ⚠️ flat, no nesting, no Image, no Input (`tree.rs:24-35`) |
| 4.A | stable `NodeId`, not raw pointers | **already solved**: `Site{element: SymbolId, row: Option<ObjId>}` | ✅ `tree.rs:56-61` |
| 4.A | incrementally updateable, persistent | conflicts with `Region::Experience = Rebuilt` | ⚠️ see C3 |
| 4.B | layout engine: absolute/flex/grid/constraint | `src/experience/layout.rs` (42 KB) does *textual* layout only | ❌ no geometry, no constraint solver — see C2 |
| 4.C | visual compilation (rect, rrect, image, text, border, shadow, clip, transform, layers) | new module | ❌ absent |
| 4.D | GPU via wgpu/WGSL/DX12/Vulkan/Metal | new module | ❌ absent; blocked on C1 |
| 4.E | resources: images, textures, fonts, glyph atlases, buffers, device-loss recovery | new module | ❌ absent; no asset concept at all — see C5 |
| 4.F | interaction: pointer, hover, pressed, keyboard, focus, hit test, z-order, clipping | `--select`, `--press` are the current one-shot equivalents | ⚠️ decisions exist as CLI flags, not as an event pump — see C4 |
| 5 | UAR→DVR contract: identity, instance, view definition, bindings, authorized actions, state version, change notifications, results | `ApplicationIr`, `ObjId`, `Tree`/`Node`, `Frame`, `Store::version()`, `Outcome{rendered: Vec<Repaint>}`, the commit receipt | ⚠️ **all the data is there**; there is no typed interface, only the CLI formatting it |
| 5 | DVR→UAR: visual lifecycle, interaction, selection, action id, input values | `cli/ui.rs` argument parsing (`--view`, `--select`, `--press`, `--arg`, `--as`) | ⚠️ same: shapes exist as parsed CLI input |
| 5 | no internal HTTP/REST, no needless serialization | satisfied: 0 uses of `std::net`, single process | ✅ |
| 6 | one authoritative state; DVR projection is derived | `memory::region::authority()` — `Experience` is *Derived*, `Rebuilt` | ✅ exactly matches the requirement |
| 6 | refused transaction must not show uncommitted result | `run.rs` refuses before the log is written; the UI repaints from committed state | ✅ tested (both refusals you ran left the store byte-identical) |
| 7 | incremental rendering, dirty flags/regions | `dependency` gives per-answer `Repaint`; `Frame{shown,total}` | ⚠️ row-level invalidation exists; pixel-region invalidation does not |
| 12 | shop proof with **product images** | needs an image element kind + an asset reference | ❌ see C5 |
| 8 | `crates/` workspace | single crate, no `[workspace]` | ⚠️ see C1 |

## 3. Architectural conflicts

Ranked by how much they block. Each needs a decision before code.

### C1 — "two dependencies only" is an architectural rule, and wgpu breaks it

`Cargo.toml:10-12` states the rule in prose, not accident:

> *"Deliberately two dependencies only. The runtime must not become a framework host: every
> subsystem … is implemented in-crate so that its semantics stay under our control."*

§10 of the DVR prompt repeats a version of it ("No unnecessary frameworks or dependencies").
`wgpu` alone resolves to roughly 40-60 crates (wgpu-core, hal, naga, gpu-alloc, profiling, …),
plus a windowing crate and a font rasterizer. This cannot be done quietly, and I will not do it
inside the kernel crate.

**Recommendation.** A Cargo workspace: keep the root `uar` crate exactly as it is (2 deps, no
source churn — every `uar::…` path in `tests/` keeps working), add `crates/uar-dvr` which owns the
GPU dependencies. The kernel then never learns that a GPU exists; `uar-dvr` depends on `uar`, and
its dependency on the kernel is one-directional, which is also how §3 ("DVR must not become a
second execution engine") gets enforced by the compiler rather than by discipline.
`[workspace]` in the root manifest is the only root change; it touches no `.rs` file.

### C2 — UAR owns layout today; §4.B gives layout to DVR

`src/experience/layout.rs` already decides *what is shown, in what order, in how many columns,
truncated to `ask.width` characters with `~` (`CUT`, `layout.rs:51`)*. If DVR gets a second
layout engine, two subsystems will both claim the answer to "where does this thing go".

The line has to be drawn precisely, or this becomes the frontend/backend split wearing new clothes:

- **UAR keeps:** which facts a view shows, their order, which rows exist, which actions the caller
  is authorized to invoke, and the *meaning* of a change (row added / value updated / row removed).
- **DVR takes:** boxes, sizes, scale, wrapping, clipping, z-order, animation, hit testing, pixels.

Consequence for existing code: `Frame` must stop carrying a terminal's opinion. Today a `Frame`
holds `columns[].width` and pre-truncated strings, so an HTML or GPU backend inherits character
widths. The refactor is: `Frame` = semantic lines + natural extents; the *terminal encoding*
(width, `~`) moves into a backend. This is the same reason §8's "second renderer backend" question
matters, and it is the only kernel-side change DVR genuinely requires.

### C3 — "persistent visual state" vs `Region::Experience = Rebuilt`

§4.A asks for persistent, incrementally updateable visual objects. `src/memory/region.rs` declares
the Experience region **Derived / Rebuilt**, and `tree.rs:12-18` says plainly that no hierarchy is
kept and the tree "is rebuilt from the definition on every frame".

This is not a contradiction, but it must be stated in one sentence in the design: **DVR's node tree
is a cache, never a source.** It may persist between frames for speed; it must be reconstructible
from `ApplicationIr` + committed state, and any doubt resolves by rebuilding. §6's last paragraph
("must be able to reconstruct DVR visual state from the definition and authoritative state") is
already satisfied by that rule — keep it, and do not let `Region::Experience` be promoted to
authoritative. If it were, DVR would own business data, which §3 forbids.

### C4 — there is no long-lived process, and §13 never mentions one

This is the biggest missing piece and the requirement document does not name it. Today one
invocation = one action = one frame = exit. There is no event loop, no window, no focus that
survives a process. `lifecycle::shutdown` closes a store deliberately; `Opening::ACT` is a
per-call action.

So Stage 1 ("open a native Windows window") is not just a rendering spike — it needs a new
**session** concept: a process that holds an opened store, pumps messages, submits operations, and
still shuts down *orderly* (§6's restart-recovery test depends on that). Two properties to decide
up front:

1. **Threading.** Keep it single-threaded on the main thread with a blocking pump
   (`winit` supports this). The project deliberately has no async runtime; a GPU subsystem is not a
   reason to introduce one. `wgpu` is usable from a single thread.
2. **The store while a window is open.** `memory` is opened per call today. A session holds it for
   minutes — so the lock gap I reported in the milestone audit becomes urgent: **two `uar dvr`
   windows on one directory, or one window plus a `uar run`, is a new corruption path that no
   current code prevents.** I would not ship a session before the lock exists.

### C5 — images have nowhere to live

§12 wants product images. Three hard facts block it:

- `ElementKind` has no `Image` (`ir.rs:395-401`), and `ElementWire` is `#[serde(deny_unknown_fields)]`
  (`surface.rs:379-396`) — so a new key or kind is a **surface format change**, refused by older
  builds rather than ignored. That is by design and should stay; it means the format needs a bump story.
- There is no asset/resource concept. The only carrier is `bytes(n)`, i.e. the pixels would be a
  property value.
- A property value is capped at 1 MiB (`codec.rs:56`) and a transaction frame at 4 MiB, and the
  journal is **append-only**: re-storing an unchanged image on every touch grows history forever,
  breaks the `bytes(n)` audit and makes `memory --keep` pointless.

**Recommendation.** Do not put pixels in the state log. Add an **asset reference** as a first-class
identity: a property/element names an asset by *content digest*; the bytes live in a sidecar
directory next to the store (`<state>/assets/<digest>`); the definition declares nothing about
formats. Digest-as-identity gives you, for free, the §4.E requirements (resource identity,
versioning, reuse, "do not re-upload unchanged resources") and survives restart and GPU device
loss by re-resolving the digest. The kernel stays free of "product" and "image" concepts (§12's
last line).

### C6 — the ISA should not grow visual instructions

§3.D of the original masterplan named `UI.CREATE/BIND/LAYOUT/UPDATE/REMOVE`; none were implemented,
and `src/compiler/image/isa.rs:35-61` records why. The one instruction that exists, `UI.RENDER`, is
a semantic mark ("this view needs repaint"), not a drawing command. **Keep it that way.** Geometry
in the image would put renderer decisions into the compiled plan and make `image` validation depend
on a screen. The renderer belongs *right* of the projection, exactly as §2 draws it.

### C7 — §11's tests cannot run where this project runs today

"GPU texture lifecycle", "GPU rendering failure", "rendering without corruption" all need a device.
This machine has a GPU; CI and headless environments do not, and every gate today
(`fmt`, `test`, `clippy -D warnings`, `doc -D warnings`) is expected to pass anywhere.
Plan for three test tiers:

1. **Logic, no device** — hit testing, dirty propagation, visual action resolution, authorization,
   "no visual commit before authoritative commit", restart reconstruction. These run in `tests/`
   like everything else and cover most of §11.
2. **Software raster** — DX12 WARP (Windows Advanced Rasterization Platform) via wgpu's adapter
   selection: real pipeline, real textures, no GPU required. Asserts on readback of a few pixels,
   not golden images.
3. **Real device** — opt-in (`#[ignore]` or a feature), run manually, because pixel output differs
   by driver. Never a gate.

### C8 — `unsafe`: the honest count

The kernel contains **zero** `unsafe` blocks (the single hit for the word is a comment). Hand
writing Win32 window creation + DXGI swapchains to keep the dependency count at 2 would replace
that with several hundred lines of FFI and violate §10's "avoid unnecessary unsafe code" far more
than `wgpu` does. If the goal is *low unsafe*, wgpu is the better answer, not the worse one.

### C9 — an unrelated gap found while preparing this, which DVR will inherit

`unique: true` is **declared and indexed but not enforced on write**. Demonstrated: opening a second
account named `Rent` succeeded (exit 0), and the subsequent operation was then refused with
`UAR016 … 2 of the 3 instances searched hold 'ledger.prop.account.name' = Rent, so the rule does not
name one`. `src/definition/ir.rs:92-101` states the gap in its own comment, and
`Transaction::promise_unique` (`src/transaction/tx.rs:426`) has no non-test caller. DVR makes this
worse, because a visual node keyed by a duplicate value would repaint the wrong row. It is a small,
well-scoped fix, and it should land **before** Stage 6.

## 4. What already serves DVR better than the prompt assumes

Worth naming, so that Stage 1 does not rebuild it:

- **Stable identity.** `SymbolId` for declarations, `ObjId` (`#98943be865026e75:1`) for rows,
  `Site{element,row}` for "where the user is standing" — including the test that proves a site
  survives inserting a node above it (`tree.rs:198-221`). §4.A's `NodeId` requirement is
  satisfied by reuse, not invention.
- **Change notification.** The dependency engine already answers "which derived facts did this
  commit reach, and which cached answers dropped" — that *is* §5's state-change notification and
  §7's invalidation input, at row granularity.
- **Version discipline.** Every commit names the version it read and produced; §6's "explicit
  version relationships" needs no new mechanism, only that DVR stamps its projection with the
  version it was built from.
- **Refusal safety.** A refused call writes nothing and leaves the log byte-identical — §6's
  "if the transaction is refused, DVR must not display the uncommitted result" becomes trivially
  true if DVR only ever reads committed state.
- **Rebuild-from-scratch recovery.** `uar memory` replays the entire log and proves agreement;
  §6's "reconstruct DVR visual state" is the same idea one level up.

## 5. Missing interfaces (the actual work list on the UAR side)

1. `uar::projection` — a typed, backend-independent form of `Frame`: semantic lines with natural
   extents, no character widths, no `~`. Terminal encoding becomes *one* consumer of it.
2. `uar::session` — open a store once, submit operations, receive committed deltas, shut down
   orderly. Blocks on the store lock (C4).
3. `uar::assets` — digest-addressed sidecar lookup + change notification. (C5.)
4. Element kinds `image` and `input` in the surface format, with the checks that say what they may
   bind and who may write them, plus a format bump.
5. A store lock: `OpenOptions` exclusive on `state.uamj`.

Items 1 and 4 are pure functions with no new dependency and no GPU. They are the on-ramp.

## 6. Smallest safe first step (§13.8)

Not wgpu. The dependency decision (C1) is unresolved, and §9 Stage 1's own justification — "prove
the rendering foundation" — can be satisfied by a spike that the tree cannot yet feed. Proposed
order, each step independently gated:

| Step | Deliverable | Deps added | Risk |
| --- | --- | --- | --- |
| **S0** | this report, accepted or corrected | none | none |
| **S1** | `[workspace]` + empty `crates/uar-dvr` that compiles and tests on its own; kernel untouched | none | low |
| **S2** | `uar::projection`: split semantics from terminal encoding; terminal output byte-for-byte unchanged (asserted against existing `tests/cli.rs` expectations) | none | medium — it edits `experience::layout`, the file with the most tests |
| **S3** | **the wgpu spike, on your dependency approval**: window + clear colour + two rounded rects + one texture + glyph run + resize | wgpu, winit, a glyph rasterizer, a PNG decoder | low if it stays in `crates/uar-dvr`; it may be thrown away |
| **S4** | `uar::session` + store lock | none | medium |
| **S5** | wire S2's projection to S3's renderer with the shop view, no interaction | — | medium |
| **S6** | interaction → operation → commit → repaint (the §12 proof) | — | high: this is where C4 and C9 bite |

Gate for every step, unchanged from today: `cargo fmt --check`, `cargo test`,
`cargo clippy --all-targets -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc`, all four for
both workspace members.

## 7. Three decisions I need before any code

> **Answered 18-12-2026 by the follow-up prompt.** All four questions below were settled by
> *UAR + DVR Integration — Implementation Prompt*: workspace split approved (§2, §6), order fixed
> as lock → uniqueness → projection → workspace → spike → assets (§10), content-addressed assets
> (§8), store lock before any session (§3). See `DVR_PRE_CODE_REPORT.md` for the current report
> and the three questions that remain open.

1. **Dependencies.** Approve the workspace split (`crates/uar-dvr` holds wgpu & friends; kernel
   keeps 2 deps) — yes / no / "no GPU, do the second backend in HTML only".
2. **Order.** S2-first (kernel seam, testable today, no deps) or S3-first (pixels on screen this
   week, per your §9 Stage 1). My recommendation is **S3 first only after the dependency approval,
   and S2 in parallel**, because S3 without S2 will produce a renderer that has nothing correct to
   render.
3. **Assets.** Digest-addressed sidecar (recommended) versus inline `bytes` in state (rejected:
   1 MiB cap, append-only growth).

## 8. What I will not do

- Rewrite UAR, or move `src/` into `crates/` to match §8's tree — your §8 forbids it and it would
  churn 98 files, 11 test files and `CARGO_BIN_EXE_uar`.
- Put business logic, stock rules, or product concepts in either kernel (§12).
- Add an HTTP server, a WebView, or a JavaScript layer (your §4 and §10).
- Promote the Experience region to authoritative storage (§3).
- Claim a stage is done without its gate passing and a test that fails if it regresses.

---

**Final architectural principle, restated from §13 in the form this repository can hold:**
UAR owns the application. DVR owns its native visual experience. The seam between them is
`uar::projection` — a typed, device-independent description of what is true on screen — and it is
the one thing worth getting right before either side grows.
