# DVR — Milestone 1: Native GPU Rendering Foundation

**DVR (Direct Visual Runtime)** is UAR's native GPU rendering stack: it turns application state into pixels
through wgpu/WGSL on the real GPU, with no HTML, CSS, DOM, WebView, browser or Electron anywhere in the
path. Milestone 1 establishes the working foundation — a native window, a GPU pipeline, and four shader
passing primitives — and proves the premise end to end with the `first_window` example rendering at the
display's refresh rate on Windows.

DVR is **not a separate project**. It lives inside the single UAR repository (`d:\UAR`) as workspace members,
so backend (execution), database (memory) and the native frontend (DVR) are all in one place. The `uar`
kernel stays the workspace root package; `default-members = ["."]` guarantees a bare `cargo build/test/
clippy/doc` at the root still targets only the kernel, so the existing 831-test gate is byte-for-byte
unchanged. The DVR crates are built on demand with `cargo -p <crate>`.

```
d:\UAR\Cargo.toml
  [workspace]
  resolver = "3"
  default-members = ["."]                              # bare cargo commands = kernel only
  members = ["crates/dvr-core", "crates/dvr-window", "crates/dvr-render", "crates/first_window"]
```

---

## 1. Architecture

DVR is split along the seams that change independently, so each layer is replaceable and independently
testable. No crate names a dependency it does not need — the windowing layer never sees a GPU type, and the
painting backend never sees winit.

```
first_window  ── the composition root: wires a window to a renderer (names both dvr-window and dvr-render)
     │
     ├── dvr-window ── winit window + event loop → DVR's own logical-pixel event vocabulary
     │        │            (depends on winit + dvr-core only; NO GPU crate)
     │        └── dvr-core
     │
     └── dvr-render ── wgpu device/surface + 4 WGSL pipelines + glyph atlas + present loop
              │            (depends on wgpu + dvr-core only; NO winit)
              └── dvr-core
```

### `dvr-core` — the shared vocabulary (zero dependencies)

The base every other crate speaks. Deliberately dependency-free so no heavyweight (GPU, windowing) can leak
into the foundation.

| Module      | Contents |
|-------------|----------|
| `geometry`  | `Vec2`, `Size`, `Rect`, `Corners` — logical `f32` 2D geometry: normalize, half-open `contains`, `intersection`/`union`, `inflate`/`translate`, proportional corner clamping (a pill radius survives). |
| `color`     | `Color` (RGBA `f32`) with `rgb8`/`rgba8`/`hex`, `to_rgba8`, sRGB↔linear, premultiply. |
| `config`    | `RuntimeConfig { title, size, resizable, clear_color, present_mode }` + `PresentMode { Vsync, Immediate, Mailbox }`. Plain data, validated (`validate()` rejects non-finite/non-positive sizes), no winit/wgpu type. |
| `error`     | One `Error` enum across all layers: `Io`, `Window`, `NoAdapter`, `Device`, `Surface`, `SurfaceLost`, `SurfaceOutOfDate`, `OutOfMemory`, `Timeout`, `Shader`, `Config`, with `is_transient()` to separate recoverable (surface lost/outdated) from fatal (no adapter/OOM). `Result<T>` alias. |

### `dvr-window` — windowing without a GPU

Owns a `winit` window and its `ApplicationHandler` event loop and translates the platform stream into a
small, backend-neutral vocabulary delivered through the `WindowDelegate` trait:

- `on_ready` — once, after the window exists: build GPU resources.
- `on_resize` / `on_scale_factor` — size or HiDPI scale changed: reconfigure the swapchain.
- `on_input` — mouse/scroll, already converted to DVR logical coordinates (`InputEvent::{CursorMoved, MousePress, …}`).
- `on_draw` — draw one frame; the loop re-requests a redraw after each successful draw, so animation is
  continuous and idle costs nothing (`ControlFlow::Wait`).
- `on_close` — release GPU resources before the window drops.

`WindowContext` wraps an `Arc<winit::window::Window>` and hands it out so `dvr-render` can build a surface
from it. `to_physical` is the reusable HiDPI scaling helper. The crate depends on **winit + dvr-core only** —
nothing GPU — which is what keeps the painting backend swappable.

### `dvr-render` — the wgpu painting backend

`Renderer::new` brings up the GPU stack exactly once: **instance → surface → adapter → device/queue →
pipelines**. It accepts any `Into<wgpu::SurfaceTarget<'static>>` (in practice the `Arc<Window>`), so it never
names winit. Frames use a **record-then-present** display-list model:

1. The app records one frame via `rect` / `rrect` / `image` / `text` (accumulated into `Vec<Instance>`).
2. `present()` uploads the instance arrays as vertex buffers, opens **one** render pass, draws each batch
   instanced, submits, and presents.
3. `clear_frame()` forgets the list before the next frame.

Supporting modules:

- `instance` — the `bytemuck::Pod` GPU layouts (`Globals`, `RectInstance`, `RRectInstance`, `TexInstance`,
  `TextInstance`) and the shared `UNIT_QUAD`.
- `pack` — a dependency-free shelf packer for the glyph atlas (fully unit-testable, headless).
- `text` — fontdue rasterisation + the R8 `GlyphAtlas`; only the CPU-side pack/blit/UV helpers are tested
  (no GPU needed).
- `renderer` — pipeline/layout construction, texture upload, present, and transient swapchain recovery.

**Resource management:** images are decoded (`image` → RGBA8) and uploaded to `Rgba8UnormSrgb` textures
behind an `ImageHandle`. The glyph atlas is one `R8Unorm` texture uploaded only when `dirty`. Fonts load from
TTF/OTF bytes behind a `u32` id.

**Error / lifecycle handling:**

- `Lost` / `Outdated` → reconfigure the surface and skip the frame (recovers across window moves, monitor
  changes, driver resets).
- `Timeout` → treated as non-fatal (no frame budget consumed).
- `OutOfMemory` → surfaced as `Error::OutOfMemory` for the caller.
- Any other surface error → `Error::Surface`.
- Zero-size (minimised) windows clamp the swapchain to 1×1; the loop skips drawing while the framebuffer is
  degenerate.
- `request_adapter` returning `None` → `Error::NoAdapter`; device creation failure → `Error::Device`.

**Backend choice — wgpu pinned to the 24 series:** the GPU code is written against wgpu 24's mature,
stable API (`SurfaceError` at the crate root, `get_current_texture() -> Result`, plain `&[&BindGroupLayout]`,
`multiview`, `PREMULTIPLIED_ALPHA_BLENDING`, `TextureUsages` surface usage). wgpu 31 is a fresh major
redesign that renames/moves all of these; pinning 24 keeps the backend on the replaceable, proven surface.
`dvr-render` still names wgpu only in this one crate, so upgrading or swapping it stays contained.

### `first_window` — the Milestone-1 demonstration

The only crate that names both `dvr-window` and `dvr-render` — the composition root, exactly as the future
UAR application shell will be. It depends on neither winit nor wgpu directly. It paints:

- a rounded **panel** (card) over the configured clear-colour **background**;
- two runs of **text** (title + subtitle);
- a sharp **rectangle** beside a decoded **PNG image**;
- a **button** (rounded rect + label) that highlights under the cursor and counts clicks.

Assets avoid committing binaries: the **font** is loaded from the Windows font directory at runtime
(Segoe UI, with fallbacks), and the **image** is a PNG synthesised in memory and fed through the real
decode → texture → sample path.

---

## 2. WGSL shaders

Four shaders, each an **instanced unit quad** (4 vertices × N instances) with a top-left-origin logical-pixel
coordinate system mapped to NDC via the shared `Globals.resolution` uniform. All emit **premultiplied**
colour to composite correctly under a source-over blend (`One, OneMinusSrcAlpha`).

| Shader | Group 1 | Technique |
|--------|---------|-----------|
| `rect.wgsl` | — | Sharp axis-aligned fill; colour emitted premultiplied. |
| `rrect.wgsl` | — | Per-corner **signed-distance field** (`sd_round_box`), antialiased analytically with `fwidth(d)` + `smoothstep` — crisp at any scale, no geometry tessellation. |
| `image.wgsl` | RGBA texture + sampler | Textured quad sampling a sub-UV rectangle with a linear/clamp sampler. |
| `text.wgsl` | R8 atlas + sampler | Glyph quad sampling the coverage from the atlas red channel; coverage × colour alpha drives the ink. |

**Bind-group layouts (a real bug fixed during validation):** rect and rrect read *only* the globals uniform,
so their pipeline layout declares **just group 0**. A layout that listed group 1 (as the image/text layouts
do) would demand a bind group the solid-fill shaders never sample — wgpu rejects the draw, and the resulting
panic corrupts surface teardown. `plain_layout` (group 0 only) vs `image_layout`/`text_layout` (group 0 + a
group-1 texture) is the corrected separation.

---

## 3. Text implementation

`text.rs` is the seam where a real text engine plugs in. Milestone 1 rasterises with **fontdue** and caches
by `(font, char, size/64px-quantised)` in a `HashMap`, packing each glyph's coverage bitmap into one
`1024×1024` R8 atlas via the shelf packer. Layout is a **single horizontal run** advanced by `advance_width`.

Explicitly deferred (documented as the **HarfBuzz extension point**): kerning, complex-script shaping, bidi,
and glyph substitution. A production engine inserts a shaper between "string" and "list of glyph ids";
`Renderer::text` is written so that step drops in without touching the GPU layer. A full atlas skips only the
affected glyph rather than dropping the whole run, so text never breaks on a packed atlas.

---

## 4. Validation results

All gates run on Windows from `d:\UAR`.

| Check | Result |
|-------|--------|
| Bare `cargo check` (kernel, `default-members`) | builds **`uar` only** — workspace change is transparent to the kernel |
| `cargo test` (kernel, root) | **831 passed / 0 failed / 2 ignored** — baseline byte-for-byte intact |
| `cargo test -p dvr-core` | 20 passed / 0 failed |
| `cargo test -p dvr-window` | 7 passed / 0 failed |
| `cargo test -p dvr-render` | 16 passed / 0 failed |
| `cargo fmt --check` / `cargo clippy -- -D warnings` (each DVR crate) | 0 / 0 |
| `cargo build -p first_window` | success |
| `first_window.exe` run | window opens; GPU surface configured; PNG decoded + uploaded; frames present |

### Performance measurements

Captured from a live run of `first_window.exe` on the test machine (Windows, discrete adapter, `Vsync`/Fifo):

- **Logical 900×600 → physical 1125×750** (1.25× HiDPI scale) — the surface is configured at the physical
  resolution, confirming the HiDPI path.
- **Steady state: ~120 fps**, vsync-locked to the display refresh — a debug-profile build drawing a rounded
  panel, a rectangle, a 128×128 image and three runs of text in a single render pass.
- **First frame: ~1 s** after launch (cold GPU bring-up + first font rasterisation), then ~120 fps.

The frame-rate report in the example (`DVR first_window: {:.1} fps`) is the reproducible number; the pipeline
is CPU-light (one pass, instanced batches) and vsync-bound well below its ceiling in this trivial scene.

---

## 5. Known limitations (by design for Milestone 1)

- **No scene graph / retained tree.** Each frame is an immediate display list. Layout, hit-testing across many
  elements, and DVR-IR are later milestones.
- **Single render pass, no clipping/masking layers, no transform stack** beyond the rect placement; no
  gradients, borders or shadows beyond the solid/rrect primitives yet.
- **Text**: horizontal runs only — no shaping/kerning/bidi (see §3); baseline approximated by pixel size
  rather than true font ascent; no sub-pixel positioning across HiDPI.
- **Images**: opaque/alpha textures from PNG/JPEG via `image`; no mipmaps, no atlas, no GPU-side colour
  management beyond the sRGB format choice; the surface prefers a non-sRGB unorm format to avoid a double
  gamma transform.
- **Threading**: single-threaded, `pollster::block_on` around the async wgpu calls. No worker/present thread
  split yet (avoids premature complexity; the design keeps room for it).
- **Backend**: wgpu 24, `downlevel_defaults` limits (broad compatibility, includes software/WARP). `PowerPreference::HighPerformance` requested, not forced.
- **GPU tests are not headless-runnable** — pipeline correctness is validated by the live `first_window` run;
  the pure logic (geometry, colour, packing, config, errors) is unit-tested and CI-safe.

---

## 6. Repository layout

```
Cargo.toml                         # uar kernel (root pkg, unchanged) + [workspace] wrapper
crates/
  dvr-core/                        # dependency-free vocabulary
    src/{geometry,color,config,error,lib}.rs
  dvr-window/                      # winit → DVR events (no GPU)
    src/{window,input,lib}.rs
  dvr-render/                      # wgpu backend (no winit)
    src/{instance,pack,text,renderer,lib}.rs
    shaders/{rect,rrect,image,text}.wgsl
  first_window/                    # Milestone-1 demo / composition root
    src/main.rs
```

## 7. Next milestones

The seams are already in place: a scene-graph/retained layer above the display list; DVR-IR feeding that
list; the HarfBuzz shaper inside `text.rs`; multi-pass rendering (clip/mask/shadow); a present worker
thread; and wiring the first real DVR surface into the UAR application shell — all without disturbing the
kernel.
