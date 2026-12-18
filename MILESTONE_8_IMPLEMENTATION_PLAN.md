# Milestone 8 — Complete Runtime: implementation plan

**Status: read-only design, awaiting approval.** No source file was modified to produce this
document. Every claim below about existing code was read from the repository at the paths given,
and every count was produced by running the commands in §1.1.

Grounded in: `Milestone 8 Implementation Master Prompt` §10 items 1-10.

## 1. Current implementation inventory

### 1.1 Verified state of this build

| Gate | Result |
|---|---|
| `cargo fmt --check` | clean |
| `cargo clippy --all-targets -- -D warnings` | clean, no diagnostics |
| `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items` | clean |
| `cargo test` | 535 passed, 0 failed, 0 doc-tests |

Suite split: 349 unit, 53 `cli`, 11 `compile`, 21 `dependency`, 35 `execution`, 12 `experience`,
11 `image`, 26 `memory`, 17 `transaction`. `STATUS` reads `milestone 7/8`.

Live CLI behaviour checked this session (not inferred):

```
uar run examples/shop.uar add_stock sku=MUG-1 quantity=5 --as clerk --state <dir>
  state      0 object(s), 0 link(s)
  written    nothing: this call read, so it took no version
  notice     the plan writes product and this call found no instance to write to
```

That `written nothing` line is the whole of milestone 8's first problem: the plan is compiled, the
transaction bracket exists, the instructions exist, and nothing emits them.

### 1.2 Subsystems

| Directory | What exists | Key public items | Proven by |
|---|---|---|---|
| `src/identity/` | content-addressed symbols, instance ids, app version, collision-checked symbol table | `SymbolId`, `ObjId`, `AppVersion`, `IDENTITY_SCHEME`, `canonical`, `fingerprint` | `tests/compile.rs`, unit |
| `src/value/` | typed values, decimal, text bounds, enum, refs, missing | `Value`, `Type` | unit |
| `src/diagnostic/` | bands, locations, severities, one-doc-per-call contract | `Diagnostics`, `Loc`, `Key`, `code::ALL` | every suite's band audit |
| `src/definition/` | JSON surface, expression grammar + AST + parser, IR | `Expr`, `ExprKind`, `Path`, `BinOp`, `Func`, `ApplicationIr`, `OperationIr`, `ElementIr` | `tests/compile.rs`, unit |
| `src/compiler/` | lowering surface→IR, semantic check, type validate, dependency analyse, image (ISA, code, plan) | `Analysis`, `Reader`, `ExecutionImage`, `Plan`, `Op`, `Instr`, `Entry` | `tests/compile.rs`, `tests/image.rs` |
| `src/execution/` | interpreter, typed bytecode VM, registers, limits, traps, `Host` trait, `LiveState`, activation/report | `Runtime`, `Frame`, `Program`, `Word`, `Opcode`, `Trap`, `Kind`, `Cell`, `Repaint`, `Shows` | `tests/execution.rs` |
| `src/memory/` | journaled store, records, snapshots, checkpoints, integrity verify, schema audit, regions, indexes | `Store`, `StoreHeader`, `Record`, `Scope`, `Region`, `Authority`, `Durability`, `Schema` | `tests/memory.rs` |
| `src/transaction/` | transaction window, read set from trace, judge, commit, rollback, conflict codes | `Transaction`, `Marks`, `Kind`, `Error` | `tests/transaction.rs` |
| `src/dependency/` | graph, static closure, change/delta, schedule with recompute+paint projections, derived-answer cache | `DependencyGraph`, `Delta`, `Change`, `Schedule`, `Paint`, `Cache`, `Observer`, `Source`, `Subjects` | `tests/dependency.rs` |
| `src/experience/` | UI tree, bindings, layout/frame/diff, terminal renderer, `Site` | `Tree`, `Element`, `Frame`, `Ask`, `Site`, `paint::cell`, `paint::shows` | `tests/experience.rs` |
| `src/cli/` | 9 commands, arg parsing, exit codes, text+JSON duals | `CliError`, `Stopped`, `run`, `memory`, `ui`, `store_header` | `tests/cli.rs` |

### 1.3 The instruction set, exactly as built

`src/compiler/image/isa.rs` defines 27 ops; `src/execution/byte.rs:52-80` gives each a stable
`Opcode` tag 1-27, and `Opcode::of` is total by "the same closed set" invariant. Mnemonics:

```
ID.PIN                                    SEM.MATCH  SEM.DEMAND
MEM.ARG  MEM.LOAD  MEM.EDGE  MEM.COLUMN  MEM.SCAN
MEM.STORE  MEM.CREATE  MEM.DROP           GR.FOLLOW  GR.LINK  GR.UNLINK
LOG.CONST  LOG.NEG  LOG.NOT  LOG.BIN  LOG.CALL  LOG.AT
CAP.CHECK
TX.BEGIN  TX.GUARD  TX.RECOMPUTE  TX.VERIFY  TX.COMMIT
UI.RENDER
```

Five of these are **declared, implemented, executed by tests, and never emitted by the compiler**:
`MEM.STORE`, `MEM.CREATE`, `MEM.DROP`, `GR.LINK`, `GR.UNLINK` — see their own doc comments
(`src/compiler/image/isa.rs:119-131`, "Emitted once operation bodies exist"). The runtime half of
operation bodies is finished; the compiler half is absent.

Three dispatch walks are straight-line `for` loops with no branch capability:

| Site | Loop | Consequence |
|---|---|---|
| `src/execution/interp.rs:150-156` | `for instr in code` | interpreter cannot skip instructions |
| `src/execution/vm.rs:40-49` | `for (pc, word) in program.words().iter().enumerate()` | VM cannot jump, though `Program::word_at(pc)` already exists |
| `src/execution/byte.rs:333` | `for instr in code` | the register/shape simulation cannot see two paths |

`Program::build` is a checking pass that refuses a sequence "the compiler could not have produced"
with `Kind::StaleImage` — which is where branch-target validation belongs.

### 1.4 How a plan is assembled today

`src/compiler/image/plan.rs:105-213`, in this exact order, with the footprint and impact computed
from the **declaration**, never from behaviour:

```
ID.PIN(op)  →  [TX.BEGIN if command]  →  [CAP.CHECK]  →  per input: MEM.ARG, [SEM.DEMAND], SEM.MATCH
→  lower(precondition) , TX.GUARD
→  per declared read: MEM.SCAN(unit) | GR.FOLLOW(relation)
→  per output attributable by name: MEM.COLUMN(field)
→  impact.recompute: TX.RECOMPUTE(o)   (from graph.impact(changed(writes)))
→  impact.verify:    TX.VERIFY(o)
→  impact.render:    UI.RENDER(o)
→  [TX.COMMIT if command]
```

Then `footprint.gaps(ir, &impact.needs)` fires `UAR900 IMAGE_UNDECLARED_READ`, and `MAX_STEPS`
fires `UAR901`. Two facts follow: **the mutation body belongs between the guard/scans and the
impact tail** (writes must exist before recompute/verify/render/commit), and the impact set today
comes from declared `writes`, so a body can be verified against the declaration rather than
replacing it.

`MEM.COLUMN`'s attribution (`plan.rs:281-298`) is a name-matching heuristic used *because there is
no body to say where the value comes from*; bodies retire the need for it in command mode.

### 1.5 Persistence, as built

- `STORE_FORMAT: u32 = 2` (`src/memory/store.rs:115`) — one number covering journal + snapshot +
  record grammar, bumped 1→2 when `Frame::expects` was added. The comment is the repository's own
  precedent for how a bump must be justified and how the old store is refused, not half-read.
- `StoreHeader { format, app: SymbolId, version: AppVersion, identity_scheme: u32 }` (`store.rs:119`).
- `Frame { version: u64, expects: u64, records: Vec<Record> }` (`src/memory/journal.rs:103-113`),
  `MAX_FRAME = 4 MiB`.
- `Record { Create, Erase, Link, Unlink, Set, Unset }` (`src/memory/record.rs:173-197`), each mapped
  to a region by `Record::region()`.
- `Region::journaled()` = `[Object, Relationship, Transaction]` (`src/memory/region.rs:146-148`) and
  `Region::Transaction` is `Authoritative` + `Journaled` — **but no `Record` variant maps to it.**
  The journal is designed for a transaction-region fact that has never been written.
- Recovery, checkpoints, pruning fallback, checksum/digest and schema audit all exist and are
  pinned by 26 tests in `tests/memory.rs`.
- No `close`, `flush` or `shutdown` exists anywhere: a store is recovered, never closed.

### 1.6 Identity, as built — and what it makes easy or hard

`SymbolId` is `fingerprint(canonical(app, kind, name))` — FNV-1a over the **canonical path only**
(`src/identity/concept.rs:94-109`). Contents of a declaration are not part of its identity.

Two consequences that shape the whole phase ordering:

1. **Adding operation bodies changes no symbol.** Existing stores keep opening; no identity churn,
   no `IDENTITY_SCHEME` or `StoreHeader.app` movement. This is why 8A is cheap at the persistence
   layer.
2. **A rename does change symbols, and instances embed identity.** `ObjId::new(unit, seq)`
   (`src/execution/state.rs:162-166`) puts the *unit symbol* inside every instance id. A property
   rename touches one field symbol and leaves instances intact; a **unit rename would change every
   `ObjId` that ever existed for it**. §8E's "preserve existing instances during declared renames"
   is therefore achievable for properties/relation attributes and not achievable by rewriting for
   units — see risk R3.

Also: `AppVersion` parsing is strict by design (`src/identity/version.rs:1-7`), and `ir.format`
records the representation version (`ApplicationIr.format`).

### 1.7 Diagnostics, as built

Bands (`src/diagnostic/code.rs:8-22`): `UAR0xx` runtime, split `00x-02x` execution, `03x-04x`
memory, `05x` transaction, `06x` dependency, `07x` experience. **`08x` is unused and free.**
Compiler bands: `1xx` identity/surface, `2xx` semantic, `3xx` type, `4xx` constraints,
`5xx` operations, `6xx` experience declaration, `7xx` expression syntax, `8xx` dependency
analysis, `9xx` execution image. `code::ALL` plus one list per runtime owner, each audited by its
own suite: every reserved code must fire from a real decision, and no suite may report a code from
another engine.

Runtime execution verdicts already available to a body: `UAR013 GUARD_FAILED`, `UAR016 STATE_REFUSED`,
`UAR017 EFFECT_DENIED`, `UAR018 CONSTRAINT_VIOLATION`, `UAR020 PANIC`, plus `UAR001-003` limits.

### 1.8 CLI, as built

Commands (`src/cli/mod.rs:306`): `compile`, `dump`, `info`, `image`, `run`, `memory`, `ui`, `help`,
`status`. Options: `--json`, `--as`, `--engine`, `--max-steps/--max-depth/--max-rows/--max-impact`,
`--state`, `--view`, `--select`, `--width`, `--diff`. Exit 0 accepted / 1 rejected / 2 cannot-run,
with `--json` emitting exactly one document. Startup policy is duplicated:
`run.rs:301-303` and `ui.rs:281-283` each call `Store::check_against`, and `cli/mod.rs:648` builds
the expected `StoreHeader` from `memory::STORE_FORMAT` — the CLI knows the storage format number.

### 1.9 The example application

`examples/shop.uar` declares units `product`/`purchase`, relations, constraints
(`listed implies price > 0`, `wish_rank <= 10`, …), capabilities `shopper`/`clerk`/`owner`, views
`counter`/`price_tag`, and six operations: `list_products`, `product_detail` (queries),
`add_stock`, `price_product`, `record_purchase` (commands, `writes: ["unit:product"]` etc.),
`retire_product`. `"idempotent": false/true` is declared on operations and **read by no decision**
— it appears only in `surface.rs:231`, `lower.rs:546` and `ir.rs:343`.

Against §7's demonstration, one operation is **missing**: the demo starts "Create a product", and
`shop.uar` declares no create operation. It also needs an oversell refusal that the present
declarations do not produce (steps 4-6: sell past remaining inventory, verify refusal, verify stock
stays 13).

## 2. Missing functionality, mapped to the master prompt

| Prompt clause | State | Evidence | Phase |
|---|---|---|---|
| §2 "Execute its own business operations" | absent | `written nothing`; five ops never emitted | 8A |
| §8A.1 local values | absent | no statement AST; `ExprKind` has 6 variants, all total + side-effect-free | 8A |
| §8A.1 object creation / writes / relations | runtime only | `Host::create/write/erase/connect/disconnect` exist; `Frame::create/link/unlink` exist | 8A |
| §8A.1 conditional execution | absent | no branch op; three straight-line loops | 8A |
| §8A.1 explicit refusal | partial | `TX.GUARD` refuses a precondition, not an author statement | 8A |
| §8A.1 return values | heuristic | `output_field()` matches names because no body exists | 8A |
| §8A.3 body ⊆ declared footprint | absent | footprint is checked *at runtime* (`UAR017`), never statically | 8A |
| §8A.4 control-flow instruction | absent | §1.3 | 8A |
| §3.B Optimization stage | absent | no `optimize` module; pipeline stops at `code::lower` | 8B |
| §3.F idempotent operation handling | decorative | §1.9; `ir.rs:341-343` promises a key "which the transaction engine will store" | 8C |
| §3.I application loading / startup | in CLI, duplicated | §1.8 | 8D |
| §3.I graceful shutdown | absent | no close/flush/shutdown in `src/` | 8D |
| §3.I activation | per-invocation | `Request`/`Runtime::invoke`; no session | 8D |
| §3.I version evolution | refuses | `UAR035`, no alias support anywhere in `src/` | 8E |
| §8F destructive-op distinction | mostly absent | no store-destroying command exists; instance deletion has no dedicated authorisation path | 8F |
| §8F retention policy | mechanism only | pruning works (`tests/memory.rs`), no authority decision | 8F |
| §6 milestone-7 bullet "interaction handling" | declared, not dispatched | `ElementIr.operation: Option<SymbolId>`, "Interactions never write state directly" (`ir.rs:418-419`) — nothing invokes it | 8G |
| §8G performance testing | absent | no `benches/`, no measurement tests | 8G |

Found in the repository, **not listed** in the prompt:

1. `Region::Transaction` is journaled with zero record kinds (§1.5) — 8C's natural home.
2. Writes are **focus-bound**: `Frame::store` uses `require_instance` → `self.focus`
   (`call.rs:717-718, 972-984`). `MEM.CREATE` returns a value; nothing can make that new instance
   what the plan "stands on". A body that creates then fills a row is inexpressible without one new
   instruction. This is the single most consequential finding in §1.3-1.4.
3. Path roots are resolved in two places that must both learn body variables:
   `compiler/check/resolution.rs:48-65` (`this`, `_input`, unit names) and
   `compiler/check/operations.rs:202-208` (`path_is_declared`).
4. No fingerprint of definition *content* exists (§1.6): renames are caught by `UAR035`, but a
   behaviour change that keeps every name is invisible at startup. Risk R6.
5. `MAX_STEPS` bounds one plan (`plan.rs:191-200`); bodies consume it. Needs measurement, not a guess.
6. `shop.uar` cannot perform §7's first step (§1.9).
7. The §7 demo needs an inventory constraint that refuses overselling; the current declarations
   guard `quantity >= 1` only.

## 3. Existing subsystem dependency map

Edges as built, downward-only:

```
cli → { definition, compiler, execution, memory, transaction, dependency, experience, diagnostic, identity, value }
experience → execution (answer types only: Cell, Repaint, Shows) + definition::ir + diagnostic + identity + value
execution → compiler::image (Op, Instr, Plan) + definition::ir + dependency + diagnostic + identity + value
memory → execution::Host (implements it) + dependency (asks what a write reached) + definition::ir + …
transaction → memory + execution::Trace (one-way conversion into a read set)
dependency → definition::ir + diagnostic + identity + value      (never memory, never execution)
compiler → definition (surface, expression, ir) + diagnostic + identity + value
definition → identity + value                                    (never compiler)
```

Invariants the later phases must not break:

- **No second model of what-depends-on-what.** `experience` and `cli` receive rows decided by
  `dependency`; nothing outside `dependency` walks the graph.
- **Execution knows a `Host` and nothing else**; `Host` has no `commit`, permanently.
- **`transaction` alone decides whether a write set becomes state.**
- **Derived artifacts are rebuilt, not trusted from disk**: no `encode` in `dependency::Cache`,
  `src/experience/`, or `execution::Program`.

Proposed new subsystem and its edges:

```
lifecycle → { memory, transaction, identity, definition, compiler, diagnostic, value }
cli → lifecycle (and keeps its existing read-only uses)
```

`lifecycle` must **not** import `execution` or `experience`: it decides whether a store may be
opened at which version, and hands the CLI an activated definition — the activation itself stays
where it is today. It sits beside `cli`, above `memory`, and the direction is one-way: `memory`
never learns that a lifecycle engine exists, exactly as it never learned about `transaction`'s
verdict vocabulary. This keeps the rule that already governs the tree: a lower engine may be asked,
never told.

## 4. Phase technical designs

### 4.1 Phase 8A — Application logic and operation bodies

**Problem being solved.** An operation declares a footprint and a guard but no behaviour, so no plan
mutates and the runtime cannot demonstrate the thing it was built for (§1.1's `written nothing`).

**Existing code involved.** `definition/surface.rs` (operation wire, expression strings),
`definition/expression.rs` (one parser, one AST), `definition/ir.rs:327-345` (`OperationIr`, no
body), `compiler/lower.rs` (surface→IR), `compiler/check/{resolution,operations}.rs` (path roots
`this`/`_input`, `path_is_declared`), `compiler/image/plan.rs:105-213` (the assembly order in §1.4),
`compiler/image/code.rs` (`lower`), `compiler/image/isa.rs` (`Op`), `execution/byte.rs`
(`Opcode`, `Program::build`), `execution/interp.rs`, `execution/vm.rs`, `execution/call.rs`
(`Frame::{store, create, drop_object, link, unlink, require_instance}` — all built, all footprint-
and capability-checked), `memory`/`transaction` (staging and commit, already proven).

**Architectural reason.** Everything below the compiler already works, so 8A is a front-end and
middle-end phase: *add a statement language, emit the five instructions that already exist, and add
the smallest control-flow and locality machinery the ISA lacks.* Statements are not expressions:
`Expr` is total and side-effect-free, and that property is what makes the dependency engine sound
(`expression.rs:1-26` says so explicitly). Mixing effects into `ExprKind` would let a derived
property write state, so the body gets its own AST and `Expr` is reused only for the value parts.

**Design decisions (the ones needing approval are marked ◆).**

**D1 — surface shape.** Bodies are structured JSON objects, not a new text grammar:

```json
"body": [
  { "find": "p", "in": "product", "where": "product.sku == _input.sku" },
  { "if": "p == null", "then": [ { "refuse": "no product with that sku" } ] },
  { "set": "p.stock", "to": "p.stock + _input.quantity" },
  { "return": ["stock"] }
]
```

Each element's byte offset is reportable, unknown keys are already refused by
`SURFACE_UNKNOWN_FIELD` (`UAR101`), and every condition/right-hand side is an ordinary expression
parsed by the existing parser — so no second grammar is introduced, which is the argument
`expression.rs:3-10` makes for having one. A single multi-line script string was rejected: it
needs a statement lexer, loses per-statement spans against the JSON document, and cannot nest
`if`/`then` as naturally as JSON already does.

**D2 — AST.** New `src/definition/statement.rs`, mirroring `expression.rs`'s conventions
(`Span`, `ExprError`-shaped failures, one `parse`/validate entry):

```rust
pub struct Stmt { pub kind: StmtKind, pub span: Span }
pub enum StmtKind {
    Let { name: Box<str>, value: Expr },
    Find { name: Box<str>, effect: SymbolId, predicate: Option<Expr> },   // binds one instance or a set
    Create { name: Box<str>, unit: SymbolId },
    Set { target: Path, value: Expr },
    Unset { target: Path },
    Erase { name: Box<str> },
    Link { relation: SymbolId, from: Path, to: Path },
    Unlink { relation: SymbolId, from: Path, to: Path },
    If { cond: Expr, then: Vec<Stmt>, otherwise: Vec<Stmt> },
    Refuse { reason: Box<str> },
    Return { outputs: Vec<(Box<str>, Expr)> },
}
```

`OperationIr` gains `pub body: Vec<Stmt>` (`#[serde(default)]` on the wire, so every existing
document still compiles — this is what keeps 535 tests meaningful while 8A lands).

**D3 ◆ — locality and focus: two new value instructions plus `MEM.STAND`.** The runtime's writes are
focus-bound (§2 finding 2): `Frame::store` resolves the instance from `self.focus`, and no existing
instruction can make a freshly created instance the thing the plan stands on. Three options were
considered:

| Option | Verdict |
|---|---|
| Change `MEM.STORE`/`MEM.DROP` to pop their object | Rejected: breaks an established interface (§3), and rewrites the hand-built sequences in `tests/execution.rs`, `tests/dependency.rs`, `tests/experience.rs`, `tests/transaction.rs` — precisely the tests that already prove those instructions' semantics |
| Sequences of `STAND` only, no locals | Rejected: a body needs two objects in scope at once (`link purchase → product`), and repeated `STAND` churn makes the focus hard to reason about across branches |
| **Add `LOG.BIND`/`LOG.LOCAL` (named activation slots) and `MEM.STAND`** | **Recommended**: purely additive; locals live in `Region::Temporary` (`Transient`, execution-owned — already declared so), `GR.LINK`/`GR.UNLINK`/`MEM.DROP` stay value-bound and unchanged, and `MEM.STORE` keeps meaning "write the instance this plan stands on" |

New ops, tags 28-32:

```rust
Op::Bind(SymbolId)   // LOG.BIND    pop value, name it as an activation local
Op::Local(SymbolId)  // LOG.LOCAL   push a local's value
Op::Stand(SymbolId)  // MEM.STAND   pop a ref, check its unit, make it the focus
Op::Branch { to_else: u16, to_end: u16 }  // LOG.BRANCH  D4
Op::Refuse(Value)    // LOG.REFUSE  trap Kind::GuardFailed with the author's reason
```

`LOG.BRANCH` needs **no new word bytes**: the layout at `byte.rs:28-36` already carries a `u16`
`dst` field, and a branch produces no value, so the target reuses that field (both targets fit
`MAX_STEPS`, which bounds a plan today).

**D4 ◆ — control flow is structured, not free jumps.** `if` compiles to
`LOG.BRANCH { to_else, to_end }` with patching done in `lower_body` (it knows both arm lengths by
construction), and the rule §8A.1's "no arbitrary loops or recursion" is enforced *structurally*:
there is no backward target in the language, so no loop exists to bound. `Program::build` — which
already simulates the operand stack and refuses a sequence the compiler could not have produced —
gains a join check: **both arms must leave the same stack depth, the same shapes, and the same
focus**, else `Kind::StaleImage`. That reuses the invariant the VM already exists to enforce rather
than adding a new checker. Iteration stays where it belongs today: set-valued instructions
(`MEM.SCAN`, `MEM.COLUMN`, `GR.FOLLOW`) and the closed `Func` aggregate set, so "add 20 units" is
one write over one instance and bulk work is a column projection, not a loop.

**D5 — explicit refusal.** `LOG.REFUSE` traps as `GuardFailed` (`UAR013`) with the author's message,
carried through the operand pool exactly as `Op::Constant(Value)` already is. No new runtime code:
one code may fire from two decisions when the `Loc` distinguishes them, and inventing `UAR019` to
separate an author's refusal from a declared precondition would be filling a number (§5: "do not
invent refusals").

**D6 — return values.** `return` lowers to `LOG.BIND(output_field_id)` per declared output, so the
receipt names come from the body instead of from `output_field()`'s name heuristic
(`plan.rs:281-298`). **Query mode is untouched** — a query has no body, its whole contract remains
"the reads plus the columns", and the heuristic stays correct there. Commands with declared outputs
and a body that does not bind them are refused statically (new `UAR510`).

**D7 — where the body is emitted.** In `plans()`, immediately after the declared-read scans and
before the impact tail:

```
PIN, [BEGIN], [CHECK], args, [precondition + GUARD], declared reads
  → body (creates, stands, sets, links, ifs, refuses, returns)
  → impact.recompute, impact.verify, impact.render, [COMMIT]
```

The impact set keeps coming from **declared** `writes` (§1.4): the declaration stays the promise,
the body is what must live inside it. That ordering is also what makes 8A observable in the existing
report lines — `columns`, `repaint`, `cost` — without touching `dependency` or `experience`.

**D8 — static validation (8A.3), and where its codes belong.** Extension points are named in §2:
`resolution.rs` learns body-local roots beside `this`/`_input`; `operations.rs::path_is_declared`
becomes the single place a body's read is checked against the footprint; a new
`compiler/check/bodies.rs` walks `Vec<Stmt>` for write targets and branch legality.

Three new codes, **all compiler bands, none in `UAR08x`** — a body's failure is a rejected
definition, and §5's "runtime sub-band only" cannot host a definition refusal without breaking the
one-owner-per-band rule in `code.rs:8-22`:

| Code | Fires when |
|---|---|
| `UAR506 OPERATION_BODY_OUTSIDE_FOOTPRINT` | body writes a unit/relation the operation did not declare (static counterpart of runtime `UAR017`) |
| `UAR507 OPERATION_BODY_UNDECLARED_READ` | body reads outside `reads` (fires earlier than `UAR900`, with the author's text) |
| `UAR508 OPERATION_MUTATES_WITHOUT_BODY` | **warning**: a command declares writes and has no body — today's entire example set; warning now so 8A can land without orphaning existing fixtures |
| `UAR510 OPERATION_OUTPUT_UNBOUND` | command declares an output its body never returns |

**Execution semantics.** A body runs inside the same activation, on the same machine the caller
chose (`--engine`), charged the same way (`frame.spend` before each instruction, so both machines
keep agreeing on cost — `vm.rs:45-47`). Writes stage through `Host` exactly as the runtime tests
already drive them; nothing about commit, `expects`, or the read set changes.

**Security and consistency implications.** Every mutation path is the one the interpreter already
guards: `Frame::create` checks `may(Effect::Unit)` before minting, `store` checks the declared
property, required-ness, and the type, `link` checks cardinality, `drop_object` refuses `restrict`.
8A therefore adds **no new authority**; it removes the ability to claim a footprint the code
honours. `D8`'s static checks mean an attempt to exceed a footprint is a compile refusal rather
than a runtime trap — strictly stronger than today. Determinism is preserved by construction: no
loops, no `now()`, no randomness, no ambient input (`expression.rs:17-22`).

**Files expected to change.** `definition/surface.rs`, new `definition/statement.rs`,
`definition/ir.rs`, `compiler/lower.rs`, `compiler/check/mod.rs` + `check/resolution.rs` +
`check/operations.rs` + new `check/bodies.rs`, `compiler/image/isa.rs`, `compiler/image/code.rs`,
`compiler/image/plan.rs`, `execution/byte.rs`, `execution/interp.rs`, `execution/vm.rs`,
`execution/call.rs` (locals + focus handling + `LOG.*` dispatch), `diagnostic/code.rs`,
`examples/shop.uar`, `tests/compile.rs`, `tests/image.rs`, `tests/execution.rs`,
`tests/dependency.rs`, `tests/experience.rs`, `tests/transaction.rs`, `tests/cli.rs`, `src/lib.rs`.

**Test plan.**
- Unit: statement parser per statement kind (and one malformed element reporting an offset);
  `lower_body` instruction sequences for a create-then-fill, a guarded refusal, an if/else with
  unequal arm shapes refused; `Program::build` refusing an out-of-range or shape-mismatched branch;
  footprint static checks firing `UAR506/507/508/510`.
- Integration (`tests/execution.rs`): bodies produce the *same* instruction sequences the existing
  hand-built tests assemble — each hand-built test gains a companion assertion rather than being
  deleted (§6: do not weaken tests).
- Integration (`tests/cli.rs` + real CLI, per §8A.6): the eight-step Shop flow, CLI-driven only.
- Failure: unauthorised op (`--as shopper` on `add_stock`) → exit 1, log byte-identical; missing
  argument; oversell refused by a declared constraint; write outside footprint now refused at
  compile time with `UAR506`.

**Acceptance criteria.** The §8A.6 sequence run as eight real commands (§8 matrix, row 8A).

**Risks and alternatives.** `MEM.STAND`/locals are the one place 8A touches the machine, so both
dispatch loops and the builder change together; mitigated by the existing cross-engine agreement
tests (`agree(...)` in `tests/execution.rs`, `one_plan_answers_identically_on_the_durable_and_the_
transient_host`). Bodies consume `MAX_STEPS` — measure in 8G and raise it deliberately, not by
default. Adding a create operation and an inventory constraint to `shop.uar` changes `uar info`
counts, which several `tests/cli.rs` assertions pin.

### 4.2 Phase 8B — Compiler optimization

**Problem.** §3.B's pipeline names Optimization between Dependency Analysis and Execution Image; no
milestone built it, and bodies make redundancy possible for the first time.

**Existing code.** `compiler/image/plan.rs` (produces `Vec<Instr>` per plan),
`compiler/image/code.rs::lower`, `compiler/image/mod.rs` (`Entry`, `Plan`, `MAX_STEPS`),
`image/isa.rs` (`Op::family`), `value` arithmetic (the single evaluation routine).

**Architectural reason.** Folding must not create a second evaluator: constant folding calls
`value`'s own arithmetic, the same code the interpreter runs, so a folded `3` is the value `1+2`
would have produced — an expression evaluated twice is two chances to disagree, and this avoids the
second evaluation entirely.

**Design.** New `src/compiler/image/optimize.rs`, a pass over `Vec<Instr>` run at the end of
`plans()` and after `entries()` build, reporting how many instructions it removed so `uar image`
can say so. Effect-aware rules, in this order:

1. **Fold** `LOG.CONST, LOG.CONST, LOG.BIN` → `LOG.CONST` only when the trial evaluation succeeds.
   Never fold `Div`/`Mod` where the divisor may be zero, and never fold a decimal whose scale would
   exceed its declaration — `SCALE_EXCEEDED`/`UAR015` must still fire where they would have. The
   surviving instruction keeps the *first* operand's `Loc`, so a later report still resolves to text.
2. **Never remove** anything that names a declared effect (`MEM.SCAN`, `GR.FOLLOW`), a capability, a
   transaction or interface instruction (`CAP.CHECK`, `TX.*`, `UI.RENDER`), or `ID.PIN` (the identity
   closure the runtime validates against `UAR000`). A scan feeds the footprint promise and the
   `columns … answered nothing` report line.
3. **Dead locals**: drop `LOG.BIND` whose name is never read by a later `LOG.LOCAL`/target, and drop
   a `LOG.CONST` whose value is immediately discarded.
4. **Duplicate `ID.PIN`** collapsed (the closure is a set).
5. **Identity-preserving only**: no reordering across `TX.*`, because `dependency::schedule` order is
   load-bearing (§1.4), and no jump-target shortening that would invalidate `LOG.BRANCH` offsets
   unless the pass patches them in the same pass.

**Interfaces.** `pub(super) fn pass(ir: &ApplicationIr, code: &mut Vec<Instr>, removed: &mut usize)`.
CLI: `--no-optimize` on `run`/`image` for equivalence testing and measurement baselines.

**Files.** new `compiler/image/optimize.rs`; `compiler/image/mod.rs`, `compiler/image/plan.rs`,
`compiler/image/entries` path, `cli/mod.rs` (flag), `cli/run.rs`/`image` report lines, tests.

**Test plan.** Unit: one test per rule, plus one per *refusal* to optimize (the interesting cases).
Integration: for every example document and every fixture, run the same calls with and without the
pass and assert identical `Outcome` report fields except `steps`; `tests/image.rs` gains an
optimized/unoptimized pair for one plan. Band audit unaffected (no new codes).

**Acceptance.** `cargo test` green with the equivalence property present, and `uar image` reporting
the pass's effect.

**Risks and alternatives.** Reported `cost N step(s)` changes, so tests that pin exact counts move —
which is why 8B lands *after* 8A's churn, not with it. Honest expectation: today's programs are
short, so the measurable win is near zero; the value is the promised stage plus a baseline for 8G,
and the plan does not claim performance improvement (§8B forbids it without measurements).

### 4.3 Phase 8C — Idempotent operation handling

**Problem.** `idempotent` is declared and ignored (§1.9), so a retried command duplicates an effect —
precisely the failure the field exists to prevent.

**Existing code.** `memory/record.rs` (`Record`, `Scope`, `region()`), `memory/journal.rs` (`Frame`,
append, replay, `MAX_FRAME`), `memory/store.rs` (`STORE_FORMAT` + its bump precedent, `Indexes`
rebuilt on replay), `transaction/tx.rs` (`judge`, `commit`, its atomicity comments), `cli/run.rs`.

**Architectural reason.** Idempotency must be a *fact in the log*, not a cache: §8C bans a
non-atomic in-memory cache, and `Region::Transaction` is already declared `Authoritative` +
`Journaled` with no occupant (§1.5). Giving that region its first record kind makes the guarantee
survive a crash by construction rather than by a new mechanism.

**Design.**

```rust
Record::Executed { key: Box<[u8]>, operation: SymbolId, outputs: Vec<(SymbolId, Value)> }
// Record::region() → Region::Transaction   (first occupant)
```

- Written as the **first record of the frame**, so record order stays canonical and the digest covers
  it like any other fact.
- `Store` keeps a key index (replayed, not persisted) — the index is derived, the keys are
  authoritative, exactly the `memory::Indexes` split already documented.
- Replay of a known key with the same operation and arguments **returns the stored outputs, takes no
  version, and writes no byte**; the test asserts the file is byte-identical afterwards.
- Same key, different operation or arguments → `TX_IDEMPOTENCY_CONFLICT = UAR055` (transaction band:
  the verdict is a commit decision, so it belongs with `UAR050-054`, not in `08x`).
- CLI: `uar run --key <text>`; valid only for a command whose IR declares `idempotent: true` and only
  with `--state` (durability is what makes replay possible). `--key` without `--state` or on a
  non-idempotent op → exit 2.
- **`STORE_FORMAT` 2 → 3**, justified in the same voice as the 1→2 bump (`store.rs:110-114`): an
  optional length-prefixed field changes the frame grammar, so a version-2 reader would report
  damage as a graph. Old prototype stores are refused as unsupported, and the existing
  unsupported-format test moves to the new number.

**Files.** `memory/record.rs`, `memory/journal.rs`, `memory/store.rs` (format + index),
`memory/mod.rs` (region occupancy note), `transaction/tx.rs`, `diagnostic/code.rs`, `cli/mod.rs` +
`cli/run.rs`, `examples/shop.uar` (`record_purchase` already declares `idempotent: true`),
`tests/memory.rs`, `tests/transaction.rs`, `tests/cli.rs`.

**Test plan (the five §8C cases).** Repeated identical request → replay, no second effect; duplicate
after restart → same verdict, proving the log is the source of truth; concurrent duplicates → two
handles, one commits, other replays or `UAR055`; failed transaction → no key recorded (a call that
trapped never reaches the file); crash around commit → torn tail dropped, key intact, replay
identical. Plus the band audit for `UAR055`, and a `Record::region()` totality test proving
`Region::Transaction` now has an occupant.

**Acceptance.** `uar run … --key R-7` twice prints the same receipt with `replayed: true` on the
second call and `version` unmoved, and `uar memory` shows exactly one transaction for it.

**Risks and alternatives.** The format bump orphans existing demo directories (acceptable
pre-release; §6). Key retention is unbounded until 8F's policy prunes it — cross-referenced, not
ignored. An alternative "store keys in a sidecar file" was rejected: two sources of truth for one
fact, which is what §3 of the master prompt forbids architecturally.

### 4.4 Phase 8D — Lifecycle engine

**Problem.** Startup policy lives in the CLI twice (§1.8), shutdown does not exist, and activation
has no owner.

**Existing code.** `cli/mod.rs::store_header`, `cli/run.rs:290-310`, `cli/ui.rs:270-290`,
`memory/store.rs` (`Store::open`, `check`, `check_against`, `StoreHeader`), `memory/schema.rs`,
`identity/version.rs`, `compiler` (image build), `execution/call.rs` (the abort clone discussed at
`store.rs:562-568` and `call.rs:21-23`).

**Architectural reason.** Startup is a *decision*, and a decision needs one owner that may consult
several engines without being consulted by them (§3's "asked, never told"). Placing it beside `cli`
and above `memory` lets `run`, `ui` and `memory` report the same verdict, which is the same reason
`transaction` — not an instruction — owns commit.

**Design.** New `src/lifecycle/`:

```rust
pub enum Verdict { Fresh, Current, Migrate { from: AppVersion, to: AppVersion }, Refused(Error) }
pub fn startup(ir: &ApplicationIr, dir: &Path, allow_migration: bool) -> Result<Opened, Error>;
pub fn classify(header: &StoreHeader, replayed: AppVersion, ir: &ApplicationIr) -> Verdict;
pub fn shutdown(store: &Store) -> Report;          // flush + audit, never a recovery precondition
pub struct Opened { store: Store, recovered: Recovered, verdict: Verdict, snapshot: SnapshotPolicy }
```

Modules: `mod.rs`, `startup.rs`, `activation.rs`, `shutdown.rs`, `alias.rs` (8E), `error.rs`
mirroring `dependency::error`'s shape, since a lifecycle fault arrives before an activation exists.

- Absorbs header construction and format knowledge; **`cli::store_header` is deleted** and no CLI
  file names `STORE_FORMAT` any more.
- `classify` covers §8D's six conditions; `Migrate` is produced only when a declared migration
  exists for that exact version pair (8E), otherwise it is `Refused(UAR035)` — preserving today's
  behaviour for undeclared change, as §5 requires.
- **Snapshot policy: keep the abort-path clone**, and say why in the module header — the clone is
  what makes `UAR020` panic isolation resumable, and removing it needs record-level undo in
  `LiveState`, trading a proven guarantee for a smaller allocation. §9.9 forbids that trade. The
  deliverable is a named policy plus a measurement in 8G, not a removal. (Alternative recorded in
  R4.)
- **Shutdown**: flush + verify + a report line. No shutdown record may become a precondition of
  recovery — a killed process must reopen identically, which is the invariant 26 memory tests
  defend. A marker is an event, never a requirement.
- New codes: `UAR080 LIF_FORMAT_UNMIGRATABLE`, `UAR081 LIF_ALIAS_AMBIGUOUS`,
  `UAR082 LIF_RENAME_UNSUPPORTED`, `UAR083 LIF_MIGRATION_INCOMPLETE`.
- CLI rewiring: `run`, `ui`, `memory` all call `lifecycle::startup`; `--json` gains
  `"lifecycle": { "verdict": "current" | "fresh" | "migrated" | "refused", … }`.

**Files.** new `src/lifecycle/*`; `lib.rs` (module map row `lifecycle | Lifecycle and Safety Engine |
8`, a direction paragraph, the gap paragraph, `STATUS`); `cli/mod.rs`, `cli/run.rs`, `cli/ui.rs`,
`cli/memory.rs`; `diagnostic/code.rs`; new `tests/lifecycle.rs`; `tests/cli.rs`.

**Test plan.** Unit: `classify` × six conditions; `shutdown` reporting a store that then recovers the
same version. Integration: `tests/lifecycle.rs` drives real directories through the CLI for fresh,
current, refused-foreign, refused-scheme, refused-version, and the band audit (every `UAR08x` fires
from a real decision; no other suite reports one). Failure: two commands reaching the same verdict
with the same words (`run` and `ui` disagreeing is the failure this phase exists to prevent).

**Acceptance.** `grep STORE_FORMAT src/cli/` returns nothing, all three state-touching commands print
one verdict vocabulary, and `cargo test` grows `tests/lifecycle.rs` without shrinking anything.

**Risks.** Moving startup can silently change which condition wins (e.g. a foreign app in a store
whose format is also wrong). Mitigation: an ordered-condition test table, one row per pair, written
before the move.

### 4.5 Phase 8E — Definition-declared version migration

**Problem.** A rename invalidates persisted identity (§1.6), and today the store simply refuses.

**Existing code.** `identity/{concept,instance,version}.rs`, `memory/store.rs` (`StoreHeader.version`,
`check`, `check_against`), `memory/record.rs` + `Scope`, `transaction/tx.rs`, `lifecycle` (8D),
`definition/surface.rs` + `compiler/check` for the new declaration, `diagnostic/code.rs`.

**Architectural reason ◆.** A migration is a **change of belief about the same facts**, so it belongs
in the log rather than in the bytes above it. Chosen design: the header keeps saying where the store
was created, and the store's *effective* version becomes a replayed fact — an appended
`Record::Upgraded { from, to }` in `Region::Transaction`. Consequences, all desirable:

- no header rewrite, therefore **no window in which a store is half-migrated**;
- the migration rides one `Transaction`, so `expects` chaining, two-writer detection, digests and
  recovery all apply to it unchanged (§8E's "do not modify store bytes directly" is satisfied
  literally);
- a failed migration leaves the file byte-identical because nothing was appended;
- `check_against` compares the replayed version, so re-running an old definition against a migrated
  store refuses — a new negative test this design gives for free.

**Design.** Surface block, lowered into a new `src/definition/migration.rs`:

```json
"migrations": [
  { "from": "1.0.0", "to": "1.1.0",
    "renames": [ { "from": "product.stock", "to": "product.stock_on_hand" } ] }
]
```

- `lifecycle/alias.rs`: `AliasTable` keyed `(app: SymbolId, from: AppVersion, to: AppVersion)`,
  resolved both directions, refusing `UAR081` on ambiguity (two sources to one target, a chain that
  forks, a rename onto a live symbol) and `UAR082` when a rename crosses a kind boundary.
- Rewriting a rename inside one transaction: for every instance holding the old field,
  `Unset(old_field)` + `Set(new_field, same value)` records. Because renames preserve the *value* and
  only move the key, `Record::presumes()` and the fold's existence checks keep working unchanged.
- **◆ Scope limit:** property and relation-attribute renames, plus view/element renames (presentation
  only, no state effect). **Unit renames are refused with `UAR082`**, because `ObjId` embeds the unit
  symbol (§1.6) and preserving instances would require minting new identities and a mapping table —
  a different design, not a smaller one. §8E's "preserve existing instances during declared renames"
  is therefore honoured for the case in its own example (`product.stock` → `product.stock_on_hand`)
  and narrowed for the case it does not mention. Recorded as R3; needs your call.
- **Type changes are refused in 8E** (`UAR082` with a distinct reason): `decimal(2)` → `int` can be
  lossy, and UAR refuses silent coercion (`SCALE_EXCEEDED`, `MEM_TYPE_REFUSED` are the precedents).
  A future retype migration needs an author-supplied conversion expression, i.e. bodies first — which
  this phase will have shipped.
- Repeated migration: after `Upgraded`, `classify` returns `Current`, so a second attempt is a no-op
  and writes nothing.
- `uar memory` reports `created at 1.0.0, migrated to 1.1.0 by 1 transaction`, and `--json` carries
  the migration frame.

**Files.** `definition/surface.rs`, new `definition/migration.rs`, `definition/ir.rs`,
`compiler/lower.rs`, new `compiler/check/migrations.rs`, `lifecycle/{startup,alias,error}.rs`,
`memory/record.rs` (`Upgraded`), `memory/store.rs` (effective version), `transaction/tx.rs`
(migration entry point), `diagnostic/code.rs`, new `examples/shop_v2.uar`, `tests/lifecycle.rs`,
`tests/memory.rs`, `tests/cli.rs`.

**Test plan (the seven §8E cases).** Declared rename succeeds and values survive; undeclared rename
still `UAR035`; ambiguous alias `UAR081`; incompatible (unit rename / retype) `UAR082`; failed
migration leaves the store byte-identical (compared by digest); restart after migration recovers the
migrated state; repeated migration is a no-op writing nothing. Plus: old definition against migrated
store refuses.

**Acceptance.** §7's Version-2 and negative-proof steps, driven by the CLI against real directories.

**Risks.** `shop_v2.uar` must carry identical bodies to `shop.uar` or the demo proves a rename and a
behaviour change at once; mitigated by keeping v2 = v1 + rename + migration + version bump, and by a
test asserting the compiled plans of the two differ *only* in the renamed symbols.

### 4.6 Phase 8F — Safety policy completion

**Problem.** Most safety guarantees exist and are unnamed; two genuine gaps remain.

**Existing code.** `execution/limits.rs`, `execution/call.rs` (`may`, `denied`, `check_declared`),
`diagnostic/code.rs`, `memory/journal.rs` (`probing… never repairs`), `memory/store.rs` (pruning,
checkpoints), `transaction` (conflicts), 53 `tests/cli.rs` claims.

**Step 1 — audit, no rewriting.** A `Safety` section in `src/lib.rs` listing each guarantee → code →
test → file, at minimum: capability gating (`UAR012`), argument typing/required (`UAR010/011`),
guard/precondition (`UAR013`), constraint verification (`UAR018`), footprint enforced at write
(`UAR017`) and now at compile (`UAR506/507`), counted limits (`UAR001-003`), impact bound
(`UAR060`), panic isolation (`UAR020`), two-writer detection (`UAR050/051`), non-repairing probes,
caller-fault classification, and the exit-code contract. This satisfies §8F's "first audit" and
§7.11 (implemented vs proposed) without inventing code.

**Step 2 — gap 1, destructive paths.** Today there is **no CLI path that destroys a store** — the
only deletion is an operation's `MEM.DROP`, already capability- and footprint-bound, which is a
non-gap worth stating. What 8F adds is the distinction §8F asks for:

| Act | Authority | Confirmation |
|---|---|---|
| erase one instance | declared operation + capability + footprint | none (a business act) |
| remove a relationship | declared operation + capability | none |
| erase a store | `uar erase --state <dir> --confirm <app>` | required, and the app name must match what the header says |
| destroy persisted history | not offered in this build | — |

`--confirm` is not a capability because capabilities are *internal* to an application, and erasing a
store is external to it; the reason is recorded in the module doc so nobody later "fixes" it by
inventing a `cap:erase`. Mismatch → exit 1; missing flag → exit 2; a store that will not open is
refused rather than deleted (no erase-by-typo).

**Step 3 — gap 2, retention.** `lifecycle::retain(store, keep)` becomes the only pruning authority;
`uar memory --state <dir> --keep <n>` calls it. Guarantees: a fallback checkpoint plus enough log to
replay survives, so `pruning_keeps_a_fallback_and_leaves_a_store_that_recovers` stays true; a request
that would remove the last recovery point is refused; idempotency keys (8C) are retained at least as
long as the frames that produced them; a failed retain leaves the log usable (already the case for
`--keep`'s mechanism, now named).

**Files.** new `lifecycle/safety.rs` (erase + retain policy), `cli/mod.rs` (command list, flag
validation), new `cli/erase.rs`, `cli/memory.rs`, `src/lib.rs`, `tests/cli.rs`, `tests/lifecycle.rs`,
`tests/memory.rs`.

**Test plan.** `uar erase` without `--confirm` → exit 2; wrong name → exit 1 and the store intact;
correct → the directory's journal and snapshots gone, `uar memory` then reporting no store.
Retain: prunes to `keep` while recovery still reproduces the exact state; refuses to remove the last
fallback; keys survive their frames. No new diagnostic codes unless a refusal actually needs one
(`UAR084 LIF_RETENTION_REFUSES` is the only likely candidate, added only if the code path exists).

**Acceptance.** §8F's two gaps closed, and the audit table living in `lib.rs` where a reader of the
module map will meet it.

### 4.7 Phase 8G — Interaction and performance verification

**Problem.** A generated experience declares buttons that invoke operations (`ElementIr.operation`)
but nothing dispatches them, and no measurement exists.

**Existing code.** `experience/{tree,layout,paint}.rs`, `definition/ir.rs:408-432`,
`compiler/image/plan.rs:165-167` (`UI.RENDER`), `cli/ui.rs` (read-only by design, `ui.rs:45-49`),
`execution/limits.rs` (budgets are *work performed*), `cli/run.rs` report lines.

**Design — interaction.** `uar ui --state <dir> --view <name> --press <element> [--arg k=v]… [--as
<cap>]`: resolve the element, require `ElementKind::Button` with a declared `operation` (a field,
heading or a button naming a query is refused by name, exit 2), then run it through
**`lifecycle::startup` + the same activation path `uar run` uses** — so the required chain
(operation → capability → execution → transaction → commit → dependency → experience) is the only
path, and `ui` never mutates state except by committing a transaction. One frame is then painted
from the committed store, in the same process, with the repaint narrowed to the rows the write
reached. No keyboard loop: §8G makes it optional, and `Region::Experience` (`Rebuilt`) plus the
documented one-frame promise argue against adding durable focus — recorded so the decision is
visible rather than implied.

**Design — performance.** `tests/performance.rs`, asserting on **counts, not wall-clock**, because
`execution/limits.rs:10` already defines budgets as work performed and a CI clock is not a baseline:

| Area | Metric (already reported somewhere) | Claim to pin |
|---|---|---|
| parsing | bytes, declarations, `Loc`s | linear in file size on a generated large document |
| compiling | instructions per operation/entry | no blow-up when bodies are added (bound vs instruction count) |
| execution | `cost` steps/depth/rows | unchanged before/after 8B, except the folded delta |
| commit | records and bytes per frame | `MAX_FRAME` headroom proven on the largest test write set |
| recovery | frames/records replayed, checkpoint chosen | a checkpointed log replays strictly fewer records |
| dependency | `reached`, `scheduled`, `answered` | one cell write reaches its bindings only, never the unit |
| experience | drawn lines, columns, `shown` vs `total` | a narrowed repaint draws ≤ its rows + 3 |
| migration | records rewritten | linear in instances of the renamed property |

Timings are printed under `--nocapture` and **never asserted**. `benches/` is deliberately not added:
`cargo bench` needs either nightly harness config or criterion, and §3 says avoid dependencies.

**Files.** `cli/ui.rs`, `cli/mod.rs`, `experience/` (element → operation lookup already present),
new `tests/performance.rs`, `tests/cli.rs`, `tests/experience.rs`.

**Test plan.** `a_press_writes_only_through_a_commit` (store digest unchanged on a refused press,
version +1 and rows changed on an accepted one); `a_press_without_the_capability_refuses`; press on a
non-button element refused by name; the eight metrics above as bounds.

**Acceptance.** The §7 demonstration ends with a press that changes inventory and repaints the row,
plus a `cargo test --test performance` report a reader can check.

## 5. Exact proposed source-file changes

| File | Change | Phase |
|---|---|---|
| `src/definition/statement.rs` | **new** — statement AST + parser + spans | 8A |
| `src/definition/surface.rs` | `body`, later `migrations`, `#[serde(default)]` | 8A/8E |
| `src/definition/ir.rs` | `OperationIr.body`, `MigrationIr` link | 8A/8E |
| `src/definition/migration.rs` | **new** — migration declaration AST | 8E |
| `src/compiler/lower.rs` | wire→AST for both | 8A/8E |
| `src/compiler/check/resolution.rs` | body-local path roots beside `this`/`_input` | 8A |
| `src/compiler/check/operations.rs` | `path_is_declared` for bodies; write-footprint check | 8A |
| `src/compiler/check/bodies.rs` | **new** — statement walk, `UAR506/507/508/510` | 8A |
| `src/compiler/check/migrations.rs` | **new** — alias legality | 8E |
| `src/compiler/image/isa.rs` | `Op::{Bind, Local, Stand, Branch, Refuse}` + `Family`/`mnemonic` | 8A |
| `src/compiler/image/code.rs` | lower the five | 8A |
| `src/compiler/image/plan.rs` | emit body between reads and impact tail; patch branch offsets | 8A |
| `src/compiler/image/optimize.rs` | **new** — effect-aware pass | 8B |
| `src/execution/byte.rs` | `Opcode` 28-32, word reuse of `dst`, join check in `Program::build` | 8A |
| `src/execution/interp.rs` | `while`-style fetch with branch; five dispatch arms; locals | 8A |
| `src/execution/vm.rs` | same, on the register machine | 8A |
| `src/execution/call.rs` | local slots in `Frame`, `Stand`, `Refuse` trap | 8A |
| `src/memory/record.rs` | `Record::{Executed, Upgraded}` → `Region::Transaction` | 8C/8E |
| `src/memory/store.rs` | `STORE_FORMAT = 3`, key index, effective version | 8C/8E |
| `src/memory/journal.rs` | frame/record encoding for the two new kinds | 8C/8E |
| `src/transaction/tx.rs` | key lookup/replay, migration entry point | 8C/8E |
| `src/lifecycle/{mod,startup,activation,shutdown,alias,safety,error}.rs` | **new** subsystem | 8D/8E/8F |
| `src/diagnostic/code.rs` | `UAR506-510`, `UAR055`, `UAR080-083` (+ `ALL`, per-engine lists) | 8A/8C/8D |
| `src/cli/mod.rs` | delete `store_header`; `--key`, `--no-optimize`, `--press`, `erase`, `--keep`; help text | 8A-8G |
| `src/cli/run.rs` | lifecycle startup, `replayed`, key plumbing | 8C/8D |
| `src/cli/ui.rs` | startup via lifecycle; `--press` | 8D/8G |
| `src/cli/memory.rs` | startup via lifecycle; `--keep`; migration report | 8D/8E/8F |
| `src/cli/erase.rs` | **new** — confirmed store erase | 8F |
| `src/lib.rs` | `lifecycle` row, direction edge, safety audit section, gap rewrite, `STATUS` → `milestone 8/8` | 8D-8G |
| `examples/shop.uar` | bodies on 5 operations, `add_product`, inventory constraint | 8A |
| `examples/shop_v2.uar` | **new** — rename + migration + version bump | 8E |
| `tests/{compile,image,execution,dependency,experience,transaction,memory,cli}.rs` | as each phase's test plan | all |
| `tests/lifecycle.rs`, `tests/performance.rs` | **new** | 8D/8G |
| `Cargo.toml` | **no change** — no new dependency for any phase | — |

## 6. Compatibility considerations

| Surface | Effect | Decision |
|---|---|---|
| Symbol identity | bodies add no symbol (path-only fingerprints, §1.6) | no `IDENTITY_SCHEME` change; existing stores keep opening through 8A |
| `IR_FORMAT` | the IR gains declaration kinds | → `uar-ir/2`; absent `body`/`migrations` stay valid, so every existing document still compiles |
| `STORE_FORMAT` | frame grammar gains `Executed`; `Upgraded` adds a record kind | → `3` in 8C, justified in the 1→2 voice; a v2 store is refused as unsupported, never half-read |
| Existing reports | `cost N step(s)` changes with 8B; `written nothing` disappears; `columns … answered nothing` may gain values | assertions updated to new numbers, never relaxed to `contains` — a loosened assert is a weakened test (§6) |
| Hand-built sequences | 5 suites assemble instruction sequences the compiler could not emit before 8A | kept, and each gains a companion assertion that the *compiled* plan matches it, so the ISA-level proofs survive |
| `tests/cli.rs` pins | dump/image/info counts change with bodies, `add_product`, new flags | mechanical updates in the same commit as the definition change |
| `Region::Transaction` | goes from zero occupants to two record kinds | good: it makes `Region::journaled()`'s existing claim checkable instead of aspirational |
| Demo directories | orphaned by the format bump | acceptable pre-release; `uar run --state` reinitializes, and `tests/cli.rs` builds its own |
| `--press`, `erase`, `--keep` | new CLI surface | each gets exit-code and `--json` claims on landing, per the project's "a flag that exists only in help text is a red test" rule |

## 7. Diagnostic allocation

| Code | Band owner | Fires from | Test that fires it |
|---|---|---|---|
| `UAR506 OPERATION_BODY_OUTSIDE_FOOTPRINT` | semantic/operations | compile | `tests/compile.rs` |
| `UAR507 OPERATION_BODY_UNDECLARED_READ` | operations | compile | `tests/compile.rs` |
| `UAR508 OPERATION_MUTATES_WITHOUT_BODY` | operations (warning) | compile | `tests/cli.rs` on `shop.uar` before bodies |
| `UAR510 OPERATION_OUTPUT_UNBOUND` | operations | compile | `tests/compile.rs` |
| `UAR055 TX_IDEMPOTENCY_CONFLICT` | transaction | commit decision | `tests/transaction.rs`, `tests/cli.rs` |
| `UAR080 LIF_FORMAT_UNMIGRATABLE` | lifecycle | startup | `tests/lifecycle.rs` |
| `UAR081 LIF_ALIAS_AMBIGUOUS` | lifecycle | alias build | `tests/lifecycle.rs` |
| `UAR082 LIF_RENAME_UNSUPPORTED` | lifecycle | alias build | `tests/lifecycle.rs` |
| `UAR083 LIF_MIGRATION_INCOMPLETE` | lifecycle | post-migration check | `tests/lifecycle.rs` |
| (optional) `UAR084 LIF_RETENTION_REFUSES` | lifecycle | retain policy | only if 8F's refusal exists |

Each new constant joins `code::ALL` and its owner list, so the existing audits immediately refuse an
unfired code or a cross-engine report. Deliberate non-additions: no runtime code for `LOG.REFUSE`
(reuses `UAR013`), no code for branch verification (a bad artifact is `Kind::StaleImage`, `UAR000`,
which is what `Program::build` already means by "a sequence the compiler could not have produced"),
no code for `--confirm` (a command-line mistake is exit 2 text, like every other flag misuse).

## 8. Test and acceptance matrix

| Row | Phase | Proof | Driven by |
|---|---|---|---|
| 8A-1 | 8A | create + fill + return, then restart shows the row | **CLI only** |
| 8A-2 | 8A | §8A.6: create product → add 20 → sell 7 → oversell refused → inventory 13 → restart → 13 | `uar run --state`, `uar memory`, `uar ui` |
| 8A-3 | 8A | compiled plan equals the hand-built sequence | `tests/execution.rs` |
| 8A-4 | 8A | `UAR506/507/510` and arm-shape refusal | `tests/compile.rs`, unit |
| 8B-1 | 8B | optimized ≡ unoptimized observable report | `tests/image.rs`, `tests/execution.rs` |
| 8C-1 | 8C | duplicate key replays, log byte-identical | `tests/transaction.rs`, `tests/cli.rs` |
| 8C-2 | 8C | crash around commit; key intact after reopen | `tests/memory.rs` |
| 8D-1 | 8D | `run`, `ui`, `memory` reach one verdict vocabulary for six conditions | `tests/lifecycle.rs`, `tests/cli.rs` |
| 8D-2 | 8D | shutdown then reopen recovers the same version | `tests/lifecycle.rs` |
| 8E-1 | 8E | declared rename preserves values and instances | `examples/shop_v2.uar` through CLI |
| 8E-2 | 8E | undeclared rename → `UAR035`; ambiguous → `UAR081`; unit rename → `UAR082` | `tests/lifecycle.rs` |
| 8E-3 | 8E | failed migration: digest unchanged | `tests/memory.rs`, `tests/lifecycle.rs` |
| 8F-1 | 8F | erase requires correct `--confirm`; otherwise store intact | `tests/cli.rs` |
| 8F-2 | 8F | retain keeps a fallback and still recovers | `tests/memory.rs` |
| 8G-1 | 8G | press writes only via commit; refused press leaves digest unchanged | `tests/cli.rs`, `tests/experience.rs` |
| 8G-2 | 8G | eight counted metrics within bounds | `tests/performance.rs` |
| 8H | all | `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items` | PowerShell, verbatim |

## 9. Risks and unresolved design decisions

| # | Risk / decision | Recommendation |
|---|---|---|
| R1 ◆ | **Focus-bound writes** need `MEM.STAND` + locals (§4.1 D3). Alternative: make `MEM.STORE` value-bound | Recommended additive path; the alternative rewrites proven ISA semantics |
| R2 ◆ | **Structured `IF/ELSE` only**, join check in `Program::build`; no loops/recursion | Recommended — §8A.1's ban becomes structural instead of advisory |
| R3 ◆ | **Unit renames are impossible** without new instance identities (§1.6) | Scope 8E to property/attribute/view renames and refuse unit renames with `UAR082`. Needs your approval, since it narrows §8E.5 |
| R4 | Removing the abort-path clone would need record-level undo | Keep the clone, name the policy, measure in 8G. §9.9 forbids trading a guarantee for allocation |
| R5 | `STORE_FORMAT` bump orphans prototype stores | Accept, land it in 8C once, document like the 1→2 bump |
| R6 | **No content fingerprint**: a behaviour change keeping every name passes startup silently (§1.6) | Add a definition-content fingerprint to the header in the *same* 8C bump, reported as a **warning** (`LOGIC_CHANGED`), not a refusal — developers change logic while state stays structurally compatible. Optional; if declined, record it as a named limitation in `lib.rs` |
| R7 | `MAX_STEPS` may bind compiled bodies | Measure in 8G, raise explicitly with the number in the commit message |
| R8 | 8B changes `cost` lines that tests pin | Land 8B after 8A; `--no-optimize` keeps both numbers visible |
| R9 | `shop.uar` churn touches many suites | Bodies + `add_product` land in one commit with the pins; migration demo lives in `shop_v2.uar` so v1 fixtures stay meaningful |
| R10 | Two machines must gain branching identically | Existing `agree(...)` cross-engine tests extended to a branch case |
| R11 | §5's "UAR08x only" cannot host definition refusals | Codes allocated per §7; documented as a deviation from the prompt's §5 wording |

## 10. Recommended implementation sequence

Phases keep the prompt's numbering and names; only 8D/8C swap so the journal format changes once.

1. **8A-1** statement AST + parser + surface (`body`) + `UAR508` warning. Proves: documents with
   bodies compile; all 535 still green; nothing mutates yet.
2. **8A-2** ISA: five ops, both dispatch loops, `Program::build` join check. Proven by unit +
   hand-built sequences running on both engines.
3. **8A-3** lowering in `plan.rs` + static checks `UAR506/507/510`.
4. **8A-4** bodies into `examples/shop.uar` (+ `add_product`, inventory constraint) and the
   **§8A.6 acceptance run through the CLI**, pins updated. Gate after this step; report files changed.
5. **8B** optimizer + `--no-optimize` + equivalence tests.
6. **8C** `Executed` record, key index, `--key`, `STORE_FORMAT = 3` (+ optional R6 fingerprint), five
   idempotency tests.
7. **8D** extract `lifecycle`: classify, startup, shutdown, snapshot policy; delete
   `cli::store_header`; `tests/lifecycle.rs` + band audit. Pure move first, behaviour second.
8. **8E** migrations: declaration, alias table, `Upgraded`, `shop_v2.uar`, seven migration tests.
9. **8F** safety audit in `lib.rs`, then `erase`/`--confirm` and `retain`/`--keep`.
10. **8G** `--press`, then `tests/performance.rs` with the counted metrics.
11. **Close:** `lib.rs` module map + direction edge + gap paragraphs rewritten (the body-syntax gap
    must stop being a gap), `STATUS` → `milestone 8/8`, four gates, then the §7 demonstration run in
    full and reported command by command.

Each numbered step ends with `cargo fmt` + `cargo test` + `cargo clippy --all-targets -- -D warnings`,
and reports exact files changed and verified results before the next step begins (§8 Step 4).

---

## Decisions needed before implementation

1. **R1** — accept `MEM.STAND` + `LOG.BIND`/`LOG.LOCAL` (additive) rather than re-specifying
   `MEM.STORE` as value-bound?
2. **R2** — accept structured `IF/ELSE` with a join check and no iteration in the first body language?
3. **R3** — accept narrowing §8E.5's "preserve existing instances" to property, relation-attribute
   and view renames, refusing unit renames with `UAR082`?
4. **R6** — record a definition-content fingerprint in the store header during the 8C format bump,
   reported as a warning rather than a refusal?
5. **§5 wording** — accept that body-validation diagnostics land in the compiler bands
   (`UAR5xx`/`UAR7xx`), with `UAR08x` reserved for lifecycle verdicts?
