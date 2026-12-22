# UAR — Unified Application Runtime

## What if we stopped building software the way we always have?

For decades, building software has meant doing the same things repeatedly. Every new application needs a way to store information, update it, check whether something is valid, calculate totals, control who can change things, and show the results on a screen. We do this again and again — different developers, different programming languages, different frameworks, different applications — but underneath, much of the work is exactly the same. We have become so accustomed to this repetition that we rarely question it.

Then AI arrived. We expected AI to change the way we build software. Instead, much of what we are doing is using AI to write the same repetitive code faster. The code gets written more quickly, but the underlying problem remains. **We are making repetition faster instead of eliminating it.**

### I started asking a different question

What if we didn't have to rebuild the same foundations every time we wanted to create an application? What if the things that every application needs could already exist, ready to work together? What if creating an application was more about describing what we want, rather than repeatedly writing all the machinery needed to make it work? This is the thinking behind UAR.

### Introducing UAR

UAR stands for **Unified Application Runtime**. The idea is simple: instead of building the same application foundations over and over, build those foundations once and let applications describe what they need. An application should not need to repeatedly explain how basic things work. It should be able to describe:

- What information it needs.
- How that information is connected.
- What rules must always be followed.
- Who is allowed to make changes.
- What actions people can perform.
- What people should see on the screen.

UAR takes that description and makes the application work through one unified environment. The description is not just documentation about the application. **The description is the application.**

### Why does this matter?

Think about how we build software today. A simple business application might need customer records, products, orders, prices, stock calculations, permissions, validation, and screens. Developers repeatedly build and maintain the connections between all these things. When one part changes, another part may need updating. When the application grows, more complexity appears. UAR explores a different approach: the application describes its information and rules in one place, and the runtime takes responsibility for making those parts work together. The intention is to reduce the amount of repetitive work required to create and maintain software.

### This is not another framework

UAR is not an attempt to create another collection of libraries that developers must learn, connect and maintain. It is an attempt to rethink the foundation on which applications operate. The goal is to bring the responsibilities of an application together instead of making developers repeatedly assemble the same pieces. This is also why UAR has its own rendering direction through DVR — [`dvr-core`](crates/dvr-core), [`dvr-window`](crates/dvr-window), [`dvr-scene`](crates/dvr-scene), [`dvr-layout`](crates/dvr-layout), [`dvr-render`](crates/dvr-render), [`dvr-input`](crates/dvr-input), [`dvr-interaction`](crates/dvr-interaction) and [`dvr-resource`](crates/dvr-resource): the way an application works and the way people interact with it should be part of a coherent system.

### A different way forward

I don't believe the future of computing should be measured only by how quickly we can write code. It should also be measured by how much unnecessary work we can remove. AI can help us write software faster. But we should also question why we keep asking humans and machines to repeat the same engineering work. UAR is my attempt to explore that question.

**Build the foundation once. Describe what you want. Let the system take care of the repetition.** That is the direction I want to explore, and the rest of this page is what makes it checkable instead of a claim: §1 runs it in nine commands, §3 is the gate, §5 is what a description may say, §7 is what the runtime owns, §8 is what a refusal means.

| | |
|---|---|
| **Status** | `uar status` prints *milestone 8/8: identity, types, IR, parser, semantic validation, an optimizing compiler, execution image, …* — §1.1 defines that name |
| **First time here** | [`book/LEARNER_BOOK.md`](book/LEARNER_BOOK.md) — *The Little UAR Book*: 17 short chapters, no jargon, every line of output really printed on this machine |
| **Dependencies** | two: `serde`, `serde_json`. No async runtime, no codegen, no build scripts. **Toolchain:** Rust 2024 edition, `rust-version = 1.85`, stable only. **Layout:** one directory per subsystem, one file per concern — the directories *are* the architecture |
| **Specification** | [`docs/UAR_MASTER_PLAN.md`](docs/UAR_MASTER_PLAN.md) is authoritative — [where it came from](docs/UAR_MASTER_PLAN_PROVENANCE.md) |
| **Sections** | the vision · 1 quickstart · 2 PowerShell · 3 build and check · 4 commands · 5 the document · 6 expressions · 7 state on disk · 8 diagnostics · 9 troubleshooting · 10 architecture · 11 embedding · 12 limits · 13 learning this codebase · 14 examples · 15 project rules |

## 1. Quickstart

Three things exist on disk and you author one of them: the **definition** (one `.uar` document, anywhere — `examples\ledger.uar`, `apps\ledger.uar`), the **state** (`state.uamj`, `snapshot-*.uam`, `state.uaml`, in the directory named by `--state`, created by `uar` on the first accepted write) and the **binary** (`target\debug\uar.exe`). A definition is a plain input that `uar` re-reads on every command, so there is no project directory, no generated code and nothing to install; do not put one under `target\`, because `cargo clean` deletes that tree, and `data\` is git-ignored, which is why the state below goes there.

### 1.1 Build

```powershell
cd D:\UAR
cargo build
Set-Alias uar (Resolve-Path .\target\debug\uar.exe).Path   # it cannot even be defined if cargo build did not produce the file
(Get-Command uar).Definition; uar -V   # D:\UAR\target\debug\uar.exe — the path is what makes the name mean *this* build — then `uar 0.1.0` and the milestone line
```

### 1.2 Declare an application

[`examples/ledger.uar`](examples/ledger.uar) is the whole application this page walks — 2 units, 1 relation, 1 constraint, 2 capabilities, 3 operations, 1 view — the smallest document that exercises every engine. Its `account` unit carries the idea in one property: `{ "name": "balance", "type": "int", "derived": "sum(holds.amount)" }` is never stored, because it is the sum of the entries the relation points at. So you write no insert statement, no `SELECT`, no migration file, no cache invalidation, no UI code and no running-total accumulator: `balance` is a *declaration*, and the Dependency Engine decides which accounts a write invalidates and which row a frame repaints.

### 1.3 Run it

Nine commands: each line is what you type, with the line this build really printed beside it and its exit code after `→`. `cargo test --test cli the_readme_walkthrough` re-runs all nine against this binary and asserts every number, so this page cannot quietly drift from the code. The block declares only `$f` and `$s`; the name `uar` belongs to the window that ran §1.1, and a fresh one refuses loudly (`The term 'uar' is not recognized`) instead of quietly running some other `uar` off your PATH — which is also why §1.1 prints `(Get-Command uar).Definition`. The nine assume `$s` does not exist yet, and the block ends by erasing it, so the whole sequence is repeatable; against a store someone already wrote to, `open_account name=Rent` is refused `UAR051` because the name is `unique` — that is the claim holding, not the page being wrong. A name is not authority until it matches the header — `--confirm` has to state the application the directory actually holds, and a wrong one costs no byte: the safety working, not a bug to route around.

```powershell
$f = "examples\ledger.uar"; $s = "data\ledger"
uar compile $f                                 # accepted: ledger (2 unit(s), 1 relation(s), 3 operation(s), 0 warning(s)) → exit 0
uar run $f open_account name=Rent --as keeper --state $s     # written 2 record(s) committed: read version 0, produced 1, 89 frame byte(s), 3 read fact(s) validated → exit 0
uar run $f post_entry account_name=Rent memo=flat amount=1200 --as keeper --state $s   # balance 1200; reactive 4 change(s) reached 1 answer(s), 0 cached answer(s) dropped
uar ui $f --state $s --view book               # grid 1 row(s) → #98943be865026e75:1  1200 → exit 0
uar run $f post_entry account_name=Rent memo=oops amount=9999999 --as keeper --state $s  # error[UAR018] operations.post_entry: TX.VERIFY: one entry is capped, so a typo is not a fortune → exit 1
uar run $f post_entry account_name=Rent memo=caps amount=5 --as reader --state $s    # error[UAR012] operations.post_entry: CAP.CHECK: the caller does not hold 'ledger.cap.keeper' → exit 1
uar ui $f --state $s --view book --press post --arg account_name=Rent --arg memo=power --arg amount=-80 --as keeper   # press 'post' → ledger.op.post_entry committed v2 → v3, 4 record(s), 166 byte(s), 1 answer(s) reached — one row reached, so one row repainted: 1120
uar memory $f --state $s                       # verified 'data\ledger' at version 3 (3 transaction(s), 10 record(s), 469 byte(s))
uar erase --state $s --confirm shop            # error[UAR034] store.erase: that store's identity is 0x1bff68526d8459df, `--confirm shop` means 0xf99e5117e30227ea → exit 1
uar erase --state $s --confirm ledger          # erased 'data\ledger' (0x1bff68526d8459df at 0.1.0): 469 byte(s) of journal, 1 checkpoint(s)
```

## 2. Coming from PowerShell

Almost every "the docs are wrong" report on this project is one of these three.

- **`uar` is a name this window has to be given:** §1.1 binds it to the binary `cargo build` just produced and prints what it resolved to, because an alias wins over PATH for the session. Close the window and the name is gone — `uar compile …` reports `The term 'uar' is not recognized as the name of a cmdlet, function, script file, or operable program`; re-run §1.1, the command you typed was never the problem. If you keep the path in a variable instead, a variable holding a path is not a command (`$e compile …` fails with `Unexpected token 'compile' in expression or statement`) so it needs the call operator, and an *unset* variable on the operator is refused as `The expression after '&' in a pipeline element produced an object that was not valid` — different from a path that leads nowhere, which says `The term '.\nope.exe' is not recognized`.
- **`&&` does not exist in Windows PowerShell 5.1; use `;`**, and read `$LASTEXITCODE` *immediately* after the call — a pipe through `Select-Object` reports on the pipeline, not on `uar`.
- **`→` and `—` arrive as `ΓåÆ` / `ΓÇö` in a default console** because the program writes UTF-8 and the console reads CP1252. Fix the session, not the program: `[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; chcp 65001 | Out-Null`. Nothing else about UAR is shell-specific — `cmd.exe`, PowerShell 7, Windows Terminal, Git Bash and Linux/macOS shells all work, and every example here is a plain command line.

## 3. Build it and check it

```powershell
cargo build                                     # produces target\debug\uar.exe
cargo test                                      # the honest answer to "is this working?"
cargo test --test cli -- --nocapture            # the end-to-end stories, run against the real binary
cargo fmt --check                               # formatting
cargo clippy --all-targets -- -D warnings       # lints (clippy::all is denied in Cargo.toml)
$env:RUSTDOCFLAGS = "-D warnings"; cargo doc --no-deps --document-private-items   # docs must build clean
```

The `cli` and `lifecycle` suites do not call into the library — they spawn the real `uar.exe` (`env!("CARGO_BIN_EXE_uar")`) and assert on its exit codes, stdout, stderr and the bytes its store ends up holding, so if `cargo test` is green the binary behaves exactly as documented here. To check one area on its own, use §13.

## 4. Commands, options and exit codes

| Command | What it does | Needs `--state`? |
|---|---|---|
| `uar compile <file>` | Parse, lower, type and check a definition. Exit 0 only if it is activatable. | no |
| `uar dump` / `uar image` / `uar info` / `uar status` / `uar help` / `uar -V` | The canonical UAR-IR dump (one stable identity per concept); the compiled execution image (plan order, then instructions per operation); what the definition declares, as counts; how far this build's implementation reaches (one line of truth); usage; version plus status. | no |
| `uar run <file> <operation> [name=value…]` | Execute one operation — with `--state`, inside one transaction over a journaled store; without it, against a transient state that writes nothing. | optional |
| `uar memory <file> [--keep <n>]` | Audit a store: version, every transaction and what each believed it read, recovery, the state the file produces. | required |
| `uar ui <file> --view <name> …` | Paint one frame of one view from a store that exists; `--press` invokes the button's operation. | required |
| `uar erase --confirm <app>` | Destroy one store's journal and checkpoints. The only deletion in the build. | required |

UAR refuses a flag where the flag would do nothing — `uar compile --engine bytecode` exits 2 rather than pretending it exercised the VM — because **an option accepted where it has no effect is a lie about what ran**.

| Option | Accepted by | Meaning |
|---|---|---|
| `--json` · `--state <dir>` | every command · `run`, `memory`, `ui`, `erase` | exactly **one** JSON document on stdout, even for a bad command line · the directory holding this application's state |
| `--engine interpreter\|bytecode` | `run` | which of the two machines retires the instructions |
| `--max-steps`, `--max-depth`, `--max-rows`, `--max-impact <n>` | `run` | counted budgets: instructions an activation may retire (100 000), how far one read may nest into another derivation (64), largest set a call may materialise (10 000), largest derived answer one write may reach (1 000) |
| `--key <text>`, `--as <capability>`, `--no-optimize` | `run` (`--as` also `ui --press`) | idempotency key — needs `--state` and an operation declaring `"idempotent": true` with `mode: "command"`; hold this capability for the call (repeatable); build the artifact without the optimizer, to compare folded vs. unfolded |
| `--view`, `--select`, `--width`, `--press`, `--arg`, `--diff` | `ui` | the view to paint (required by `ui`); which shown row to stand on (default the first); characters the frame must fit (default 72); the button to invoke, by element name or identity path, with `--arg name=value` for its arguments (repeatable); or `--diff <dir>` to paint the same view from a second store, treat it as the later frame and print the lines that moved |
| `--confirm <app>`, `--keep <n>` | `erase`, `memory` | the application whose store you are telling it to destroy; how many checkpoints to retain (floor 2, and an ask below the floor is clamped and *reported* as clamped) |

| Code | Meaning |
|---|---|
| `0` accepted | the call ran and the engines said yes (or a report found nothing wrong) |
| `1` rejected | the command line was fine; **the application or the store refused** — `UAR012`, `UAR013`, `UAR018`, `UAR050`, a failed `--diff`, a losing writer |
| `2` cannot run | a mistake in the invocation — missing file, unknown operation, an option that command cannot carry — or a `--state` directory that cannot be brought up under this definition (`UAR034`, `UAR047`) |

The line between 1 and 2 is a design claim: a lost write race is the engine refusing (1), not the command line being wrong (2). Diagnostics go to stderr, stdout carries only the requested data or verdict, and `--json` is the exception — it folds everything into one document and leaves stderr empty.

## 5. The application document

Top-level blocks: `format`, `app`, `migrations`, `units`, `relations`, `constraints`, `capabilities`, `operations`, `views`. Unknown keys are refused at every level (`UAR101`) rather than ignored — a misspelled `"scle": 2` must not quietly mean "no scale".

### 5.1 Types

| Type | Spelling | Notes |
|---|---|---|
| bool, int | `"bool"`, `"int"` | neither takes a parameter (`"bool(1)"` is `UAR103`); `int` carries `min`, `max`, `default` |
| decimal | `"decimal(2)"` or `{ "type": "decimal", "scale": 2 }` | exact, never a float. The scale is **required** (bare `"decimal"` is `UAR102`: *scale is part of its type*) and capped by `MAX_DECIMAL_SCALE` (`UAR304`); a literal like `"0.00"` is a string in the document on purpose, and float literals are `UAR104` |
| text, bytes, date, timestamp | `"text"`, `"text(64)"`; `"bytes"`, `"bytes(1024)"`; `"date"`, `"timestamp"` | length-bounded either way; the two temporal types are author-supplied, so there is **no** `now()` (`UAR702`) |
| enum | `{ "type": "enum", "values": ["a", "b"] }` | `UAR305` empty, `UAR306` duplicate variant, `UAR205` unknown variant in a rule |
| list | `{ "type": "list", "item": { "type": "text", "max": 16 } }` | indexed as `tags[0]`; neither the list nor its element may be optional (`UAR103`) — an absent list and an empty list are different facts |
| unit reference | `{ "type": "unit", "unit": "product" }` | naming the unit is required (`UAR102`) |

Short form and long form both parse (`"text"` ≡ `{ "type": "text" }`), and any type may be made nullable on the **type** rather than the property (`"text?"` ≡ `{ "type": "text", "optional": true }`). A name that is not one of these is `UAR103`. A property takes exactly `name`, `type`, `required`, `unique` (an indexed, author-supplied identity — see `sku` in the shop), `default`, `derived`, `min`, `max`, `doc`: anything else is `UAR101`, and there is no `optional` property key, because `"required": false` and a nullable type say different things. A `derived` property is never stored — `UAR309` **warns** on `derived` + `default`, `UAR512` refuses a body writing one, `UAR039` refuses a store that kept one.

### 5.2 Relations and constraints

A relation is `{ "name": "holds", "from": "account", "to": "entry", "cardinality": "1:n", "on_delete": "cascade", "on_delete_inverse": "restrict", "attributes": [ { "name": "added_rank", "type": "int" } ] }`: `on_delete` and `on_delete_inverse` take `restrict`, `cascade` or `detach`, `cardinality` is `1:1`, `1:n`, `n:1` or `n:n` (or `one_to_many` and friends), cascading cycles are refused (`UAR214`), and a relation attribute is read in an expression as `this.added_rank`. A constraint is `{ "name": "listed_needs_price", "on": "unit:product", "check": "not listed or price > 0.00", "message": "a listed product must have a price above zero", "severity": "error" }`: `on` is `unit:<name>` or `rel:<name>`, and the check compares the state a call *would* leave — so violating one is `UAR018`, exit 1, nothing written. `severity: "warning"` still runs the check but does not refuse the write, and says so at compile time (`UAR401`) so you cannot forget which one you chose.

### 5.3 Operations, the footprint and the ten statements

`mode: "query"` may not declare `writes`, may not be pressed by a button, and takes no version; `mode: "command"` must declare what it writes, and **a body may only touch its declared footprint** — a write outside it is `UAR506` and an undeclared read `UAR507`, both refused at compile time. `requires` names a capability: having none is **warned** as `UAR501` (*any caller may change state*), naming one the document never declared is `UAR204`. `precondition` is the *caller's* promise, so breaking it is `UAR013` — the same code a body's `refuse` statement fires, but with a location that names the statement. `idempotent: true` is what makes `--key` meaningful, and it is a business decision: "replaying this sale after a crash must not create a second one" → true, "delivering the same pallet twice is two facts" → false. Declaring writes with no body is `UAR508`, a warning, because every definition written before milestone 8 is in that state.

A body is exactly ten statements: `find`, `create`, `set`, `unset`, `link`, `unlink`, `erase` (cascading comes from the relation, not from here), `if` / `then` / `else`, `refuse`, `return` (by name, ordered by the declared outputs). `find` and `create` introduce the name every later statement in that body uses (`UAR511` for an unknown one), `where` must compare exactly one field of the collection against one value (`UAR513`), bodies nest to a bounded depth (`UAR509`), and an operation declaring outputs whose names no `return` binds is `UAR510`.

### 5.4 Migrations

Identity is a fingerprint of the declaration path, so renaming `product.stock` to `product.stock_on_hand` mints a new symbol and every stored cell now names a concept the current version does not declare (`UAR035`). You say the step instead of hoping, in a `migrations` block: `{ "from": "0.1.0", "to": "0.2.0", "renames": [ { "from": "product.stock", "to": "product.stock_on_hand" } ] }`. Then `uar run <v2 file> --state <directory written by v1> …` reports `lifecycle migrated` and carries the store in **one** transaction — the renamed cells plus one `Upgraded` record, instances and edges untouched. Rules that are enforced, not suggested: one step per run; a rename whose value no longer fits its new declaration refuses; renaming a **unit** or a **relation** is refused (`UAR082`) because instance and edge identity embed them; changing a **type** is not a rename at all, since conversion would need an expression per rename and that is deliberately not built; an *undeclared* rename stays the plain `UAR035` refusal, so nothing moves on an inference. `examples/shop_v2.uar` is the worked example.

### 5.5 Views

`kind` is `list` or `form`; element kinds are `heading`, `field`, `table`, `status`, `button`. `bind` names a property (or a unit, for a table), `writable: true` marks the field a caller may edit, `operation` makes a button pressable. A view is checked while the document is still being read, because a binding is a consumer in the dependency graph: `UAR600` an unknown unit; `UAR601` a table over a scalar, a status over a collection, a button that invokes nothing; `UAR602` a `writable` on a derived binding — *it would be silently discarded*; `UAR603` a **warning** for a heading that binds a value it never renders; `UAR604` an element kind that is not renderable. Layout comes from **element identity**, not position, so inserting a heading above a status does not shuffle the frame. `uar ui` paints one frame per process — no event loop, no keyboard, no selection outliving the invocation, and a plain paint opens the store read-only — and `--press` changes state **only** by invoking the operation its button declares, through the same transaction path `run` uses; a press is also the one session `ui` closes (`closed …`), which buys the next process a shorter replay.

## 6. Expressions

Constraints, derived properties, defaults, preconditions and view bindings are **one language**, parsed by one parser into one AST — that is what lets the Dependency Engine answer "which concepts does this read?" the same way for all five.

- **Operators:** `and`, `or`, `not`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `+`, `-`, `*`, `/`, `%`, unary `-`, index `tags[0]`, dotted paths (`this.price`, `purchase.quantity`, `holds.amount`). **Functions (a closed list — anything else is `UAR702`):** `count`, `exists`, `sum`, `min`, `max`, `abs`, `round`, `len`, `coalesce`, `upper`, `lower`, `starts_with`, `contains`, `is_set`, `div`, `div_down`, `div_even`. Arity: `coalesce` 2–8; `min`/`max`/`starts_with`/`contains` exactly 2; `div*` exactly 3 — `div(num, den, scale)` rounds half away from zero, `div_down` truncates, `div_even` rounds half to even, and division of decimals must state its rounding or it is `UAR505`.
- **No ambient time and no randomness:** there is no `now()`, no `rand()`, because a value that depended on a wall clock would change when nothing in the application changed — which breaks incremental recomputation and replay-after-crash. Time enters as an operation input you supply. **Limits:** 4 096 characters per expression (`UAR704`); a derived-property cycle is `UAR800`, nesting beyond the compiler's proof is `UAR801`.

## 7. State on disk

| File | What it is |
|---|---|
| `state.uamj` | the journal: append-only frames of records (`Create`, `Set`, `Unset`, `Link`, `Unlink`, `Erase`, `Executed`, `Upgraded`), each frame naming the version it read from and the one it produced |
| `snapshot-<version:010>.uam` | a recovery point: `uar ui --press` writes one when it closes, and `uar memory --keep <n>` prunes to a floor of two |
| `state.uaml` | the claim: an empty file whose *open handle* is the lock — held while a process is inside the directory, released by the operating system when that process ends for any reason, never read for information |

- **One directory, one application:** `--state <dir>` holds that application's store and nothing else, and every guarantee here is tested, not asserted. **A transaction is all of it or none of it:** a refused call leaves the log byte-identical, which several tests assert by comparing the file before and after. **A torn tail costs one transaction** — a kill mid-append loses the last frame and nothing else — and **`--key` makes a retry a read**: the second call does not activate, so there is no version and no frame, and the stored answer is printed.
- **One process per directory, by the operating system:** a writer holds a Windows sharing-mode claim (`share_mode(0)`) on `state.uaml` for its whole lifetime, so a second writer — a second window, a script, a shell-history retry — is refused `UAR047` *before* a byte is interpreted, while a reporting command (`uar memory`, a `uar ui` paint) takes a read-only claim that shares reading. The kernel closes the handle on a panic or a kill, so there is no stale lock file to delete and nothing to repair. **One writer wins, in one slot:** a commit whose believed version the log no longer acknowledges is refused (`UAR050`/`UAR051`) before a byte is appended and `memory.written.retry` says whether asking again can help; inside this process each directory also carries a writer slot, held from before the probe until after the frame is on disk and `sync_all` has returned, and readers never take it.
- **A unique property has one holder:** the value is checked against the whole working graph while the slot is held, so a second live instance claiming it is refused `UAR056` and its write set costs nothing; erasing the holder releases the value, an absent optional value never collides, and a unique *relationship attribute* is refused at compile time instead (`UAR308`), because an edge has no identity whose erasure would release it.
- **A store says where it is by replaying:** version and state are derived from the records, never from a header field that could lie (`STORE_FORMAT` is `4`, and a directory in another format is refused, `UAR080`/`UAR032`). Every report prints one verdict — `fresh`, `current`, `migrated` or `refused`. **Nothing derived is stored:** a cold process reports `0 answered` and re-derives every answer from the records the log proves.

## 8. Diagnostics: which number means what

Every refusal carries a code (`UARnnn`), a location spelled the way your document spells it (`operations.post_entry`, `units.product.properties.sku`), a message and usually a hint. Bands have exactly one owner:

| Band | Owner | Examples |
|---|---|---|
| `UAR100`–`104` | surface format | malformed, unknown field, missing field, bad value, float literal |
| `UAR110`–`112` | identity | name conflict, invalid name, invalid version |
| `UAR200`–`214` | resolution | unknown unit/property/relation/operation/capability, endpoint missing, empty unit, cascade cycle |
| `UAR300`–`309` | typing | mismatch, incompatible operand, not a boolean, ambiguous number, scale exceeded, range invalid, unique unsupported, derived + default — a warning (`309`) |
| `UAR400`–`403` | constraints | non-boolean check (`400`); `401` is the *warning-severity* advisory you see on `examples/shop.uar` — its constant is `CONSTRAINT_UNREFERENCED`, its message says *only warns*; unknown `on` (`402`), missing scope (`403`) |
| `UAR500`–`513` | operations | effect unknown (`500`), unprotected — a warning (`501`), query that writes / button that invokes one (`502`, which also **warns** on a command declaring no writes), duplicate field (`503`), input unused (`504`), rounding unstated (`505`), body outside footprint (`506`), undeclared read (`507`), writes with no body — a warning (`508`), too deep (`509`), unbound output (`510`), unknown name (`511`), writes derived (`512`), bad find rule (`513`) |
| `UAR600`–`604` | views | unknown unit (`600`), bind of the wrong shape or a button with no operation (`601`), `writable` over a derived binding (`602`), a heading binding it never shows — a warning (`603`), element kind not renderable (`604`) |
| `UAR700`–`704` · `UAR800`–`802` | expressions · dependency (static) | unexpected token, unterminated, unknown function, arity, too long · cycle, depth, ungrounded source |
| `UAR900`–`902` | image | undeclared read, step limit, unresolved reference |
| `UAR000`–`029` | execution | stale image, step/depth/row limits, missing argument (`010`), argument type (`011`), capability denied (`012`), guard failed (`013`), effect denied (`017`), constraint violated (`018`), panic (`020`) |
| `UAR030`–`049` | memory | unreadable, format unsupported, scheme mismatch, app mismatch (`034`), version mismatch (`035`), record corrupt, field undeclared, derived stored, identity reused, edge dangling, digest mismatch, index diverged, record too large, logic changed (`046`, the definition-fingerprint warning), store claimed by another process (`047`), write through a read-only handle (`048`) |
| `UAR050`–`059` | transaction | version conflict, log spliced, not open, log short, undo incomplete, idempotency conflict (`055`), unique value already held (`056`) |
| `UAR060`–`069` | dependency (runtime) | impact limit (`060`), order disagrees, answer stale/diverged/uncommitted |
| `UAR070`–`079` · `UAR080`–`083` | experience · lifecycle | frame too wide (`070`), select stale (`071`) · format unmigratable, alias ambiguous, rename unsupported, migration incomplete |

**A useful invariant: a reserved code that nothing can fire fails the build.** `tests/compile.rs::every_reserved_code_is_triggered_or_explained` is the test, so this table cannot rot into fiction; the same rule holds the Safety table in [`src/lib.rs`](src/lib.rs) honest, where every guarantee names the code that states it and the test that fires it.

## 9. Troubleshooting

| You see | It means |
|---|---|
| `The term 'uar' is not recognized` | this window never ran §1.1, so the name does not exist yet; if a `uar` *is* found, `(Get-Command uar).Definition` proves whether it is this build — §2 |
| `Unexpected token 'compile' in expression or statement` | a path held in a variable was typed without the call operator — §2 |
| `ΓåÆ`, `ΓÇö` in output | console code page, not the program: `chcp 65001` — §2 |
| `UAR101` / `UAR103`, `UAR402`, `UAR200`–`205`, `warning[UAR401]` | a key the surface format does not declare, one it requires, or a name in your document that nothing declares — nothing is ignored silently, and the message states which declaration. `UAR401` is a **warning** that a constraint is `severity: "warning"` (expected on `examples/shop.uar`): diagnostics are on stderr and the exit code did not change |
| `UAR506` / `UAR507` / `UAR508` | a command with no `requires` is **warned** as `UAR501`, because any caller may then change state; a body writes or reads outside its declared `writes` / `reads` — declare it or stop doing it; or an operation declares writes and has no body |
| `UAR010` / `UAR011` / `UAR012` | a required argument missing, one that is not typed as declared (`price=9.999` against `decimal(2)`), or `--as` a capability that operation does not grant. Exit 1: the app refused, the command line was fine |
| `UAR013` with `TX.GUARD` / `LOG.REFUSE` | a `precondition` about the caller's own claim came out false, or your own `{"refuse": …}` statement fired — the location names the statement index |
| `UAR018 TX.VERIFY` | a constraint is untrue of the state the call would have left. Nothing was written |
| `UAR034` | that directory already holds a **different** application's store — one directory, one application (§7): use another `--state` path, or erase the old one by the name the message prints. From `erase`, your `--confirm` names something other than the header, which is the safety working |
| `UAR035` / `UAR046` | the store is at a schema this build does not match — if it is a rename, declare a `migrations` step (§5.4) — or a **warning** that the definition fingerprint moved: same declarations, different logic |
| `UAR047` "another process holds the store open" | something is inside that directory right now: finish or close it and ask again. The claim is released by the operating system when that process ends, so there is nothing to delete; if you are sure nothing is running, look for a second window, a scheduled job, or an editor holding `state.uaml` |
| `UAR050` / `UAR051` / `UAR056` | you lost a write race (or the log was spliced) — `memory.written.retry` tells you whether asking again can help — or two live instances would hold one value of a `unique` property, and the refusal names the property, the value and both instances |
| exit `2` with "belong to `uar run`", or `no frame` beside a press | you passed a run-only flag to a reporting command, which is deliberate (§4); or the write committed and is durable and layout then failed — the store did change, so read the press block |

When in doubt, add `--json` and read the document: `status`, `trap`, `refusal`, `memory.written`, `lifecycle.verdict` and `recovered` are the fields that explain any of the above.

## 10. Architecture, and where to read

```
cli ──────────────► every engine below it, and nothing below it knows
lifecycle ─────────► startup verdicts · activation brackets · migrations · shutdown · erase/retain
experience ────────► view tree (identity, not position) · layout · repaint
transaction ───────► windows over a store, read sets, commit or refuse, idempotency keys
memory ────────────► object graph · records · journal · snapshots · indexes ──► dependency (what a write reached)
dependency ────────► delta → schedule → cache settle · impact closure
execution ─────────► ISA + bytecode images, two machines, one Host trait, counted limits, traps
compiler ──────────► lower · ~90 checks · ordering · image · optimizer
definition ────────► surface JSON · expression grammar · statement AST · UAR-IR · migrations
identity · value · diagnostic ─────────────────────────────────── the floor
```

The direction *is* the design, and each rule is enforced somewhere: `definition::ir` never learns that a document existed, and nothing below `definition` knows a compiler exists; `execution` talks to state **only** through `execution::Host`, whose two implementations are `memory::Store` and `execution::LiveState` — which is why `uar run` with and without `--state` needs no special-casing; `transaction` is the only subsystem allowed to ask *whether* a write set may become the state, so there is no `commit` on `Host` and there never will be; `memory` may ask `dependency` what a write reached, while `dependency` imports neither `memory` nor `execution`; `experience` imports no state at all, because a renderer that could reach state would be a second route to it; the optimizer asks `execution::kernel` what a literal pair comes to rather than carrying arithmetic of its own, since two evaluators drift and the drift looks like a plausible business total instead of a crash; and nothing below `lifecycle` asks `lifecycle` a question — `tests/lifecycle.rs::nothing_below_lifecycle_asks_lifecycle_a_question` reads the source to prove it. Crate docs must build under `RUSTDOCFLAGS="-D warnings"`, so intra-doc links are checked by CI-as-build; `cargo doc --open` generates this content hyperlinked, plus every module's own reasoning.

| To understand… | Read |
|---|---|
| the whole design in prose | [`src/lib.rs`](src/lib.rs) (module map, direction of dependency, Safety table, gaps) |
| what a definition may say, and why an operation may not touch X | [`src/definition/surface.rs`](src/definition/surface.rs), [`src/definition/statement.rs`](src/definition/statement.rs), [`src/compiler/check/`](src/compiler/check) (`bodies.rs`, `operations.rs`, `resolution.rs`, `migrations.rs`) |
| what a body costs, and how the image is ordered | [`src/compiler/image/plan.rs`](src/compiler/image/plan.rs) |
| how two machines agree | [`src/execution/interp.rs`](src/execution/interp.rs), [`vm.rs`](src/execution/vm.rs), [`call/`](src/execution/call/mod.rs), [`host.rs`](src/execution/host.rs) |
| how a log recovers | [`src/memory/journal/`](src/memory/journal/mod.rs), [`snapshot.rs`](src/memory/snapshot.rs), [`src/transaction/tx/`](src/transaction/tx/mod.rs) |
| why only one row repainted, and how a frame is laid out | [`src/dependency/schedule/`](src/dependency/schedule/mod.rs), [`cache.rs`](src/dependency/cache.rs), [`src/experience/tree.rs`](src/experience/tree.rs), [`layout.rs`](src/experience/layout.rs) |
| what a directory is, and how the CLI decides 0/1/2 | [`src/lifecycle/startup.rs`](src/lifecycle/startup.rs), [`activation.rs`](src/lifecycle/activation.rs), [`migrate.rs`](src/lifecycle/migrate.rs), [`shutdown.rs`](src/lifecycle/shutdown.rs), [`src/cli/mod.rs`](src/cli/mod.rs), [`run/`](src/cli/run/mod.rs), [`ui.rs`](src/cli/ui.rs) |

## 11. Embedding it in a Rust program

`publish = false`, so depend on it by path (`uar = { path = "D:/UAR" }`). The compiler half is a two-call API, and these are the real signatures — `uar::build(&source)` is the usual call, because `.ir` and `.image` travel together: the image's operands are symbols of that ir.

```text
uar::compile        → Result<definition::ir::ApplicationIr, diagnostic::Failure>   validated representation only
uar::build          → Result<uar::Artifact, diagnostic::Failure>                   ir + execution image
uar::build_verbose  → (Option<uar::Artifact>, diagnostic::Diagnostics)             keeps the warnings
```

To open a store the way `--state` does, go through the Lifecycle Engine rather than `Store::open` directly: it is the only place that knows the storage format, and it hands you a directory plus a verdict in one call — `lifecycle::expect(&ir)` → `lifecycle::startup(&ir, path, Opening::ACT)` → `Opened::activate()` → `Activation::{absorb, staged, commit | rollback}` → `lifecycle::shutdown::shutdown(store)`. The tests are the reference implementation for every embedding shape, and they are written as sentences: [`tests/cli.rs`](tests/cli.rs) drives the binary, [`tests/lifecycle.rs`](tests/lifecycle.rs) the startup/migration/shutdown path, [`tests/experience.rs`](tests/experience.rs) frames and presses, [`tests/transaction.rs`](tests/transaction.rs) torn tails and two writers, [`tests/lock.rs`](tests/lock.rs) two real processes claiming one store — one killed, one aborting, one leaving politely. When you want to know "what is this API actually for?", grep the test name and read the comment above the call.

## 12. Limits, and what is deliberately not built

- **One frame per process.** No event loop, no keyboard, no focus surviving an invocation: presentation state is `Rebuilt` by design, so nothing in `experience/` has an encoder. And **no server** — UAR is a runtime and a CLI; if you want HTTP you write a thin binary over these engines, because nothing here will decide your transport for you.
- **One claim per directory, and no lock manager.** The claim is a Windows sharing mode on `state.uaml`, which is the whole mechanism: no daemon, no polling, no second process to arbitrate, no stale file to delete after a crash. What it does *not* cover is a person editing `state.uamj` directly, a build that opens the journal without asking, and a network share whose server decides sharing — advisory locks bind processes that follow the protocol, so those cases are still caught after the fact by the journal's version chain (`UAR050`/`UAR051`). Off Windows there is no sharing mode to ask for, so the claim falls back to the atomic creation of the same file: it keeps two cooperating processes out of one directory, but it cannot tell a dead owner from a live one, so that refusal says so and names the file to remove rather than stealing it — the one place this build leaves a file for a person to judge.
- **Uniqueness is decided at the commit, not on every cell write:** while the slot is held the scan walks the live cells of every property the definition declared unique, so the cost is a pass over those cells per writing transaction rather than an index maintained on every write. That is the price of refusing a duplicate a transaction created inside its own write set, which no per-instruction check could see.
- **No history destruction.** The journal is append-only, `erase` removes a whole store, `--keep` prunes checkpoints to a floor of two, there is no truncate, and there is **one migration step per run** — no chain of storage formats to walk.
- **No `MEM.DROP` / `GR.UNLINK` in any shipped definition:** the lowering, both machines and the tests run them, but `shop.uar` retires products by flipping `listed`, so the surface examples never delete a row, and `compiler/image/plan.rs` says why the compiler refuses to invent the instructions. No type-changing migration, no scripting in bodies, no plugins, no async runtime, no multi-file applications. `src/lib.rs`'s "What is real versus proposed" states the same list with its reasons; when this README and that section disagree, the crate doc is closer to the code.

## 13. Learning this codebase

This section is for reading the *source*; to read the *product* first, with nothing assumed, use [`book/LEARNER_BOOK.md`](book/LEARNER_BOOK.md). Sizes are non-blank lines counted from this tree, so you can budget a reading session.

| Directory | Lines | Files | Read it for |
|---|---|---|---|
| `src/memory` | 8 977 | 11 | the record alphabet, framing, journals, snapshots, indexes, retention |
| `src/execution` | 7 745 | 13 | the ISA, both machines, the `Host` contract, limits, traps, recovery |
| `src/compiler` | 7 359 | 18 | lowering, ~90 checks, plan ordering, the image, the optimizer |
| `src/cli`, `src/definition` | 4 562, 3 763 | 5, 6 | argument grammar, the reports, where 0/1/2 is decided; surface JSON, the expression grammar, the IR, bodies, migrations |
| `src/dependency`, `src/lifecycle` | 4 386, 3 450 | 10, 8 | delta → schedule → cache settle, impact closure; startup verdicts, activation brackets, migration, shutdown, safety |
| `src/transaction`, `src/experience` | 3 241, 1 681 | 5, 5 | read/write sets, the commit decision, idempotency keys; the view tree, layout, repaint, the terminal frame |
| `src/value`, `src/diagnostic` | 1 305, 941 | 6, 4 | typed literals, the exact decimal, comparisons; the code table, locations, the report shape |
| `src/identity`, `src/lib.rs`, `src/main.rs` | 533, 370 | 5, 2 | stable symbols, paths, fingerprints; the map, the direction, the Safety table; one call |

**Pull this thread** — one write, from a keystroke to a byte on disk:

```text
main.rs → cli::run_from_env → cli/run.rs          parse a call, read args at declared types
        → lifecycle::startup                     one verdict for one directory
        → Opened::activate → execution::call     the plan retires instructions against a Host
        → transaction::Transaction::commit       may this write set become the state?
        → memory::Store                          append the frame, then invalidate
        → dependency::{schedule, cache}          which derived answers the write reached
        → experience::{tree, layout}             which rows a frame repaints
        → lifecycle::shutdown                    verify, checkpoint, report `closed`
```

**Which suite answers which question** (20 255 lines, 11 files): `cli.rs` (4 136) does the command line behave, including presses and erases; `compile.rs` (1 817) is a definition accepted or refused for the stated reason; `lifecycle.rs` (1 477) what does a directory claim, and may it be carried; `memory.rs` (2 086) does a log survive a kill, and does an index agree; `transaction.rs` (2 504) do two writers and a torn tail decide correctly; `dependency.rs` (2 545) did only the reached answers move; `execution.rs` (2 374) do both machines agree, and do the budgets stop work; `experience.rs` (1 054) is a frame laid out from identity and painted from answers; `image.rs` (814) and `optimize.rs` (337) is the image ordered, and does the optimizer retire work; `performance.rs` (1 111) what each phase actually costs, as counts not timings.

**Learn it by breaking it** — every one of these was run: edit a copy of `examples\ledger.uar`, then `uar compile <file>`. A body that `set`s a property the unit does not declare gives `UAR201 … unit 'ledger.unit.account' has no property 'nickname'`, located at `operations.open_account.body[1]`; dropping `unit:entry` from `post_entry`'s `writes` gives `UAR506` once per statement — the create and both sets — each naming its own `body[n]`; giving the `query` a `writes` list, or pointing the view's button at it, gives `UAR502` — *declares writes, so it is not read-only*, *an interaction must reach state through a command*; a key the format does not know gives `UAR101 <document>: unknown field 'garbage'`, refused rather than ignored; and renaming a property with no `migrations` step still compiles, while the *store* is refused at open (`UAR035`). Chapter 13 of the book walks a longer list of these, one edit at a time.

## 14. Examples and fixtures

| Path | What it teaches |
|---|---|
| [`examples/ledger.uar`](examples/ledger.uar) | the §1 application: two units, one derived total, one capped constraint, three bodies and a pressable button — the smallest document that exercises every engine |
| [`book/plants.uar`](book/plants.uar) | the app *The Little UAR Book* builds chapter by chapter: two units, `sum(waters.ml)` as the derived total, a unique name, a precondition, two capabilities and one list view with a button |
| [`examples/shop.uar`](examples/shop.uar) | the whole language: a unique author-supplied identity, a property derived along a relation, an `n:n` relation carrying attributes, constraints of both severities, three capabilities, two views and five bodies — including the `refuse` that protects inventory |
| [`examples/shop_v2.uar`](examples/shop_v2.uar) | the same shop one schema step later, with a declared rename |
| [`tests/fixtures/valid.uar`](tests/fixtures/valid.uar), [`restock.uar`](tests/fixtures/restock.uar) | the smallest document that compiles (1 unit, 2 properties) — start a new app from this; and operations with no body, so an optimizer retirement is impossible to claim |
| [`tests/fixtures/fold.uar`](tests/fixtures/fold.uar) | four literal pairs — a derived field `count * (12 - 2)`, a precondition and one write per command — which is where the optimizer's fold is actually counted (`removed: 8`, pinned in `tests/optimize.rs`) |
| [`tests/fixtures/broken.uar`](tests/fixtures/broken.uar), [`rejected.uar`](tests/fixtures/rejected.uar) | what a refusal looks like |

## 15. The project's own rules (so your change is accepted first time)

1. **No new dependencies.** The runtime must not become a framework host; every subsystem is in-crate on purpose (`Cargo.toml` says so in a comment).
2. **One directory per subsystem, one file per concern.** A new capability joins an engine, it does not create a `utils` module.
3. **Doc comments explain the decision, not the syntax.** Every module opens with *why this exists and what it must never own* — write that paragraph before the code.
4. **Tests are sentences.** `a_press_writes_only_through_a_commit`, `the_shop_story_runs_through_the_commands_a_person_would_type`. A test name that does not read as a claim about the product will get rewritten.
5. **Numbers in reports are asserted exactly.** `tests/optimize.rs` asserts `Optimized { ran: true, removed: 8 }`, not `removed >= 1` — a loosened assertion is a weakened test. When a change moves a number, update the assertion and say why in a comment.
6. **Every gate in §3 before a change lands:** build, test, fmt, clippy, docs. `clippy::all` is denied in `Cargo.toml` and docs are `-D warnings`, so an unresolved intra-doc link is a build failure.
7. **Verification lives in Rust.** Shell helper scripts are not how this project is checked; an end-to-end claim belongs in `tests/`, and `cargo test` is the entry point. Documentation that prints a number is held to the same rule — §1 is a test.
