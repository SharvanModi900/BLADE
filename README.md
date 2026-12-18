# UAR — Unified Application Runtime

One application model, one process, one executable. You declare an application in a single JSON
document — its data, its rules, its permissions, its operations and its screens — and `uar` compiles
it, runs it, journals it durably and paints it in your terminal. There is no generated code, no
migration runner, no schema file and no server: the definition *is* the application, and the runtime
owns everything below it.

```
PS D:\UAR> cargo run -- status
milestone 8/8: identity, types, IR, parser, semantic validation, an optimizing compiler, …
```

- **Status:** milestone 8 of 8. 723 tests, 0 failing. Two dependencies (`serde`, `serde_json`).
- **Toolchain:** Rust 2024 edition, `rust-version = 1.85`. No nightly, no build scripts, no codegen.
- **Layout:** one directory per subsystem, one file per concern — the directories are the architecture.

---

## 1. Read this first if you are coming from PowerShell

Almost every "the docs are wrong" report on this project is one of these three:

**1. A variable holding a path is not a command.** `$e compile x` is PowerShell reading `$e` as an
expression and then finding a stray word. Prefix the call with the call operator `&`:

```powershell
$e = ".\target\debug\uar.exe"
& $e compile examples\shop.uar          # right
$e compile examples\shop.uar            # Unexpected token 'compile' in expression or statement
```

**2. `&&` does not exist here; use `;`.** And read the exit code with `$LASTEXITCODE` *immediately*
after the call — a pipe through `Select-Object` reports on the pipeline, not on `uar`:

```powershell
& $e run examples\shop.uar list_products --as shopper --state .\book
"exit=$LASTEXITCODE"                     # 0 accepted, 1 the app refused, 2 the command could not run
```

**3. `→`, `—` and `'` arrive as `ΓåÆ` / `ΓÇö` in a default console.** The program writes UTF-8; the
console is reading it as CP1252. Fix the session, not the program:

```powershell
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; chcp 65001 | Out-Null
```

Nothing else about UAR is shell-specific. `cmd.exe`, PowerShell 7, Windows Terminal, Git Bash and
Linux/macOS shells all work, and every example below is plain command lines.

---

## 2. Build and check it

```powershell
cd D:\UAR
cargo build                                     # produces target\debug\uar.exe
cargo test                                      # 723 tests: 463 unit + 260 integration
cargo test --test cli -- --nocapture            # the end-to-end story, run against the real binary
cargo fmt --check                               # formatting
cargo clippy --all-targets -- -D warnings       # lints (clippy::all is denied in Cargo.toml)
$env:RUSTDOCFLAGS = "-D warnings"; cargo doc --no-deps --document-private-items   # docs must build clean
```

`cargo test` is the honest answer to "is this working". The `cli` suite does not call into the
library — it spawns the real `uar.exe` (`env!("CARGO_BIN_EXE_uar")`) and asserts on its exit codes,
stdout, stderr and the bytes its store ends up holding. If `cargo test` is green, the binary you just
built behaves exactly as documented here.

---

## 3. Five minutes to your own application

Create `book.uar`, then run it. Nothing else is required — no project file, no `main.rs`, no install.

```jsonc
{
  "format": "uar/1",
  "app": { "name": "ledger", "version": "0.1.0" },
  "units": [
    { "name": "account", "title": "name", "properties": [
        { "name": "name", "type": "text(40)", "required": true, "unique": true },
        { "name": "balance", "type": "int", "derived": "sum(holds.amount)" } ] },
    { "name": "entry", "title": "memo", "properties": [
        { "name": "memo", "type": "text(80)", "required": true },
        { "name": "amount", "type": "int", "required": true } ] }
  ],
  "relations": [
    { "name": "holds", "from": "account", "to": "entry", "cardinality": "1:n",
      "on_delete": "cascade", "on_delete_inverse": "restrict" } ],
  "constraints": [
    { "name": "entry_is_within_a_million", "on": "unit:entry", "check": "amount <= 1000000",
      "message": "one entry is capped, so a typo is not a fortune", "severity": "error" } ],
  "capabilities": [
    { "name": "reader", "operations": ["list_accounts"] },
    { "name": "keeper", "operations": ["list_accounts", "open_account", "post_entry"] } ],
  "operations": [
    { "name": "list_accounts", "mode": "query", "requires": "reader", "reads": ["unit:account"],
      "outputs": [ { "name": "name", "type": "text(40)" }, { "name": "balance", "type": "int" } ],
      "idempotent": true },
    { "name": "open_account", "mode": "command", "requires": "keeper", "writes": ["unit:account"],
      "inputs": [{ "name": "name", "type": "text(40)", "required": true }],
      "outputs": [{ "name": "name", "type": "text(40)" }],
      "precondition": "len(name) >= 1", "idempotent": false,
      "body": [ { "create": "account", "as": "acc" },
                { "set": "acc.name", "to": "name" },
                { "return": ["acc.name"] } ] },
    { "name": "post_entry", "mode": "command", "requires": "keeper",
      "reads": ["unit:account", "unit:entry", "rel:holds"], "writes": ["unit:entry", "rel:holds"],
      "inputs": [ { "name": "account_name", "type": "text(40)", "required": true },
                  { "name": "memo", "type": "text(80)", "required": true },
                  { "name": "amount", "type": "int", "required": true } ],
      "outputs": [{ "name": "balance", "type": "int" }],
      "precondition": "len(memo) >= 1", "idempotent": false,
      "body": [ { "find": "account", "as": "acc", "where": "acc.name == account_name" },
                { "create": "entry", "as": "line" },
                { "set": "line.memo", "to": "memo" },
                { "set": "line.amount", "to": "amount" },
                { "link": "holds", "from": "acc", "to": "line" },
                { "return": ["acc.balance"] } ] }
  ],
  "views": [
    { "name": "book", "unit": "account", "kind": "list", "elements": [
        { "kind": "heading", "name": "title", "label": "Accounts" },
        { "kind": "table", "name": "grid", "bind": "account" },
        { "kind": "status", "name": "total", "bind": "balance" },
        { "kind": "button", "name": "post", "label": "Post entry", "operation": "post_entry" } ] }
  ]
}
```

Now use it. This session is real — these are the numbers this document's author saw:

```powershell
& $e compile book.uar
# accepted: ledger (2 unit(s), 1 relation(s), 3 operation(s), 0 warning(s))

& $e run book.uar open_account name=Rent --as keeper --state .\book
# executed  open_account  on ledger 0.1.0  via interpreter
#   name    Rent
#   written 2 record(s) committed: read version 0, produced 1, 89 frame byte(s), 3 read fact(s) validated

& $e run book.uar post_entry account_name=Rent memo=flat amount=1200 --as keeper --state .\book
# executed  post_entry …  balance  1200
#   because derived 'ledger.prop.account.balance' for account #1 because a link of 'ledger.rel.holds'

& $e ui book.uar --state .\book --view book
# view book (list) of ledger.unit.account
#   Accounts
#   grid  1 row(s)
#    row                  total
#    #98943be865026e75:1   1200
#   [Post entry]

& $e run book.uar post_entry account_name=Rent memo=oops amount=9999999 --as keeper --state .\book
# error[UAR018] operations.post_entry: TX.VERIFY: one entry is capped, so a typo is not a fortune
# written nothing: the activation was undone and the log was never written       → exit 1

& $e run book.uar post_entry account_name=Rent memo=caps amount=5 --as reader --state .\book
# error[UAR012] operations.post_entry: CAP.CHECK: the caller does not hold 'ledger.cap.keeper'   → exit 1

& $e ui book.uar --state .\book --view book --press post --arg account_name=Rent --arg memo=power --arg amount=-80 --as keeper
# press  'post' → ledger.op.post_entry  committed  v2 → v3  4 record(s), 166 byte(s)  1 answer(s) reached, 0 dropped
# closed     version 3 (3 transaction(s), 0 record(s) staged-and-discarded, 469 byte(s) of log), checkpoint …\snapshot-000000000003.uam
#   … and the frame below it now reads 1120, because the write reached that one row

& $e memory book.uar --state .\book
# verified  '…\book' at version 3 (3 transaction(s), 10 record(s), 469 byte(s))

& $e erase --state .\book --confirm ledger
# erased     '…\book' (0x1bff68526d8459df at 0.1.0): 469 byte(s) of journal, 1 checkpoint(s)
```

Notice what you did **not** write: no insert statement, no `SELECT`, no migration file, no cache
invalidation, no UI code, no persistence layer, no "total" accumulator. `balance` is a *declaration*,
and the Dependency Engine decides which accounts a write invalidates.

---

## 4. Command reference

| Command | What it does | Needs `--state`? |
|---|---|---|
| `uar compile <file>` | Parse, lower, type and check a definition. Exit 0 only if it is activatable. | no |
| `uar dump <file>` | The canonical UAR-IR dump: one stable identity per concept. | no |
| `uar image <file>` | The compiled execution image: plan order, then instructions per operation. | no |
| `uar info <file>` | What the definition declares, as counts. | no |
| `uar status` | How far this build's implementation actually reaches (one line of truth). | no |
| `uar help`, `uar -V` | Usage; version + status. | no |
| `uar run <file> <operation> [name=value…]` | Execute one operation. With `--state`, inside one transaction over a journaled store. | optional |
| `uar memory <file> [--keep <n>]` | Audit a store: version, every transaction and what each believed it read, recovery, the state the file produces. | required |
| `uar ui <file> --view <name> …` | Paint one frame of one view from a store that exists; `--press` invokes the button's operation. | required |
| `uar erase --confirm <app>` | Destroy one store's journal and checkpoints. The only deletion in the build. | required |

### Options, and the commands that are allowed to accept them

UAR refuses a flag where the flag would do nothing. `uar compile --engine bytecode` exits 2 rather
than pretending it exercised the VM. This is a designed behaviour, not pedantry: an option accepted
where it has no effect is a lie about what ran.

| Option | Accepted by | Meaning |
|---|---|---|
| `--json` | every command | exactly **one** JSON document on stdout, even for a bad command line |
| `--state <dir>` | `run`, `memory`, `ui`, `erase` | the directory holding this application's state |
| `--engine interpreter\|bytecode` | `run` | which of the two machines retires the instructions |
| `--max-steps <n>` | `run` | instructions the activation may retire (default 100 000) |
| `--max-depth <n>` | `run` | how far one read may nest into another derivation (default 64) |
| `--max-rows <n>` | `run` | largest set a call may materialise (default 10 000) |
| `--max-impact <n>` | `run` | largest derived answer a single write may reach (default 1 000) |
| `--key <text>` | `run` | idempotency key: needs `--state` and an operation declaring `"idempotent": true` with `mode: "command"` |
| `--as <capability>` | `run`, and `ui --press` | hold this capability for the call (repeatable) |
| `--no-optimize` | `run`, `image` | build the artifact without the optimizer, to compare folded vs. unfolded |
| `--view <name>` | `ui` | the view to paint (required by `ui`) |
| `--select <n>` | `ui` | which shown row to stand on (default the first) |
| `--width <n>` | `ui` | characters the frame must fit (default 72) |
| `--diff <dir>` | `ui` | paint the same view from a second store, treat it as the later frame, print the lines that moved |
| `--press <element>` | `ui` | the button to invoke, by element name or identity path |
| `--arg name=value` | `ui` | an argument for the pressed button's operation (repeatable) |
| `--confirm <app>` | `erase` | the application whose store you are telling it to destroy |
| `--keep <n>` | `memory` | how many checkpoints to retain (floor 2; an ask below the floor is clamped and *reported* as clamped) |

### Exit codes

| Code | Name | Meaning |
|---|---|---|
| `0` | accepted | the call ran and the engines said yes (or a report found nothing wrong) |
| `1` | rejected | the command line was fine; **the application or the store refused** — `UAR012`, `UAR013`, `UAR018`, `UAR050`, a failed `--diff` comparison |
| `2` | cannot run | a mistake in the invocation — missing file, unknown operation, an option that flag cannot carry |

Diagnostics go to stderr; stdout carries only the requested data or verdict. `--json` is the
exception: it folds everything into one document and leaves stderr empty.

---

## 5. The definition document

Top-level blocks: `format`, `app`, `migrations`, `units`, `relations`, `constraints`, `capabilities`,
`operations`, `views`. Unknown keys are refused (`UAR101`) rather than ignored — a misspelled
`"scle": 2` must not quietly mean "no scale".

### 5.1 Types

Short form and long form both parse: `"text"` ≡ `{ "type": "text" }`.

| Type | Spelling | Notes |
|---|---|---|
| bool | `"bool"` | |
| int | `"int"` | `min`, `max`, `default` |
| decimal | `"decimal(2)"` or `{ "type": "decimal", "scale": 2 }` | exact, never a float; a literal like `"0.00"` is a string in the document on purpose (`UAR104` refuses float literals) |
| text | `"text"` or `"text(64)"` | length-bounded |
| bytes | `"bytes"` | |
| date / timestamp | `"date"`, `"timestamp"` | author-supplied; there is **no** `now()` (`UAR702`) |
| enum | `{ "type": "enum", "values": ["a", "b"] }` | `UAR305` empty, `UAR306` duplicate variant, `UAR205` unknown variant in a rule |
| list | `{ "type": "list", "item": { "type": "text", "max": 16 } }` | indexed in expressions as `tags[0]` |
| unit reference | `{ "type": "unit", "unit": "product" }` | |

Property attributes: `required`, `default`, `unique` (an indexed, author-supplied identity — see
`sku` in the shop), `min`, `max`, `derived`, `optional`, `doc`. A `derived` property is never stored
(`UAR309` refuses `derived` + `default`, `UAR512` refuses a body writing one, `UAR039` refuses a store
that kept one).

### 5.2 Relations

```jsonc
{ "name": "holds", "from": "account", "to": "entry", "cardinality": "1:n",
  "on_delete": "cascade", "on_delete_inverse": "restrict",
  "attributes": [ { "name": "added_rank", "type": "int" } ] }
```

`on_delete` / `on_delete_inverse` take `restrict`, `cascade` or `detach`. `cardinality` is `1:1`, `1:n`,
`n:1` or `n:n` (or `one_to_one`, `one_to_many`, `many_to_one`, `many_to_many`). Cascading cycles are
refused (`UAR214`). Relation attributes are declared on the relation and read in expressions as
`this.added_rank`.

### 5.3 Constraints

```jsonc
{ "name": "listed_needs_price", "on": "unit:product",
  "check": "not listed or price > 0.00", "message": "a listed product must have a price above zero",
  "severity": "error" }
```

`on` is `unit:<name>` or `rel:<name>`. `severity: "warning"` still runs the check but does not refuse
the write — and reports `UAR401` at compile time so you cannot forget which one you chose.
A constraint compares the state a call *would leave*, so violating one is `UAR018`, exit 1.

### 5.4 Operations and the footprint

```jsonc
{ "name": "post_entry", "mode": "command", "requires": "keeper",
  "reads": ["unit:account", "rel:holds"], "writes": ["unit:entry", "rel:holds"],
  "inputs": [...], "outputs": [...], "precondition": "len(memo) >= 1",
  "idempotent": false, "body": [ ... ], "doc": "why this is the shape it is" }
```

- `mode: "query"` may not declare `writes`, may not be pressed by a button, and takes no version.
- `mode: "command"` must declare what it writes. **A body may only touch its declared footprint**:
  a write outside it is refused at compile time (`UAR506`), an undeclared read too (`UAR507`).
- `requires` names a capability. An operation with none is reported `UAR501` as unprotected.
- `precondition` is the *caller's* promise; breaking it is `UAR013` with `TX.GUARD`/`CAP.CHECK`
  semantics. A body's `{"refuse": …}` is the *application's* requirement, mid-body.
- `idempotent: true` is what makes `--key` meaningful. It is a business decision: "delivering the
  same pallet twice is two facts" → false; "replaying this sale after a crash must not create a
  second one" → true.
- An operation that declares writes but no body is `UAR508` — since milestone 8 a command must
  actually state how it changes the world.

### 5.5 Bodies: the ten statements

```jsonc
{ "find": "account", "as": "acc", "where": "acc.name == account_name" }  // exactly one row, or the call refuses
{ "create": "entry", "as": "line" }
{ "set": "line.amount", "to": "amount" }
{ "unset": "line.memo" }
{ "link": "holds", "from": "acc", "to": "line" }
{ "unlink": "holds", "from": "acc", "to": "line" }
{ "erase": "line" }                              // cascading comes from the relation, not from here
{ "if": "acc.balance > 0", "then": [ … ], "else": [ … ] }
{ "refuse": "row.available < quantity", "message": "the shop does not hold that many" }
{ "return": ["acc.balance"] }                    // by name, ordered by the declared outputs
```

Grammar notes: `find`/`create` introduce the name used by every later statement in that body
(`UAR511` for an unknown name); `where` must compare exactly one field of the collection against one
value (`UAR513`); bodies nest to a bounded depth (`UAR509`); an operation declaring outputs whose
names no `return` binds is `UAR510`.

### 5.6 Migrations

Renaming a property is not cosmetic: identity is a fingerprint of the declaration path, so
`product.stock` → `product.stock_on_hand` mints a new symbol and every stored cell now names a
concept the current version does not declare (`UAR035`). You say the step instead of hoping:

```jsonc
{ "format": "uar/1",
  "app": { "name": "shop", "version": "0.2.0" },
  "migrations": [
    { "from": "0.1.0", "to": "0.2.0",
      "renames": [ { "from": "product.stock", "to": "product.stock_on_hand" } ],
      "doc": "one concept, one new name" } ] }
```

Then `uar run <v2 file> --state <directory written by v1> …` reports `lifecycle migrated` and carries
the store in **one** transaction: the renamed cells plus one `Upgraded` record, instances and edges
untouched. Rules that are enforced, not suggested: one step per run; a rename whose value no longer
fits its new declaration refuses; renaming a **unit** or a **relation** is refused (`UAR082`) because
instance and edge identity embed them; changing a **type** is not a rename at all — conversion needs
an expression per rename, which is deliberately not built; an *undeclared* rename stays the plain
`UAR035` refusal, so nothing moves on an inference. `examples/shop_v2.uar` is the worked example.

### 5.7 Views

```jsonc
{ "name": "counter", "unit": "product", "kind": "list", "elements": [
    { "kind": "heading", "name": "title", "label": "Stock on hand" },
    { "kind": "table",   "name": "grid",  "bind": "product" },
    { "kind": "status",  "name": "avail", "bind": "available" },
    { "kind": "button",  "name": "sell",  "label": "Record purchase", "operation": "record_purchase" } ] }
```

`kind` is `list` or `form`; element kinds are `heading`, `field`, `table`, `status`, `button`.
`bind` names a property (or a unit, for a table); `writable: true` marks the field a caller may edit;
`operation` makes a button pressable. Layout is computed from **element identity**, not position, so
inserting a heading above a status does not shuffle the frame (`UAR601`/`UAR602`/`UAR603`/`UAR604`
refuse a bad declaration at compile time).

`uar ui` paints one frame per process: there is no event loop, no keyboard and no selection that
outlives the invocation, and the store is opened read-only. `--press` is the one exception, and it
changes state **only** by invoking the operation its button declares — through the same transaction
path `run` uses. A press is also the one session `ui` closes: the log is verified, checkpointed and
reported (`closed …`), and that checkpoint only buys the next process a shorter replay.

---

## 6. Expressions

Constraints, derived properties, defaults, preconditions and view bindings are **one language**,
parsed by one parser into one AST — that is what lets the Dependency Engine answer "which concepts
does this read?" the same way for all five.

- **Operators:** `and`, `or`, `not`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `+`, `-`, `*`, `/`, `%`,
  unary `-`, index `tags[0]`, dotted paths (`this.price`, `purchase.quantity`, `holds.amount`).
- **Functions (a closed list — anything else is `UAR702`):**
  `count`, `exists`, `sum`, `min`, `max`, `abs`, `round`, `len`, `coalesce`, `upper`, `lower`,
  `starts_with`, `contains`, `is_set`, `div`, `div_down`, `div_even`.
  Arity: `coalesce` 2–8; `min`/`max`/`starts_with`/`contains` exactly 2; `div*` exactly 3
  (`div(num, den, scale)` rounds half away from zero, `div_down` truncates, `div_even` rounds half to
  even — division of decimals must state its rounding, or it is `UAR505`).
- **No ambient time and no randomness.** There is no `now()`, no `rand()`. A value that depended on a
  wall clock would change when nothing in the application changed, which breaks incremental
  recomputation and replay-after-crash. Time enters as an operation input you supply.
- **Limits:** 4 096 characters per expression (`UAR704`); a derived-property cycle is `UAR800`,
  nesting beyond the compiler's proof is `UAR801`.

---

## 7. State on disk

`--state <dir>` is one application's directory and nothing else.

| File | What it is |
|---|---|
| `state.uamj` | the journal: append-only frames of records (`Create`, `Set`, `Unset`, `Link`, `Unlink`, `Erase`, `Executed`, `Upgraded`), each frame naming the version it read from and the one it produced |
| `snapshot-<version:010>.uam` | a recovery point. `uar ui --press` writes one when it closes; `uar memory --keep <n>` prunes to a floor of two |

Guarantees that are tested, not asserted:

- **A transaction is all of it or none of it.** A refused call leaves the log byte-identical — several
  tests assert exactly that by comparing the file before and after.
- **One writer wins.** A commit whose believed version the log no longer acknowledges is refused
  (`UAR050`/`UAR051`) *before* a byte is appended, and the report tells you whether asking again can
  help (`memory.written.retry`).
- **A torn tail costs one transaction.** A kill mid-append loses the last frame and nothing else.
- **`--key` makes a retry a read.** The second call does not activate: no version, no frame, the
  stored answer is printed.
- **A store says where it is by replaying.** Version and state are derived from the records, never
  from a header field that could lie. `STORE_FORMAT` is `4`; a directory written by another storage
  format is refused (`UAR080`/`UAR032`), not half-read.
- **A directory is decided once.** Every report prints one word: `fresh`, `current`, `migrated` or
  `refused`. `run` initializes a directory; `memory` and `ui` refuse an empty one rather than certify
  a zero as the application's answer; `erase` refuses one because it has nothing to destroy.

---

## 8. Diagnostics: which number means what

Every refusal carries a code (`UARnnn`), a location spelled the way your document spells it
(`operations.post_entry`, `constraints.wish_rank_is_within_ten`, `units.product.properties.sku`), a
message and usually a hint. Bands have exactly one owner:

| Band | Owner | Examples |
|---|---|---|
| `UAR100`–`104` | surface format | malformed, unknown field, missing field, bad value, float literal |
| `UAR110`–`112` | identity | name conflict, invalid name, invalid version |
| `UAR200`–`214` | resolution | unknown unit/property/relation/operation/capability, endpoint missing, empty unit, cascade cycle |
| `UAR300`–`309` | typing | mismatch, incompatible operand, ambiguous number, scale exceeded, unique unsupported, derived + default |
| `UAR400`–`403` | constraints | non-boolean check, unreferenced (`UAR401`, the warning you will see on `shop.uar`), unknown `on`, missing scope |
| `UAR500`–`513` | operations | unprotected, output on a query, body outside footprint (`UAR506`), undeclared read (`UAR507`), writes derived (`UAR512`), bad find rule (`UAR513`), unbound output (`UAR510`) |
| `UAR600`–`604` | views | unknown unit, unresolved bind, non-writable bind, duplicate field, unsupported widget |
| `UAR700`–`704` | expressions | unexpected token, unterminated, unknown function, arity, too long |
| `UAR800`–`802` | dependency (static) | cycle, depth, ungrounded source |
| `UAR900`–`902` | image | undeclared read, step limit, unresolved reference |
| `UAR000`–`029` | execution | stale image, step/depth/row limits, missing argument (`010`), argument type (`011`), capability denied (`012`), guard failed (`013`), effect denied (`017`), constraint violated (`018`), panic (`020`) |
| `UAR030`–`049` | memory | unreadable, format unsupported, scheme mismatch, app mismatch (`034`), version mismatch (`035`), record corrupt, field undeclared, derived stored, identity reused, edge dangling, digest mismatch, index diverged, record too large, logic changed (`046`, the definition-fingerprint warning) |
| `UAR050`–`059` | transaction | version conflict, log spliced, not open, log short, undo incomplete, idempotency conflict (`055`) |
| `UAR060`–`069` | dependency (runtime) | impact limit (`060`), order disagrees, answer stale/diverged/uncommitted |
| `UAR070`–`079` | experience | frame too wide (`070`), select stale (`071`) |
| `UAR080`–`083` | lifecycle | format unmigratable, alias ambiguous, rename unsupported, migration incomplete |

A useful invariant: **a reserved code that nothing can fire fails the build.**
`tests/compile.rs::every_reserved_code_is_triggered_or_explained` is the test, so this table cannot
rot into fiction.

---

## 9. Architecture, and where to read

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

The rules that make this coherent, each enforced somewhere:

- `definition::ir` never learns that a document existed; nothing below `definition` knows a compiler
  exists; nothing above it mutates an IR.
- `execution` talks to state **only** through `execution::Host`. `memory::Store` and
  `execution::LiveState` are the two implementations, which is why `uar run` with and without
  `--state` needs no special-casing.
- `transaction` is the only subsystem allowed to ask *whether* a write set may become the state;
  there is no `commit` on `Host` and there never will be.
- `memory` may ask `dependency` what a write reached; `dependency` imports neither.
- `experience` imports no `memory`, no `transaction`, no `dependency`. A renderer that could reach
  state would be a second route to it.
- `lifecycle` sits above `memory`, `transaction`, `execution` and `definition`, and is the only place
  that combines a storage format with a definition. Nothing below it asks it a question —
  `tests/lifecycle.rs::nothing_below_lifecycle_asks_lifecycle_a_question` reads the source to prove
  it.

| To understand… | Read |
|---|---|
| the whole design in prose | [`src/lib.rs`](src/lib.rs) (module map, direction of dependency, Safety table, gaps) |
| what a definition may say | [`src/definition/surface.rs`](src/definition/surface.rs), [`src/definition/statement.rs`](src/definition/statement.rs) |
| why an operation may not touch X | [`src/compiler/check/`](src/compiler/check) (`bodies.rs`, `operations.rs`, `resolution.rs`, `migrations.rs`) |
| what a body costs | [`src/compiler/image/plan.rs`](src/compiler/image/plan.rs) |
| how two machines agree | [`src/execution/interp.rs`](src/execution/interp.rs), [`vm.rs`](src/execution/vm.rs), [`call.rs`](src/execution/call.rs), [`host.rs`](src/execution/host.rs) |
| how a log recovers | [`src/memory/journal.rs`](src/memory/journal.rs), [`snapshot.rs`](src/memory/snapshot.rs), [`src/transaction/tx.rs`](src/transaction/tx.rs) |
| why only one row repainted | [`src/dependency/schedule.rs`](src/dependency/schedule.rs), [`cache.rs`](src/dependency/cache.rs) |
| how a frame is laid out | [`src/experience/tree.rs`](src/experience/tree.rs), [`layout.rs`](src/experience/layout.rs) |
| what a directory is | [`src/lifecycle/startup.rs`](src/lifecycle/startup.rs), [`activation.rs`](src/lifecycle/activation.rs), [`migrate.rs`](src/lifecycle/migrate.rs) |
| how the CLI decides 0/1/2 | [`src/cli/mod.rs`](src/cli/mod.rs), [`run.rs`](src/cli/run.rs), [`ui.rs`](src/cli/ui.rs) |

Also generated: `cargo doc --open` (the same content, hyperlinked, plus every module's own reasoning).

---

## 10. Embedding it in a Rust program

`publish = false`, so depend on it by path:

```toml
[dependencies]
uar = { path = "D:/UAR" }
```

The compiler half is a two-call API and is exact:

```rust
// uar::compile  → Result<ApplicationIr, Failure>          (validated representation only)
// uar::build    → Result<Artifact, Failure>               (ir + execution image)
// uar::build_verbose(&source) → (Option<Artifact>, Diagnostics)   ← keeps the warnings
let source = std::fs::read_to_string("examples/shop.uar")?;
let artifact = uar::build(&source)?;            // .ir and .image, already checked together
```

To open a store the way `uar --state` does, use the Lifecycle Engine rather than `Store::open`
directly — it is the only place that knows the storage format, and it hands you a directory plus a
verdict in one call. The order is `lifecycle::expect(&rt.ir)` (what this definition requires a
directory to claim) → `lifecycle::startup(&rt.ir, path, Opening::ACT)` → `Opened::activate()` →
`Activation::{absorb, staged, commit | rollback}` → `lifecycle::shutdown(store)`.

The tests are the reference implementation for every embedding shape, and they are written as
sentences: [`tests/cli.rs`](tests/cli.rs) drives the binary,
[`tests/lifecycle.rs`](tests/lifecycle.rs) the startup/migration/shutdown path,
[`tests/experience.rs`](tests/experience.rs) frames and presses,
[`tests/transaction.rs`](tests/transaction.rs) torn tails and two writers. When you want to know
"what is this API actually for?", `rg` the test name and read the comment above the call.

---

## 11. Limits, and what is deliberately not built

Short and true:

- **One frame per process.** No event loop, no keyboard, no focus surviving an invocation —
  presentation state is `Rebuilt` by design, so nothing in `experience/` has an encoder.
- **No server.** UAR is a runtime and a CLI. If you want HTTP, you write a thin binary over
  `uar::cli`'s engines; nothing here will decide your transport for you.
- **No locks.** Two processes writing one directory are *detected* after the fact (`UAR050`/`UAR051`)
  and one loses. Preventing it (advisory locks, a single-owner daemon) is not built.
- **No history destruction.** The journal is append-only; `erase` removes a whole store and
  `--keep` prunes checkpoints to a floor of two. There is no truncate.
- **One migration step per run**, and no chain of storage formats to walk.
- **No `MEM.DROP` / `GR.UNLINK` in any shipped definition.** The lowering, both machines and the
  tests run them; `shop.uar` retires products by flipping `listed`, so the surface examples never
  delete a row. `compiler/image/plan.rs` says why the compiler refuses to invent the instructions.
- **No type-changing migration**, no scripting in bodies, no plugins, no async runtime, no
  multi-file applications.

`src/lib.rs`'s "What is real versus proposed" section states the same list with its reasons; when this
README and that section disagree, the crate doc is closer to the code.

---

## 12. Troubleshooting

| You see | It means |
|---|---|
| `Unexpected token 'compile' in expression or statement` | PowerShell needs `& $e …` — see §1 |
| `ΓåÆ`, `ΓÇö` in output | console code page, not the program: `chcp 65001` — see §1 |
| `warning[UAR401] constraints.… only warns` | the constraint is `severity: "warning"`. Expected on `examples/shop.uar`. Diagnostics are on stderr; the exit code did not change |
| `UAR402`, `UAR200`–`205` | a name in your document that nothing declares — the message states which declaration |
| `UAR501 operation is unprotected` | a command with no `requires`: any caller can invoke it. Add a capability |
| `UAR506` / `UAR507` | a body writes/reads outside its declared `writes` / `reads` — declare it, or stop writing it |
| `UAR012 CAP.CHECK` | you passed `--as` a capability that operation does not grant. Exit 1: the app refused |
| `UAR010` / `UAR011` | a required argument missing, or one that is not typed as declared (`price=9.999` against `decimal(2)`) |
| `UAR013` with `LOG.REFUSE` | your own `{"refuse": …}` statement fired; the location names the statement index |
| `UAR018 TX.VERIFY` | a constraint is untrue of the state the call would have left. Nothing was written |
| `UAR035 MEM_VERSION_MISMATCH` | the store is at a schema this build does not match. If it is a rename, declare a `migrations` step (§5.6) |
| `UAR034` from `erase` | your `--confirm` names a different application than the header does. This is the safety working |
| `UAR046 MEM_LOGIC_CHANGED` | a warning: the store's definition fingerprint moved. Same declarations, different logic |
| `UAR050` / `UAR051` | you lost a write race (or the log was spliced). `memory.written.retry` tells you whether asking again can help |
| `UAR080` | that directory was written by another storage format; there is nothing to migrate across |
| exit `2` with "belong to `uar run`" | you passed a run-only flag to a reporting command. Deliberate (§4) |
| `no frame` beside a press | the write committed and durable, and layout then failed. The store did change — read the press block |

When in doubt, add `--json` and read the document: `status`, `trap`, `refusal`, `memory.written`,
`lifecycle.verdict` and `recovered` are the fields that explain any of the above.

---

## 13. Where the examples are

| Path | What it teaches |
|---|---|
| [`examples/shop.uar`](examples/shop.uar) | the whole language: a unique author-supplied identity, a property derived along a relation, an `n:n` relation carrying attributes, constraints of both severities, three capabilities, two views and five bodies — including the `refuse` that protects inventory |
| [`examples/shop_v2.uar`](examples/shop_v2.uar) | the same shop one schema step later, with a declared rename |
| [`tests/fixtures/valid.uar`](tests/fixtures/valid.uar) | the smallest document that compiles (1 unit, 2 properties) — start a new app from this |
| [`tests/fixtures/restock.uar`](tests/fixtures/restock.uar) | operations with no body, so an optimizer retirement is impossible to claim |
| [`tests/fixtures/fold.uar`](tests/fixtures/fold.uar) | a body stating `12 - 2`, which is where the optimizer's fold is actually counted |
| [`tests/fixtures/broken.uar`](tests/fixtures/broken.uar), [`rejected.uar`](tests/fixtures/rejected.uar) | what a refusal looks like |
| `target/learn/ledger.uar` | the §3 app, if it is still on your machine — a scratch copy, not part of the repo |

---

## 14. The project's own rules (so your change is accepted first time)

1. **No new dependencies.** The runtime must not become a framework host; every subsystem is
   in-crate on purpose (`Cargo.toml` says so in a comment).
2. **One directory per subsystem, one file per concern.** A new capability joins an engine, it does
   not create a `utils` module.
3. **Doc comments explain the decision, not the syntax.** Every module opens with *why this exists
   and what it must never own*. Write that paragraph before the code.
4. **Tests are sentences.** `a_press_writes_only_through_a_commit`,
   `the_shop_story_runs_through_the_commands_a_person_would_type`. A test name that does not read as a
   claim about the product will get rewritten.
5. **Numbers in reports are asserted exactly.** `assert_eq!(cost, 78)`, never `assert!(cost < 100)` —
   a loosened assertion is a weakened test. When a change moves a number, update the assertion and say
   why in a comment.
6. **Every gate before a change lands:** `cargo fmt --check`, `cargo test`,
   `cargo clippy --all-targets -- -D warnings`, and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
   --document-private-items`. `clippy::all` is denied in `Cargo.toml`; docs are `-D warnings`, so an
   unresolved intra-doc link is a build failure.
7. **Verification lives in Rust.** Shell helper scripts are not how this project is checked; an
   end-to-end claim belongs in `tests/`, and `cargo test` is the entry point.
