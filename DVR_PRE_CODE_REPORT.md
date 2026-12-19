# DVR §11 — Report Before Code

Requirement: *UAR + DVR Integration — Implementation Prompt*, §11 ("Before changing code, report …")
and §10 (Part G order). This document makes no modification outside these two markdown files.
Every numbered item below is what §11 asked for, in its order. Each claim names the file read for it.

Supersedes the four open questions in `DVR_STAGE0_GAP_REPORT.md` §7: your new prompt answers them —
workspace split approved (§2, §6), lock and uniqueness first (§10), content-addressed assets (§8),
projection before the spike (§5, §10).

---

## 1. Current repository structure

```
d:\UAR
├── Cargo.toml            single package, no [workspace]
├── Cargo.lock            17 lines total (`cargo tree`)
├── README.md             15 sections, pinned by a walkthrough test
├── MILESTONE_8_IMPLEMENTATION_PLAN.md
├── DVR_STAGE0_GAP_REPORT.md
├── src/                  98 .rs files, 2.20 MB
│   ├── lib.rs  main.rs
│   └── cli compiler definition dependency diagnostic execution experience
│       identity lifecycle memory transaction value          (12 subsystems)
├── examples/             shop.uar  ledger.uar
├── tests/                11 files, 724 passing tests (463 unit + 261 integration)
├── book/  data/          your scratch: `data/` and `target/` are gitignored
└── target/
```

`src/lib.rs:217-228` declares all 12 subsystems `pub`, and `src/lib.rs:185-216` states the gaps the
crate admits to itself. `src/experience/` is five files: `mod.rs`, `tree.rs`, `layout.rs`,
`paint.rs`, `error.rs`.

## 2. Current Cargo workspace configuration

There is **no workspace**. Root manifest is one package with `[package]`, `[[bin]] uar`,
`[lib] uar`, `[lints.clippy] all = "deny"`, and `[profile.release]`.

Two consequences of adding `[workspace]` that §6's checklist does not mention:

1. **Profile settings in a non-root member are ignored by Cargo.** Today
   `Cargo.toml:31-37` sets `lto = "fat"`, `codegen-units = 1`, and `panic = "unwind"` — and the
   comment at `:34-36` explains that unwinding is *load-bearing* (`catch_unwind` is the last guard
   against a defective definition). Once a workspace exists, those lines must move to the
   **workspace root section** or the kernel silently loses `lto`, `codegen-units`, and the
   documented `panic = "unwind"`. This is the single easiest way to break the build while
   "just adding a member".
2. `[lints.clippy] all = "deny"` is per-package. Either duplicate it in `uar-dvr` or use
   `[workspace.lints.clippy]` + `[lints] workspace = true` in both. Recommendation: the latter, so
   the gate cannot drift between members.

`tests/` reaches the kernel as `uar::…` and through `CARGO_BIN_EXE_uar`; none of that changes,
because the root package keeps its name and path.

## 3. Existing root dependencies

Exactly two, stated as an architectural rule in prose at `Cargo.toml:10-12`:

```toml
serde = { version = "1.0.219", features = ["derive"] }
serde_json = "1.0.140"
```

`cargo tree` reports **17 lines** for the whole graph (those two plus their proc-macro closure:
`serde_derive`, `syn`, `quote`, `proc-macro2`, `itoa`, `ryu`, `unicode-ident`).
The kernel contains **zero `unsafe` blocks** — the only occurrence of the word is a comment at
`src/lifecycle/migrate.rs:504`. Both numbers are worth keeping as regression assertions, and §10
asks for exactly that ("Root UAR kernel dependencies remain exactly two"). Proposal: a test in
`tests/` that parses `Cargo.toml` and fails if `#[dependencies]` grows beyond those two, so a
future convenience cannot quietly violate your rule.

## 4. Existing experience and layout architecture

Three layers, already separated by file:

| File | Owns | Public shape |
| --- | --- | --- |
| `tree.rs` | the declaration as nodes, addressed by identity | `Node{element, kind, label, binds, writable, unit}`, `Site{element, row}`, `Tree::{build, nodes, node, position, bound, editable}` |
| `layout.rs` | which rows are shown, column labels, the frame | `Ask{select,width}`, `Frame{view,kind,unit,lines,columns,shown,total}`, `Line::{Heading,Action,Table,Fields,Note}`, `Column{label,width}`, `Frame::compose`, `drawn()`, `lines()` |
| `paint.rs` | turning a cell into padded text | `Alignment`, `cell(&Cell) -> String`, `shows`, `aligns`, `rows` |

`tree.rs:12-18` states the two design decisions that constrain everything to the right of it: **no
children, no nesting, no layout hints**, and nothing durable — the tree is rebuilt from the
definition every frame, which is what `Region::Experience = Rebuilt` promised
(`src/memory/region.rs`).

**Where the terminal leaks into the projection.** This is the substance of Part B, and it is
worse than "a width field":

- `Frame::compose` takes `ask.width` and cuts strings with `CUT: char = '~'` (`layout.rs:51`).
- Cells are stored **already padded**. `tests/cli.rs:2234` asserts
  `lines[2]["rows"][0][2] == "           7"` — twelve columns wide, right-aligned, inside the
  `Table` line's data.
- Labels are stored **already indented**. `tests/cli.rs:2219` asserts
  `{"kind":"heading","text":"  Stock on hand"}` — the two leading spaces are part of the frame.
- `frame["columns"]` carries `{"label":"availability","width":12}` (`:2214`).

So the projection today *is* a terminal screen buffer. `paint::cell` is the encoder, but `compose`
calls it before storing, so the encoded form is all anything downstream can see.

**One consumer.** `Frame::compose` is called exactly once, `src/cli/ui.rs:692`, and the frame is
serialized at `src/cli/ui.rs:983-985`. That single call site is why Part B is cheap.

### The one conflict Part B has to resolve explicitly

§5's acceptance criterion says terminal output must stay byte-for-byte identical. It can — for
**stdout**. It cannot for `--json` if `frame.lines[].text` stops being pre-padded, because 671
assertion lines in `tests/cli.rs` read that document and several pin padded strings.

Recommendation, which I need you to accept because it is a small departure from the literal reading
of §5.1-3: **keep `frame` exactly as it is emitted today** (the terminal encoding, so
`--json` consumers and every existing test are unaffected) and **add** a sibling
`projection` object carrying the renderer-independent form (semantic text, natural extents,
style-free). The kernel produces both from one source; the DVR renderer consumes only
`projection`. Later, if you ever want to break `frame`, it is a separate decision.
The alternative — reworking `frame` now — is cleaner long-term but rewrites a large fraction of
`tests/cli.rs` in the same commit as the refactor, which §10's "small, reviewable stages" argues
against.

## 5. Existing store and locking behavior

**There is no locking of any kind.** Verified by reading the open path:

- `Store::create` → `Journal::create` (`src/memory/store.rs:393`, `journal.rs:194`)
- `Store::open` → `recover` → `Journal::attach` (`store.rs:417`, `journal.rs:219`)
- The `Journal` struct holds **a path, not a handle** (`journal.rs:180-186`:
  `path, header, reached, version, commits, bytes`). Every commit opens the file, writes, `sync_all`s,
  and closes it (`journal.rs:489-501`). Nothing is held between calls, so there is currently no
  handle on which to place an advisory lock.

Concrete corruption paths today, all of them live:

1. `Journal::attach` **truncates a torn tail** with `file.set_len(good_bytes)`
   (`journal.rs:223-234`). Two processes opening the same store, one finding a tail the other is
   mid-write on, deletes bytes another process believes exist.
2. Two processes both read version N, both compute `expects = N`, both append. The log then holds two
   frames claiming version N+1. `uar memory` audits this after the fact — `isolation 3
   transaction(s), each naming the version it read from, with no gap in the chain` — but only when
   someone asks.
3. Snapshot writes stage to a temp file then rename over the target (`snapshot.rs:136-152`);
   `KEEP_CHECKPOINTS = 2` pruning can delete a snapshot another process is recovering from.

Good news for §3's requirement 6 ("do not rely only on checking whether a lock file exists"):
`journal.rs:467-480` already uses `create_new(true)` — an atomic claim, not an existence check — so
the pattern exists in the codebase.

### How to get an OS-backed exclusive lock with no dependency and no unsafe

`std::os::windows::fs::OpenOptionsExt::share_mode` is **stable on this toolchain**. I verified it by
compiling a probe: `rustc --edition 2024` on a file calling
`OpenOptions::new().read(true).share_mode(0)` → exit 0, rustc 1.99/1.100.1 (probe deleted; nothing
left in the tree).

`share_mode(0)` = `dwShareMode = 0`, which makes Windows deny every subsequent open of that file for
as long as the handle lives, and the OS closes handles on process termination — normal, abnormal,
or `TerminateProcess`. That satisfies §3 requirements 1, 2, 3, 4, 5, 6, 7 with:

- **no new dependency** (so §2's rule survives and §3's "smallest suitable platform abstraction" is
  met by the smallest possible one: `std`);
- **no `unsafe`** (the kernel's zero-unsafe property is preserved);
- **no journal/format change** (§3 requirement 8: the lock lives in a separate file,
  `<state>/state.uaml`, so `state.uamj` and `snapshot-*.uam` bytes are untouched).

Design consequence to accept: `Store` must **hold the `File`** for its lifetime, so `Store` gains a
field and is no longer a value that can be cloned or moved off a thread casually. Readers
(`compile`, `info`, `ui` without `--press`, `memory`) take a **shared** lock
(`share_mode(FILE_SHARE_READ)`) so concurrent read-only audits keep working; writers take exclusive.
On non-Windows hosts, `#[cfg(not(windows))]` falls back to `create_new` + owner PID with a documented
weaker guarantee. This project targets Windows; the fallback must be honest in its doc comment rather
than silently pretending to be a lock.

## 6. Existing uniqueness enforcement behavior

Confirmed as a real gap, then reproduced:

| Piece | State | Evidence |
| --- | --- | --- |
| Declaration | `unique: bool` is lowered and kept | `src/definition/ir.rs:101`, `src/compiler/lower.rs:411` |
| Compile-time check | refuses a rule no index could back (`UAR308`) | `PROPERTY_UNIQUE_UNSUPPORTED` |
| Index | `(field, value digest) → instances` exists and is built | `src/memory/index.rs:86`, `holders()` at `:197-203` |
| Transaction primitive | `promise_unique` records a `Holders` observation as a read fact | `src/transaction/tx.rs:426-435` |
| **Write path** | **never asks** | the admission is in the source: `ir.rs:94-97` — *"What is not in place yet is the write that consults it"* |
| Callers of `promise_unique` | tests only | grep: `tx.rs:1045`, `tx.rs:1234`, no production call |
| Index semantics | deliberately allows duplicates | `index.rs:534-541` asserts *two products share a sku* |

Live reproduction, run yesterday: opening a second account named `Rent` succeeded with **exit 0**,
and the following `post_entry` was refused with

```
error[UAR016] operations.post_entry.body[0]: MEM.FIND: 2 of the 3 instances searched hold
  'ledger.prop.account.name' = Rent, so the rule does not name one
```

Note what that refusal *is*: the operation's own `find` demands one row and the state offers two.
The engine refused rather than guessing — no data was damaged, and the store stayed byte-identical.

Where enforcement belongs, and why it is not simply "call the index":

- `Indexes` describes the **committed** half (`tx.rs:421-425` says so deliberately: counting this
  activation's own unwritten claim as evidence about the world is wrong). A duplicate created
  *inside one transaction* is therefore invisible to it. §3.8 ("avoid relying on indexes alone") is
  already answered by that — the check needs the **working** graph too.
- The honest implementation is therefore two-sided, exactly like the idempotency key:
  **(a)** at write time in the activation, check the value against the working graph (catches a
  transaction duplicating within itself); **(b)** at commit, revalidate against the committed state
  at the believed version — the same shape as `Store::proven`, which re-reads the log because a
  rival may have committed into it (`tx.rs:510-515`).
- §3.9's "concurrent transactions cannot both commit" then follows from (b) plus the read-fact
  validation already in `gate()`: a `Holders` observation is a *fact the transaction believed*, so a
  rival claim breaks it and `TX_VERSION_CONFLICT`/the observation check refuses. That is the elegant
  part — no new machinery, the existing optimistic-concurrency mechanism does it.

**Two decisions §4 does not state and the kernel must not guess:**

1. An **erased** instance — does it release its unique value? (`Record::Erase`, `record.rs:299`.)
   Recommendation: yes, uniqueness is over live instances; the index already drops erased cells.
2. Two instances where the unique property is **absent** — `Missing` must not collide with
   `Missing`. Recommendation: absent means unclaimed; this also matters because `optional` properties
   exist, and refusing on it would make `unique` unusable with them.

Diagnostic: the memory band runs `UAR030-046` (`code.rs:MEM_*` ends at `MEM_LOGIC_CHANGED = UAR046`)
and the transaction band `UAR050-055`. Per this project's one-owner-per-subrange rule I propose
**`UAR056` = a unique value is already held** (a commit-time transaction refusal) and leave
`UAR047-049` for the memory band's lock and asset checks. New codes belong to the engine that
decides them, not the one that notices.

## 7. Existing transaction verification flow

`Transaction::commit` (`src/transaction/tx.rs:465-508`) in the order that its doc comment calls
"the whole design: probe, decide, then write":

```
gate(store)            → refusal before any file contact  (read-fact validation)
probe()                → how the log stands vs this transaction's believed version
verdict(standing, schema)
verdict.refusal(believed, records) → TX_VERSION_CONFLICT / TX_LOG_SPLICED / …
   ── nothing above this line touched the file (tx.rs:482-483)
claimed key joins the write set: store.note_executed(...)   (only when records > 0)
store.commit_as(believed)  → append one frame, bump version, produce Delta
Receipt{version, believed, records, frame_bytes, reads, derived, changes}
```

`judge()` (`:459-463`) is the same evaluation **without** writing, and `conclude()` (`:441`) closes
the window so the write set becomes countable. The schema check runs inside `verdict` (reaching
`Schema::check(&state)`, `store.rs:972`).

That gives uniqueness an exact home: **between `probe()` and `store.commit_as()`** — inside the
pre-file window, where a refusal still costs nothing. No new phase, no new order, and §4's
"failed transactions write nothing" is inherited rather than re-implemented. `TX.VERIFY` already
lives there for declared constraints, so this is one more validator beside it.

## 8. Existing terminal rendering tests

- `tests/cli.rs` — 4 336 lines, **671** assertion lines, driving the real binary through `Run::of`.
  Frame-specific tests: `a_list_frame_is_painted_from_a_store_that_the_command_never_writes_to`
  (L2077), `a_form_frame_shows_one_row_and_marks_the_field_the_caller_may_edit` (L2120),
  `a_frame_is_one_document_whose_lines_keep_their_shape` (L2189),
  `a_selection_marks_a_row_and_a_row_that_is_not_shown_is_refused` (L2239),
  `a_frame_is_cut_before_it_is_refused` (L2290 — the `--width`/`~` behaviour),
  `a_frame_option_that_is_not_a_number_is_a_bad_command_line` (L2330),
  `a_view_that_is_not_declared_names_the_ones_that_are` (L2368),
  `a_second_store_says_what_the_frame_became` (L2448 — `--diff`),
  `frame_options_are_refused_where_they_mean_nothing` (L2521).
- `tests/experience.rs` — 13 library-level tests. Its header (`:29`) states the split: *"`uar ui`
  proves one frame through a process, and `tests/cli.rs` asserts that. What belongs here is the
  library [form]"*.
- `the_readme_walkthrough_runs_command_by_command` in `tests/cli.rs` pins the README's commands.

**Gap for §5's acceptance criterion.** Nothing today captures the *whole* stdout of a frame and
compares it byte-for-byte; the tests assert fields, contains, and specific padded cells. That is
strong but not the baseline §5 demands. Part B should therefore start by **adding the golden
baseline before moving anything**: a new `tests/projection.rs` that captures `drawn()` output for
`shop`'s `counter`, `price_tag` and `ledger`'s `book` across several states and truncation widths,
pins both the exact text and a digest of it, and fails on any change. Then the refactor is measured
against a baseline it cannot move.

## 9. Current state and asset storage format

| Thing | Value | Evidence |
| --- | --- | --- |
| Store dir contents | `state.uamj` + `snapshot-<version:010>.uam`, `KEEP_CHECKPOINTS = 2` | `src/memory/journal.rs`, `store.rs` |
| Storage format | `STORE_FORMAT = 4`, carried in the header and refused on mismatch | `store.rs` (`fn mismatch`, `:320`) |
| IR format | `"uar-ir/2"`; surface document `"uar/1"` | `src/definition/` |
| Frame layout | `u32 len ‖ body ‖ u32 crc32`, `MAGIC` at head | `journal.rs:456-464` |
| Caps | `MAX_BLOB = 1 MiB` (`codec.rs:56`), `MAX_FRAME = 4 MiB`, `MAX_ITEMS = 1<<20`, `MAX_DEPTH = 32` | `codec.rs`, `journal.rs` |
| Value types | `Bool Int Decimal Text Bytes Date Timestamp Enum Ref List Missing` | `src/value/data.rs:155-167` |
| Element kinds | `heading field table button status` — **no image, no input** | `src/definition/ir.rs:395-401` |
| Element document | `ElementWire{kind,name,label,bind,writable,operation}` with `#[serde(deny_unknown_fields)]` | `surface.rs:379-396` |
| Assets | **none.** No assets directory, no digest type, no resource concept | searched all of `src/` |
| Crypto | **none.** Digests are `u64` (`{:016x}` in `uar memory`; `key_of(value,"index") -> u64`) | `index.rs:112`, `store.rs` |

Three consequences for §8 that the prompt assumes away:

1. **`sha256-<digest>` needs an implementation.** There is no hashing dependency, by design. Either
   add `sha2` (to `uar-dvr`, never the kernel) or write SHA-256 in ~90 lines inside `uar-dvr`, which
   is consistent with this project's "every subsystem in-crate" rule. A `u64` digest is **not**
   adequate for content addressing — two assets colliding would silently render the wrong image — so
   if you want the kernel to stay dependency-free, SHA-256 belongs in `crates/uar-dvr/src/resource/`
   and the kernel stores only the 32-byte value it was handed.
2. **An asset reference in state is a new value type**, not a new field. §8's
   `AssetRef{algorithm,digest}` must be declarable, so it needs: `TypeTag::Asset`, a `Type::Asset`
   variant, codec support, a surface type name (probably `"asset"`), a `Schema` check that it fits,
   and a lowering rule refusing an `asset` default (matching `lower.rs:1570`'s refusal for `bytes`).
   `deny_unknown_fields` on `ElementWire` also means an `image` element kind and any `asset` key is a
   **surface format change** that older builds refuse. Part E is therefore the largest kernel-side
   change in this whole prompt — bigger than the lock and uniqueness combined — and §10 puts it
   *after* the spike. I would keep that order and let the spike render a solid-colour placeholder, so
   the format decision gets made once, late, with evidence.
3. **Requirement §8.8 ("a committed state cannot reference an unavailable asset") couples commit to
   the asset folder.** That is the one place where UAR's authoritative path would have to look at
   presentation storage, which §9 forbids ("kernel does not know about GPU"). Recommendation: get the
   ordering right instead of the coupling — write and fsync the asset **before** the transaction
   commits (§8.7, already your requirement 7), treat the assets folder as append-only content, and
   make *absence* a **reported** condition (`uar memory` gains an `assets` check, one new memory-band
   code, `UAR048`), not an un-committable one. A missing asset must degrade presentation, never
   block state.

## 10. Exact files that need modification

Ordered by §10's stage list. "New" = file created; existing files are the ones whose behaviour
changes.

**Stage 2 — exclusive store locking** (kernel only, no new dependency)

| File | Change |
| --- | --- |
| `src/memory/lock.rs` | **new** — `Holder::exclusive(dir)` / `shared(dir)`, `share_mode` under `#[cfg(windows)]`, documented fallback |
| `src/memory/mod.rs` | export `Lock` |
| `src/memory/store.rs` | `Store::{create, open}` acquire before touching the log; `Store` holds the guard; release on `Drop` |
| `src/memory/error.rs` | new `Kind::InUse` carrying path + who holds it |
| `src/diagnostic/code.rs` | **new `UAR047`** (memory band) — the store is in use, help text names the remedy |
| `src/cli/*` | one message path so `run`/`ui`/`memory` all print it identically |
| `tests/memory.rs`, `tests/cli.rs` | two-process test (spawn via `CARGO_BIN_EXE_uar`), abnormal-termination recovery |
| `Cargo.toml`, `README.md` | dependency count stays 2 → assert it; README §9 gains the lock row |

**Stage 3 — generic uniqueness** (kernel only)

| File | Change |
| --- | --- |
| `src/memory/store.rs` | `check_unique` over the **working** graph at write; `Holders` revalidation at commit |
| `src/transaction/tx.rs` | call `promise_unique` from the write path; revalidate between `probe()` and `commit_as()` |
| `src/diagnostic/code.rs` | **new `UAR056`** (transaction band) — value already held, naming the holder identity |
| `src/definition/ir.rs` | delete the "not in place yet" admission at `:94-97`; the comment must not lie |
| `src/memory/index.rs` | keep the duplicate-allowing behaviour (it is correct for an index) — adjust that test's name/comment so it stops reading like an endorsement |
| `tests/transaction.rs`, `tests/memory.rs`, `tests/cli.rs` | §4's seven test cases, incl. journal replay and conflicting writers |
| `examples/ledger.uar` | unchanged (generic rule, no business knowledge per §4's last line) |

**Stage 4-5 — visual projection seam** (kernel, experience + one CLI call site)

| File | Change |
| --- | --- |
| `tests/projection.rs` | **new, first** — the byte-for-byte golden baseline, before any move |
| `src/experience/layout.rs` | `Frame` stores semantic `Cell`s + natural extents; `ask.width`/`CUT` leave `compose` |
| `src/experience/encode.rs` | **new** — terminal encoding: width, padding, `~`, indentation |
| `src/experience/paint.rs` | absorbed into `encode.rs` or kept as its text layer |
| `src/experience/mod.rs` | export the projection type |
| `src/cli/ui.rs` | `:692` calls `compose` then `encode`; `:983-985` emits `frame` unchanged **plus** `projection` |
| `tests/cli.rs`, `tests/experience.rs` | must pass untouched; `--json` gains a field only |
| `README.md` | §12 describes the two forms |

**Stage 6-7 — workspace member** (no kernel source change)

`Cargo.toml` (`[workspace] members`, move `[profile.*]` up, `[workspace.lints]`),
`crates/uar-dvr/Cargo.toml`, `crates/uar-dvr/src/{lib.rs,runtime.rs,window.rs,render/,gpu/,resource/,visual/}`,
`.gitignore` if the spike writes assets. Verification for §6's last requirement: `cargo tree -p uar`
must still print 17 lines, and a test should fail if it grows.

**Stage 8 — GPU spike**: `crates/uar-dvr/**` only. Nothing in `src/`.

**Stage 9 — assets**: `crates/uar-dvr/src/resource/**` (digest, sidecar store, atlas), plus the
kernel type work in §9 item 2 above (`value/data.rs`, `memory/codec.rs`, `memory/schema.rs`,
`definition/ir.rs`, `definition/surface.rs`, `compiler/lower.rs`, `compiler/check/*`, plus the
`image` element kind). `STORE_FORMAT` bump decision if an asset value changes encoding — it does, so
`STORE_FORMAT 4 → 5` and the migration path (§ lifecycle `expect`/`startup`) must be walked, which is
the riskiest single item in this list.

## 11. Implementation risks and stage dependencies

**Risks, ranked by what they can silently break.**

1. **Profile/lint inheritance on the workspace split** (§2). Mitigation: after adding `[workspace]`,
   confirm `cargo tree -p uar`, `panic = "unwind"` still holds, and `lto` is applied in release.
2. **`--json` frame shape vs "byte-for-byte identical"** (§4). Mitigation: add `projection`, keep
   `frame`, write the golden baseline first.
3. **`Store` owning a `File`.** Anything that moves a `Store` between threads or clones a graph
   beside it must be re-checked; the `Store::create/open` signature grows a lock parameter.
   Mitigation: acquire inside `open`/`create` so no caller can forget — the lock must not be
   optional, or it will be skipped by the next caller who is in a hurry.
4. **Non-Windows `share_mode`.** The API is `std::os::windows`; the fallback is weaker and must say
   so. Do not let the fallback become the silent default on a dev machine.
5. **Uniqueness at the wrong half.** Checking only `Indexes` (committed) misses intra-transaction
   duplicates; checking only the working graph lets two transactions both commit a claim. Both
   halves are required (§6).
6. **Erased/absent-value semantics for unique** (§6's two decisions) — guessing here bakes a rule
   into the kernel that authors cannot express.
7. **`STORE_FORMAT` 4→5 for an asset value.** A format bump is the one change that can make an
   existing store unopenable, and `data/ledger` and `book/` are real stores you own. Mitigation:
   keep assets out of the journal — the reference can be a `Ref`-like fixed 32-byte blob under an
   existing type if we choose; decide before writing any code.
8. **GPU tests cannot run headless.** §10's GPU validation needs a display. Mitigation: three test
   tiers (pure logic in `cargo test`; software raster via DX12 WARP behind a filter; real-device
   behind `#[ignore]`). The four gates must stay green on a machine with no GPU.
9. **First build cost.** `wgpu` + `winit` + `image` + `fontdue` will dominate CI time. Mitigation:
   `-p uar` for kernel gates, and add the deps only at Stage 8, not Stage 6.
10. **Session lifetime** (the reason the lock comes first). A window holding a store for minutes is
    the change that makes today's no-lock design actually dangerous — §10's ordering is right, and
    Stage 8's spike should still be one-shot so the lock is proven before a session needs it.

**Hard dependencies between stages.**

```
locking ──→ session (later)          uniqueness ──→ stable visual identity
   └──→ spike is safe on a store          └──→ UI rows can be keyed by a unique value
projection ──→ spike                     workspace ──→ spike (kernel must stay at 2 deps)
   (a renderer fed character widths       assets ──→ §12's image proof
    is a terminal wearing a GPU)          (the spike renders a placeholder until then)
```

Nothing in Stages 2-7 needs a GPU, and nothing in Stage 8 needs a kernel change — which is the
test that the boundary in §9 is real rather than aspirational.

---

## Estimated size per stage

| Stage | Kernel files | New files | Rough Rust |
| --- | --- | --- | --- |
| 2 Locking | 4 | 1 + tests | 250 |
| 3 Uniqueness | 4 | tests | 300 |
| 4-5 Projection | 3 | 2 + tests | 450 (most of it the split itself) |
| 6 Workspace | 1 (`Cargo.toml`) | 1 crate skeleton | 60 |
| 8 GPU spike | 0 | ~6 in `uar-dvr` | 900-1 200 |
| 9 Assets | ~7 | ~3 | 400 + the format decision |

## Waiting for approval

§11 ends with "then wait for approval before making modifications". Nothing is staged and no `.rs`
file was opened for writing. Three things need your answer before Stage 2:

1. **`--json` compatibility** — add a `projection` field and leave `frame` untouched (recommended),
   or change `frame` and rewrite the padded-string assertions?
2. **SHA-256 location** — implement it in `crates/uar-dvr` and keep the kernel dependency-free
   (recommended), or add `sha2` to `uar-dvr`'s manifest?
3. **Unique vs erased/absent** — confirm both proposed semantics in §6's two decisions.

Stage 2 (locking) needs none of these answers and can start the moment you say so.
