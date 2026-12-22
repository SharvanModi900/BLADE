# UAR — Unified Application Runtime

One application model, one process, one executable. You declare an application in a single JSON document —
its data, its rules, its permissions, its operations and its screens — and `uar` compiles it, runs it, journals
it durably and paints it in your terminal. There is no generated code, no migration runner, no schema file and
no server: **the definition is the application**, and the runtime owns everything below it.

```
PS D:\UAR> cargo run -- status
milestone 8/8: identity, types, IR, parser, semantic validation, an optimizing compiler, execution image, …
```

| | |
|---|---|

| **Dependencies** | two: `serde`, `serde_json`. No async runtime, no codegen, no build scripts |
| **Toolchain** | Rust 2024 edition, `rust-version = 1.85`, stable only |
| **Layout** | one directory per subsystem, one file per concern — the directories *are* the architecture |
| **Specification** | [`docs/UAR_MASTER_PLAN.md`](docs/UAR_MASTER_PLAN.md) is authoritative — [where it came from](docs/UAR_MASTER_PLAN_PROVENANCE.md) |
| **First time here** | [`book/LEARNER_BOOK.md`](book/LEARNER_BOOK.md) — *The Little UAR Book*: 17 short chapters, no jargon, and every line of output was really printed on this machine |

**Contents**

0. [Why this exists](#0-why-this-exists)
1. [Quickstart](#1-quickstart)
2. [Coming from PowerShell](#2-coming-from-powershell)
3. [Build it and check it](#3-build-it-and-check-it)
4. [Commands, options and exit codes](#4-commands-options-and-exit-codes)
5. [The application document](#5-the-application-document)
6. [Expressions](#6-expressions)
7. [State on disk](#7-state-on-disk)
8. [Diagnostics: which number means what](#8-diagnostics-which-number-means-what)
9. [Troubleshooting](#9-troubleshooting)
10. [Architecture, and where to read](#10-architecture-and-where-to-read)
11. [Embedding it in a Rust program](#11-embedding-it-in-a-rust-program)
12. [Limits, and what is deliberately not built](#12-limits-and-what-is-deliberately-not-built)
13. [Learning this codebase](#13-learning-this-codebase)
14. [Examples and fixtures](#14-examples-and-fixtures)
15. [The project's own rules](#15-the-projects-own-rules-so-your-change-is-accepted-first-time)

---

## 0. Why this exists

**The premise.** The point of a runtime — and of AI — is to *end* repetitive work, not to hand the same repetition
from a human to a machine and call it progress. Much of today's software does exactly that: predefined workflows,
hand-written CRUD, configuration that mirrors the schema, a mapper between every pair of layers, a running total
someone must remember to update. Type it yourself and it is drudgery; have a model regenerate it and it is the same
drudgery faster, wrong in a new way, in every project, forever. Machine repetition is still repetition.

The division this project wants is therefore not human-versus-computer but **intent-versus-plumbing**:

| A person decides | The system handles |
|---|---|
| the problem, and what is worth building | the storage, the journal and the recovery |
| the rules that matter, stated as intent | checking those rules on every write, and refusing |
| the decisions that need judgement | recomputing everything a change reaches, and saying why |
| what a screen means | which line of it has to be drawn again |

That is why one `.uar` document declares units, relations, constraints, capabilities, operations and views together,
and why a single runtime owns what five layers would otherwise re-implement per application: no frontend/backend
boundary to keep in step by hand, no ORM, no migration runner, no cache you have to invalidate, no total that can
drift from the rows it totals. DVR is the same argument applied to drawing: the definition says what a view *is*, and
the runtime works out what changed. Neither half asks you to write the repetitive part again.

**What this is deliberately not.** Not an AI wrapper, not an automation tool, not a framework, not a low-code
builder — all of those still expect the repetitive part to be written, by a person or by a model, one app at a time.
UAR tries to delete it. Whether that deletion is possible at the scope claimed here is an open question, so this
README keeps answers and evidence apart: §12 says what is knowingly not built, and every number in this file came
from running a command rather than from an estimate.

---

## 1. Quickstart

If you have never run UAR before, [`book/LEARNER_BOOK.md`](book/LEARNER_BOOK.md) walks this ground one command at
a time and shows the answers. This section is the condensed version for someone who just wants the shape.

Three things matter here, and you author only one of them:

| What | Where | Who creates it |
|---|---|---|
| the **definition** — one `.uar` document | anywhere: `examples\ledger.uar`, `apps\ledger.uar` | you, once |
| the **state** — `state.uamj` + `snapshot-*.uam` | the directory named by `--state`, here `data\ledger` | `uar`, on the first accepted write |
| the **binary** | `target\debug\uar.exe` | `cargo build` |

A definition is a plain input: `uar` re-reads it on every command, so there is no project directory, no
generated code and nothing to install. Do not put one under `target\` — `cargo clean` deletes that tree.
`data\` is git-ignored, which is why the state goes there below.

### 1.1 Build

```powershell
cd D:\UAR
cargo build
$e = ".\target\debug\uar.exe"
```

Every command in this file is written `& $e …`. The `&` is not decoration: in PowerShell a variable holding a
path is an *expression*, and `$e compile x` fails with `Unexpected token 'compile'` (§2).

### 1.2 Declare an application

This is the whole application — 2 units, 1 relation, 1 constraint, 2 capabilities, 3 operations, 1 view. It is
checked in as [`examples/ledger.uar`](examples/ledger.uar), and the listing below is that file exactly, folded to
fit the page. Copy it to `apps\ledger.uar` if you want to edit it into your own application.

```jsonc
{
  "format": "uar/1",
  "app": { "name": "ledger", "version": "0.1.0" },
  "units": [
    { "name": "account", "title": "name", "properties": [
        { "name": "name", "type": "text(40)", "required": true, "unique": true },
        { "name": "closed", "type": "bool", "required": true, "default": false },
        { "name": "balance", "type": "int", "derived": "sum(holds.amount)",
          "doc": "Never stored: it is the sum of the entries the relation points at." } ] },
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

### 1.3 Run it

Nine commands. The output below is what this build actually printed — `#` marks the program's own lines, with a
few blocks trimmed to the ones that carry a number — and `cargo test --test cli the_readme_walkthrough` re-runs
all nine against the binary and asserts every number, so this page cannot quietly drift from the code.

```powershell
$f = "examples\ledger.uar"; $s = "data\ledger"

& $e compile $f
# accepted: ledger (2 unit(s), 1 relation(s), 3 operation(s), 0 warning(s))                 → exit 0

& $e run $f open_account name=Rent --as keeper --state $s
# executed  open_account  on ledger 0.1.0  via interpreter
#   name    Rent
#   lifecycle  fresh  (abort restores a clone, 2 checkpoint(s) kept, orderly shutdown required: false)
#   memory     version 1, 1 transaction(s), 138 byte(s) in 'data\ledger'
#   written    2 record(s) committed: read version 0, produced 1, 89 frame byte(s), 3 read fact(s) validated
                                                                                              # → exit 0
& $e run $f post_entry account_name=Rent memo=flat amount=1200 --as keeper --state $s
#   balance  1200
#   written    4 record(s) committed: read version 1, produced 2, 165 frame byte(s), 10 read fact(s) validated
#   reactive   4 change(s) reached 1 answer(s); 0 cached answer(s) dropped
#   because    derived 'ledger.prop.account.balance' for account #1 because a link of 'ledger.rel.holds' …

& $e ui $f --state $s --view book
# view book (list) of ledger.unit.account
#   Accounts
#   grid  1 row(s)
#    row                  total
#    #98943be865026e75:1   1200
#   [Post entry]
#   1 row(s)                                                                                  # → exit 0

& $e run $f post_entry account_name=Rent memo=oops amount=9999999 --as keeper --state $s
# error[UAR018] operations.post_entry: TX.VERIFY: one entry is capped, so a typo is not a fortune
#   written nothing: the activation was undone and the log was never written                  → exit 1

& $e run $f post_entry account_name=Rent memo=caps amount=5 --as reader --state $s
# error[UAR012] operations.post_entry: CAP.CHECK: the caller does not hold 'ledger.cap.keeper'
#   written nothing: the activation was undone and the log was never written                  → exit 1

& $e ui $f --state $s --view book --press post --arg account_name=Rent --arg memo=power --arg amount=-80 --as keeper
# press  'post' → ledger.op.post_entry  committed  v2 → v3  4 record(s), 166 byte(s)  1 answer(s) reached, 0 dropped
# closed     version 3 (3 transaction(s), 0 record(s) staged-and-discarded, 469 byte(s) of log),
#            checkpoint data\ledger\snapshot-000000000003.uam
#    row                  total
#    #98943be865026e75:1   1120          ← the write reached one row, so one row repainted

& $e memory $f --state $s
# verified  'data\ledger' at version 3 (3 transaction(s), 10 record(s), 469 byte(s))
#   recovered  checkpoint data\ledger\snapshot-000000000003.uam at version 3, then 0 transaction(s) / 0 record(s)
#   history    the last 3 transaction(s):
#       v1 (read from v0)
#         create account-1
#         set account-1.name = Rent
#       v2 (read from v1)
#         create entry-1 … set entry-1.amount = 1200 … link account-1-holds->entry-1
#       v3 (read from v2)
#         create entry-2 … set entry-2.amount = -80 … link account-1-holds->entry-2

& $e erase --state $s --confirm shop
# not erased  'data\ledger'
# error[UAR034] store.erase: erase: 'data\ledger' belongs to the application whose identity is
#   0x1bff68526d8459df; `--confirm shop` means 0xf99e5117e30227ea, so this is not the store that name describes
#   help: point --state at this application's own directory                                → exit 1
& $e erase --state $s --confirm ledger
# erased     'data\ledger' (0x1bff68526d8459df at 0.1.0): 469 byte(s) of journal, 1 checkpoint(s)
#   left       every other file in the directory, which this command does not own
```

A name is not authority until it matches the header: `--confirm` has to state the application the directory
actually holds, and a wrong one costs no byte. That is the safety working, not a bug to route around.

### 1.4 What you did not write

No insert statement, no `SELECT`, no migration file, no cache invalidation, no UI code, no persistence layer,
no "running total" accumulator. `balance` is a *declaration*, and the Dependency Engine decides which accounts a
write invalidates and which row a frame repaints.

---

## 2. Coming from PowerShell

Almost every "the docs are wrong" report on this project is one of these three.

**1. A variable holding a path is not a command.** Prefix the call with the call operator `&`:

```powershell
$e = ".\target\debug\uar.exe"
& $e compile examples\shop.uar          # right
$e compile examples\shop.uar            # Unexpected token 'compile' in expression or statement
```

**2. `&&` does not exist in Windows PowerShell 5.1; use `;`.** And read the exit code with `$LASTEXITCODE`
*immediately* after the call — a pipe through `Select-Object` reports on the pipeline, not on `uar`:

```powershell
& $e run examples\shop.uar list_products --as shopper --state data\shop
"exit=$LASTEXITCODE"                     # 0 accepted, 1 the app refused, 2 the command could not run
```

**3. `→` and `—` arrive as `ΓåÆ` / `ΓÇö` in a default console.** The program writes UTF-8; the console is reading
it as CP1252. Fix the session, not the program:

```powershell
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; chcp 65001 | Out-Null
```

Nothing else about UAR is shell-specific. `cmd.exe`, PowerShell 7, Windows Terminal, Git Bash and Linux/macOS
shells all work, and every example here is a plain command line.

---

## 3. Build it and check it

```powershell
cd D:\UAR
cargo build                                     # produces target\debug\uar.exe
cargo test                                      # 724 tests: 463 unit + 261 integration
cargo test --test cli -- --nocapture            # the end-to-end stories, run against the real binary
cargo fmt --check                               # formatting
cargo clippy --all-targets -- -D warnings       # lints (clippy::all is denied in Cargo.toml)
$env:RUSTDOCFLAGS = "-D warnings"; cargo doc --no-deps --document-private-items   # docs must build clean
```

`cargo test` is the honest answer to "is this working?". The `cli` and `lifecycle` suites do not call into the
library — they spawn the real `uar.exe` (`env!("CARGO_BIN_EXE_uar")`) and assert on its exit codes, stdout,
stderr and the bytes its store ends up holding. If `cargo test` is green, the binary behaves exactly as
documented here.

To check one area on its own, use the map in §13. A one-shot sanity check that needs no state at all:

```powershell
& $e -V                                        # uar 0.1.0, then the STATUS line
& $e info examples\shop.uar                     # what the definition declares, as counts
& $e image examples\shop.uar --no-optimize      # the instructions a body became
```

---

## 4. Commands, options and exit codes

| Command | What it does | Needs `--state`? |
|---|---|---|
| `uar compile <file>` | Parse, lower, type and check a definition. Exit 0 only if it is activatable. | no |
| `uar dump <file>` | The canonical UAR-IR dump: one stable identity per concept. | no |
| `uar image <file>` | The compiled execution image: plan order, then instructions per operation. | no |
| `uar info <file>` | What the definition declares, as counts. | no |
| `uar status` | How far this build's implementation actually reaches (one line of truth). | no |
| `uar help`, `uar -V` | Usage; version + status. | no |
| `uar run <file> <operation> [name=value…]` | Execute one operation. With `--state`, inside one transaction over a journaled store; without it, against a transient state that writes nothing. | optional |
| `uar memory <file> [--keep <n>]` | Audit a store: version, every transaction and what each believed it read, recovery, the state the file produces. | required |
| `uar ui <file> --view <name> …` | Paint one frame of one view from a store that exists; `--press` invokes the button's operation. | required |
| `uar erase --confirm <app>` | Destroy one store's journal and checkpoints. The only deletion in the build. | required |

### Options, and the commands allowed to accept them

UAR refuses a flag where the flag would do nothing. `uar compile --engine bytecode` exits 2 rather than
pretending it exercised the VM. That is designed behaviour, not pedantry: **an option accepted where it has no
effect is a lie about what ran.**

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
| `--as <capability>` | `run`, `ui --press` | hold this capability for the call (repeatable) |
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
| `1` | rejected | the command line was fine; **the application or the store refused** — `UAR012`, `UAR013`, `UAR018`, `UAR050`, a failed `--diff`, a losing writer |
| `2` | cannot run | a mistake in the invocation — missing file, unknown operation, an option that command cannot carry — or a `--state` directory that cannot be brought up under this definition (`UAR034`, `UAR047`) |

The line between 1 and 2 is a design claim: a lost write race is the engine refusing (1), not the command line
being wrong (2). Diagnostics go to stderr; stdout carries only the requested data or verdict. `--json` is the
exception: it folds everything into one document and leaves stderr empty.


---

## 5. The application document

Top-level blocks: `format`, `app`, `migrations`, `units`, `relations`, `constraints`, `capabilities`,
`operations`, `views`. Unknown keys are refused at every level (`UAR101`) rather than ignored — a misspelled
`"scle": 2` must not quietly mean "no scale". Verified: adding `"garbage": 7` to an operation refuses the
document with `UAR101 <document>: unknown field 'garbage'`.

### 5.1 Types

Short form and long form both parse: `"text"` ≡ `{ "type": "text" }`.

| Type | Spelling | Notes |
|---|---|---|
| bool | `"bool"` | takes no parameter — `"bool(1)"` is `UAR103` |
| int | `"int"` | `min`, `max`, `default`; takes no parameter |
| decimal | `"decimal(2)"` or `{ "type": "decimal", "scale": 2 }` | exact, never a float. The scale is **required** (bare `"decimal"` is `UAR102`: *scale is part of its type*) and capped by `MAX_DECIMAL_SCALE` (`UAR304`); a literal like `"0.00"` is a string in the document on purpose (`UAR104` refuses float literals) |
| text | `"text"` or `"text(64)"` | length-bounded either way |
| bytes | `"bytes"` or `"bytes(1024)"` | |
| date / timestamp | `"date"`, `"timestamp"` | author-supplied; there is **no** `now()` (`UAR702`) |
| enum | `{ "type": "enum", "values": ["a", "b"] }` | `UAR305` empty, `UAR306` duplicate variant, `UAR205` unknown variant in a rule |
| list | `{ "type": "list", "item": { "type": "text", "max": 16 } }` | indexed in expressions as `tags[0]`; neither the list nor its element may be optional (`UAR103`) — an absent list and an empty list are different facts, and absence inside a collection has no order |
| unit reference | `{ "type": "unit", "unit": "product" }` | naming the unit is required (`UAR102`) |

A name that is not one of these is `UAR103` — `'amunt' is not a UAR type` — because a type the runtime does not
know would otherwise be stored as one it does.

Any type may be made nullable on the **type**, not on the property: `"text?"`, or
`{ "type": "text", "optional": true }`.

A property takes exactly these keys: `name`, `type`, `required`, `unique` (an indexed, author-supplied
identity — see `sku` in the shop), `default`, `derived`, `min`, `max`, `doc`. Anything else is `UAR101` — there
is no `optional` property key, because `"required": false` and a nullable type say different things and only the
second one is written on the type. A `derived` property is never stored: `UAR309` **warns** on `derived` +
`default` (the default would be overwritten by the derivation), `UAR512` refuses a body writing one, `UAR039`
refuses a store that kept one.

### 5.2 Relations

```jsonc
{ "name": "holds", "from": "account", "to": "entry", "cardinality": "1:n",
  "on_delete": "cascade", "on_delete_inverse": "restrict",
  "attributes": [ { "name": "added_rank", "type": "int" } ] }
```

`on_delete` / `on_delete_inverse` take `restrict`, `cascade` or `detach`. `cardinality` is `1:1`, `1:n`, `n:1` or
`n:n` (or `one_to_one`, `one_to_many`, `many_to_one`, `many_to_many`). Cascading cycles are refused (`UAR214`).
Relation attributes are declared on the relation and read in expressions as `this.added_rank`.

### 5.3 Constraints

```jsonc
{ "name": "listed_needs_price", "on": "unit:product",
  "check": "not listed or price > 0.00", "message": "a listed product must have a price above zero",
  "severity": "error" }
```

`on` is `unit:<name>` or `rel:<name>`. `severity: "warning"` still runs the check but does not refuse the write
— and says so at compile time (`UAR401`, *constraint '…' only warns, so state can still reach the condition it
calls undesirable*) so you cannot forget which one you chose. A constraint compares the state a call *would
leave*, so violating one is `UAR018`, exit 1, with nothing written.

### 5.4 Operations and the footprint

```jsonc
{ "name": "post_entry", "mode": "command", "requires": "keeper",
  "reads": ["unit:account", "rel:holds"], "writes": ["unit:entry", "rel:holds"],
  "inputs": [...], "outputs": [...], "precondition": "len(memo) >= 1",
  "idempotent": false, "body": [ ... ], "doc": "why this is the shape it is" }
```

- `mode: "query"` may not declare `writes`, may not be pressed by a button, and takes no version.
- `mode: "command"` must declare what it writes. **A body may only touch its declared footprint**: a write
  outside it is refused at compile time (`UAR506`), an undeclared read too (`UAR507`).
- `requires` names a capability. An operation with none is **warned** about as `UAR501` — *any caller may
  change state* for a command, *exposes every reader to it* for a query. `requires` naming a capability the
  document never declared is `UAR204`.
- `precondition` is the *caller's* promise; breaking it is `UAR013`. A body's `{"refuse": …}` is the
  *application's* requirement, mid-body, and is the same code with a location that names the statement.
- `idempotent: true` is what makes `--key` meaningful. It is a business decision: "delivering the same pallet
  twice is two facts" → false; "replaying this sale after a crash must not create a second one" → true.
- An operation that declares writes but no body is warned about as `UAR508` — a call would open a transaction
  and change nothing. It is a warning rather than a refusal because every definition written before milestone 8
  is in that state; `tests/fixtures/restock.uar` shows the finding.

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

Grammar: `find`/`create` introduce the name every later statement in that body uses (`UAR511` for an unknown
one); `where` must compare exactly one field of the collection against one value (`UAR513`); bodies nest to a
bounded depth (`UAR509`); an operation declaring outputs whose names no `return` binds is `UAR510`.

### 5.6 Migrations

Renaming a property is not cosmetic: identity is a fingerprint of the declaration path, so
`product.stock` → `product.stock_on_hand` mints a new symbol and every stored cell now names a concept the
current version does not declare (`UAR035`). You say the step instead of hoping:

```jsonc
{ "format": "uar/1",
  "app": { "name": "shop", "version": "0.2.0" },
  "migrations": [
    { "from": "0.1.0", "to": "0.2.0",
      "renames": [ { "from": "product.stock", "to": "product.stock_on_hand" } ],
      "doc": "one concept, one new name" } ] }
```

Then `uar run <v2 file> --state <directory written by v1> …` reports `lifecycle migrated` and carries the store
in **one** transaction: the renamed cells plus one `Upgraded` record, instances and edges untouched. Rules that
are enforced, not suggested: one step per run; a rename whose value no longer fits its new declaration refuses;
renaming a **unit** or a **relation** is refused (`UAR082`) because instance and edge identity embed them;
changing a **type** is not a rename at all — conversion needs an expression per rename, which is deliberately
not built; an *undeclared* rename stays the plain `UAR035` refusal, so nothing moves on an inference.
`examples/shop_v2.uar` is the worked example.

### 5.7 Views

```jsonc
{ "name": "counter", "unit": "product", "kind": "list", "elements": [
    { "kind": "heading", "name": "title", "label": "Stock on hand" },
    { "kind": "table",   "name": "grid",  "bind": "product" },
    { "kind": "status",  "name": "avail", "bind": "available" },
    { "kind": "button",  "name": "sell",  "label": "Record purchase", "operation": "record_purchase" } ] }
```

`kind` is `list` or `form`; element kinds are `heading`, `field`, `table`, `status`, `button`. `bind` names a
property (or a unit, for a table); `writable: true` marks the field a caller may edit; `operation` makes a
button pressable. A view is checked while the document is still being read, because a binding is a consumer in
the dependency graph: `UAR600` a view presenting an unknown unit; `UAR601` a table over a scalar, a status over a
collection, or a button that invokes nothing (and a **warning** when an element simply binds nothing, so it shows
no state); `UAR602` a `writable` on a derived or computed binding — *it would be silently discarded* — and a
**warning** on a status, which is read-only by nature; `UAR603` a **warning** for a heading that binds a value it
never renders; `UAR604` an element kind that is not renderable. Layout then comes from **element identity**, not
position, so inserting a heading above a status does not shuffle the frame.

`uar ui` paints one frame per process: there is no event loop, no keyboard and no selection that outlives the
invocation, and a plain paint opens the store read-only. `--press` is the one exception, and it changes state
**only** by invoking the operation its button declares — through the same transaction path `run` uses. A press
is also the one session `ui` closes: the log is verified, checkpointed and reported (`closed …`), and that
checkpoint only buys the next process a shorter replay.

---

## 6. Expressions

Constraints, derived properties, defaults, preconditions and view bindings are **one language**, parsed by one
parser into one AST — that is what lets the Dependency Engine answer "which concepts does this read?" the same
way for all five.

- **Operators:** `and`, `or`, `not`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `+`, `-`, `*`, `/`, `%`, unary `-`,
  index `tags[0]`, dotted paths (`this.price`, `purchase.quantity`, `holds.amount`).
- **Functions (a closed list — anything else is `UAR702`):** `count`, `exists`, `sum`, `min`, `max`, `abs`,
  `round`, `len`, `coalesce`, `upper`, `lower`, `starts_with`, `contains`, `is_set`, `div`, `div_down`,
  `div_even`. Arity: `coalesce` 2–8; `min`/`max`/`starts_with`/`contains` exactly 2; `div*` exactly 3
  (`div(num, den, scale)` rounds half away from zero, `div_down` truncates, `div_even` rounds half to even —
  division of decimals must state its rounding, or it is `UAR505`).
- **No ambient time and no randomness.** There is no `now()`, no `rand()`. A value that depended on a wall
  clock would change when nothing in the application changed, which breaks incremental recomputation and
  replay-after-crash. Time enters as an operation input you supply.
- **Limits:** 4 096 characters per expression (`UAR704`); a derived-property cycle is `UAR800`, nesting beyond
  the compiler's proof is `UAR801`.

---

## 7. State on disk

`--state <dir>` is one application's directory and nothing else.

| File | What it is |
|---|---|
| `state.uamj` | the journal: append-only frames of records (`Create`, `Set`, `Unset`, `Link`, `Unlink`, `Erase`, `Executed`, `Upgraded`), each frame naming the version it read from and the one it produced |
| `snapshot-<version:010>.uam` | a recovery point. `uar ui --press` writes one when it closes; `uar memory --keep <n>` prunes to a floor of two |
| `state.uaml` | the claim. An empty file whose *open handle* is the lock: held for as long as a process is inside the directory, released by the operating system when that process ends for any reason. It is never read for information |

Guarantees that are tested, not asserted:

- **A transaction is all of it or none of it.** A refused call leaves the log byte-identical — several tests
  assert exactly that by comparing the file before and after.
- **One process per directory, by the operating system.** `Store::create` and `Store::open` hold a Windows
  sharing-mode claim (`share_mode(0)`) on `state.uaml` for their whole lifetime, so a second writer — a second
  window, a script, a shell-history retry — is refused with `UAR047` *before* a byte is interpreted. A reporting
  command (`uar memory`, a `uar ui` paint) takes a read-only claim that shares reading: readers coexist, and none
  of them lets a writer in. The kernel closes the handle on a panic or a kill, so there is no stale lock file to
  delete and nothing to repair.
- **One writer wins.** A commit whose believed version the log no longer acknowledges is refused
  (`UAR050`/`UAR051`) *before* a byte is appended, and the report tells you whether asking again can help
  (`memory.written.retry`).
- **One writer per directory, this process included.** A claim cannot order two handles inside one process, so each
  directory carries a writer slot: a transaction holds it across its probe, its verdict, the uniqueness scan and its
  append including `sync_all`, so a second writer waits and is then refused by the log rather than interleaving
  with it. Readers never take the slot — a journal is believed a whole frame at a time, so a read landing beside an
  append reports a torn tail and leaves those bytes standing for the writer that owns them.
- **A unique property has one holder.** A value of a property the definition declared `unique` is checked against
  the whole working graph while the slot is held, so a second live instance claiming it is refused with `UAR056`
  and its write set costs nothing. Erasing the holder releases the value, an absent optional value never collides,
  and a unique *relationship attribute* is refused at compile time instead (`UAR308`), because an edge has no
  identity whose erasure would release the value.
- **A torn tail costs one transaction.** A kill mid-append loses the last frame and nothing else.
- **`--key` makes a retry a read.** The second call does not activate: no version, no frame, the stored answer
  is printed.
- **A store says where it is by replaying.** Version and state are derived from the records, never from a header
  field that could lie. `STORE_FORMAT` is `4`; a directory written by another storage format is refused
  (`UAR080`/`UAR032`), not half-read.
- **A directory is decided once, in one word.** Every report prints `fresh`, `current`, `migrated` or `refused`.
  `run` initializes a directory; `memory` and `ui` refuse an empty one rather than certify a zero as the
  application's answer; `erase` refuses one because it has nothing to destroy.
- **Nothing derived is stored.** A cold process reports `0 answered` and re-derives every answer from the
  records the log proves.

---

## 8. Diagnostics: which number means what

Every refusal carries a code (`UARnnn`), a location spelled the way your document spells it
(`operations.post_entry`, `constraints.wish_rank_is_within_ten`, `units.product.properties.sku`), a message and
usually a hint. Bands have exactly one owner:

| Band | Owner | Examples |
|---|---|---|
| `UAR100`–`104` | surface format | malformed, unknown field, missing field, bad value, float literal |
| `UAR110`–`112` | identity | name conflict, invalid name, invalid version |
| `UAR200`–`214` | resolution | unknown unit/property/relation/operation/capability, endpoint missing, empty unit, cascade cycle |
| `UAR300`–`309` | typing | mismatch, incompatible operand, not a boolean, ambiguous number, scale exceeded, range invalid, unique unsupported, derived + default — a warning (`309`) |
| `UAR400`–`403` | constraints | non-boolean check (`400`); `401` is the *warning-severity* advisory you see on `examples/shop.uar` — its constant is `CONSTRAINT_UNREFERENCED`, its message says *only warns*; unknown `on` (`402`), missing scope (`403`) |
| `UAR500`–`513` | operations | effect unknown (`500`), unprotected — a warning (`501`), query that writes / button that invokes one (`502`, which also **warns** on a command declaring no writes), duplicate field (`503`), input unused (`504`), rounding unstated (`505`), body outside footprint (`506`), undeclared read (`507`), writes with no body — a warning (`508`), too deep (`509`), unbound output (`510`), unknown name (`511`), writes derived (`512`), bad find rule (`513`) |
| `UAR600`–`604` | views | unknown unit (`600`), bind of the wrong shape or a button with no operation (`601`), `writable` over a derived binding (`602`), a heading binding it never shows — a warning (`603`), element kind not renderable (`604`) |
| `UAR700`–`704` | expressions | unexpected token, unterminated, unknown function, arity, too long |
| `UAR800`–`802` | dependency (static) | cycle, depth, ungrounded source |
| `UAR900`–`902` | image | undeclared read, step limit, unresolved reference |
| `UAR000`–`029` | execution | stale image, step/depth/row limits, missing argument (`010`), argument type (`011`), capability denied (`012`), guard failed (`013`), effect denied (`017`), constraint violated (`018`), panic (`020`) |
| `UAR030`–`049` | memory | unreadable, format unsupported, scheme mismatch, app mismatch (`034`), version mismatch (`035`), record corrupt, field undeclared, derived stored, identity reused, edge dangling, digest mismatch, index diverged, record too large, logic changed (`046`, the definition-fingerprint warning), store claimed by another process (`047`), write through a read-only handle (`048`) |
| `UAR050`–`059` | transaction | version conflict, log spliced, not open, log short, undo incomplete, idempotency conflict (`055`), unique value already held (`056`) |
| `UAR060`–`069` | dependency (runtime) | impact limit (`060`), order disagrees, answer stale/diverged/uncommitted |
| `UAR070`–`079` | experience | frame too wide (`070`), select stale (`071`) |
| `UAR080`–`083` | lifecycle | format unmigratable, alias ambiguous, rename unsupported, migration incomplete |

A useful invariant: **a reserved code that nothing can fire fails the build.**
`tests/compile.rs::every_reserved_code_is_triggered_or_explained` is the test, so this table cannot rot into
fiction. The same rule holds the Safety table in [`src/lib.rs`](src/lib.rs) honest: every guarantee there names
the code that states it and the test that fires it.


---

## 9. Troubleshooting

| You see | It means |
|---|---|
| `Unexpected token 'compile' in expression or statement` | PowerShell needs `& $e …` — §2 |
| `ΓåÆ`, `ΓÇö` in output | console code page, not the program: `chcp 65001` — §2 |
| `UAR101` / `UAR103` | a key the surface format does not declare, or one it requires. Nothing is ignored silently |
| `warning[UAR401] constraints.… only warns` | the constraint is `severity: "warning"`. Expected on `examples/shop.uar`. Diagnostics are on stderr; the exit code did not change |
| `UAR402`, `UAR200`–`205` | a name in your document that nothing declares — the message states which declaration |
| `UAR501 operation is unprotected` | a **warning**: a command with no `requires` can be invoked by any caller. Add a capability |
| `UAR506` / `UAR507` | a body writes/reads outside its declared `writes` / `reads` — declare it, or stop writing it |
| `UAR508` | an operation declares writes but no body. Say how it changes the world |
| `UAR012 CAP.CHECK` | you passed `--as` a capability that operation does not grant. Exit 1: the app refused |
| `UAR010` / `UAR011` | a required argument missing, or one that is not typed as declared (`price=9.999` against `decimal(2)`) |
| `UAR013` with `LOG.REFUSE` | your own `{"refuse": …}` statement fired; the location names the statement index |
| `UAR013` with `TX.GUARD` | a `precondition` you asserted about the caller's own claim was false |
| `UAR018 TX.VERIFY` | a constraint is untrue of the state the call would have left. Nothing was written |
| `UAR034` "the state says application …; this application is …" | that directory already holds a **different** application's store — one directory, one application (§7). Use another `--state` path, or erase the old one by the name the message prints |
| `UAR034` from `erase` | your `--confirm` names a different application than the header does. This is the safety working |
| `UAR035 MEM_VERSION_MISMATCH` | the store is at a schema this build does not match. If it is a rename, declare a `migrations` step (§5.6) |
| `UAR046 MEM_LOGIC_CHANGED` | a warning: the store's definition fingerprint moved. Same declarations, different logic |
| `UAR047` "another process holds the store open" | something is inside that directory right now. Finish or close it and ask again — the claim is released by the operating system when that process ends, so there is nothing to delete. If you are sure nothing is running, look for a second window, a scheduled job, or an editor holding `state.uaml` |
| `UAR050` / `UAR051` | you lost a write race (or the log was spliced). `memory.written.retry` tells you whether asking again can help |
| `UAR056` | two live instances would hold one value of a property the definition declared unique. The refusal names the property, the value and both instances; use another value, or erase the row that already has it |
| `UAR080` | that directory was written by another storage format; there is nothing to migrate across |
| exit `2` with "belong to `uar run`" | you passed a run-only flag to a reporting command. Deliberate (§4) |
| `no frame` beside a press | the write committed and is durable, and layout then failed. The store did change — read the press block |

When in doubt, add `--json` and read the document: `status`, `trap`, `refusal`, `memory.written`,
`lifecycle.verdict` and `recovered` are the fields that explain any of the above.

---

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

The rules that make this coherent, each enforced somewhere:

- `definition::ir` never learns that a document existed; nothing below `definition` knows a compiler exists;
  nothing above it mutates an IR.
- `execution` talks to state **only** through `execution::Host`. `memory::Store` and `execution::LiveState` are
  the two implementations, which is why `uar run` with and without `--state` needs no special-casing.
- `transaction` is the only subsystem allowed to ask *whether* a write set may become the state; there is no
  `commit` on `Host` and there never will be.
- `memory` may ask `dependency` what a write reached; `dependency` imports neither `memory` nor `execution`.
- `experience` imports no `memory`, no `transaction`, no `dependency`. A renderer that could reach state would
  be a second route to it.
- `lifecycle` sits above `memory`, `transaction`, `execution` and `definition`, and is the only place that
  combines a storage format with a definition. Nothing below it asks it a question —
  `tests/lifecycle.rs::nothing_below_lifecycle_asks_lifecycle_a_question` reads the source to prove it.
- The optimizer asks `execution::kernel` what a literal pair comes to rather than carrying arithmetic of its
  own: two evaluators drift, and the drift is a plausible business total instead of a crash.

| To understand… | Read |
|---|---|
| the whole design in prose | [`src/lib.rs`](src/lib.rs) (module map, direction of dependency, Safety table, gaps) |
| what a definition may say | [`src/definition/surface.rs`](src/definition/surface.rs), [`src/definition/statement.rs`](src/definition/statement.rs) |
| why an operation may not touch X | [`src/compiler/check/`](src/compiler/check) (`bodies.rs`, `operations.rs`, `resolution.rs`, `migrations.rs`) |
| what a body costs | [`src/compiler/image/plan.rs`](src/compiler/image/plan.rs) |
| how two machines agree | [`src/execution/interp.rs`](src/execution/interp.rs), [`vm.rs`](src/execution/vm.rs), [`call/`](src/execution/call/mod.rs), [`host.rs`](src/execution/host.rs) |
| how a log recovers | [`src/memory/journal/`](src/memory/journal/mod.rs), [`snapshot.rs`](src/memory/snapshot.rs), [`src/transaction/tx/`](src/transaction/tx/mod.rs) |
| why only one row repainted | [`src/dependency/schedule/`](src/dependency/schedule/mod.rs), [`cache.rs`](src/dependency/cache.rs) |
| how a frame is laid out | [`src/experience/tree.rs`](src/experience/tree.rs), [`layout.rs`](src/experience/layout.rs) |
| what a directory is | [`src/lifecycle/startup.rs`](src/lifecycle/startup.rs), [`activation.rs`](src/lifecycle/activation.rs), [`migrate.rs`](src/lifecycle/migrate.rs), [`shutdown.rs`](src/lifecycle/shutdown.rs) |
| how the CLI decides 0/1/2 | [`src/cli/mod.rs`](src/cli/mod.rs), [`run/`](src/cli/run/mod.rs), [`ui.rs`](src/cli/ui.rs) |

Also generated: `cargo doc --open` — the same content, hyperlinked, plus every module's own reasoning. Crate docs
must build under `RUSTDOCFLAGS="-D warnings"`, so intra-doc links are checked by CI-as-build.

---

## 11. Embedding it in a Rust program

`publish = false`, so depend on it by path:

```toml
[dependencies]
uar = { path = "D:/UAR" }
```

The compiler half is a two-call API, and these are the real signatures:

```text
uar::compile        → Result<definition::ir::ApplicationIr, diagnostic::Failure>   validated representation only
uar::build          → Result<uar::Artifact, diagnostic::Failure>                   ir + execution image
uar::build_verbose  → (Option<uar::Artifact>, diagnostic::Diagnostics)             keeps the warnings
```

```rust
fn compile_shop() -> Result<uar::Artifact, uar::diagnostic::Failure> {
    let source = std::fs::read_to_string("examples/shop.uar").expect("the example is checked in");
    uar::build(&source) // .ir and .image travel together: the image's operands are symbols of that ir
}
```

To open a store the way `--state` does, go through the Lifecycle Engine rather than `Store::open` directly: it is
the only place that knows the storage format, and it hands you a directory plus a verdict in one call. The order
is

```text
lifecycle::expect(&ir) → lifecycle::startup(&ir, path, Opening::ACT) → Opened::activate()
    → Activation::{absorb, staged, commit | rollback} → lifecycle::shutdown::shutdown(store)
```

The tests are the reference implementation for every embedding shape, and they are written as sentences:
[`tests/cli.rs`](tests/cli.rs) drives the binary, [`tests/lifecycle.rs`](tests/lifecycle.rs) the
startup/migration/shutdown path, [`tests/experience.rs`](tests/experience.rs) frames and presses,
[`tests/transaction.rs`](tests/transaction.rs) torn tails and two writers, [`tests/lock.rs`](tests/lock.rs) two
real processes claiming one store — one killed, one aborting, one leaving politely. When you want to know "what is this API
actually for?", grep the test name and read the comment above the call.

---

## 12. Limits, and what is deliberately not built

- **One frame per process.** No event loop, no keyboard, no focus surviving an invocation — presentation state
  is `Rebuilt` by design, so nothing in `experience/` has an encoder.
- **No server.** UAR is a runtime and a CLI. If you want HTTP, you write a thin binary over these engines;
  nothing here will decide your transport for you.
- **One claim per directory, and no lock manager.** A store is claimed by holding `state.uaml` open with a
  Windows sharing mode, which is the whole of the mechanism: no daemon, no polling, no second process to
  arbitrate, and no stale file to delete after a crash. What it does *not* cover is a person editing
  `state.uamj` directly, a build that opens the journal without asking, and a network share whose server decides
  sharing — advisory locks bind processes that follow the protocol. Those cases are still caught after the fact
  by the journal's version chain (`UAR050`/`UAR051`). Off Windows there is no sharing mode to ask for, so the
  claim falls back to the atomic creation of the same file: it keeps two cooperating processes out of one
  directory, and it cannot tell a dead owner from a live one. That refusal says so and names the file to remove
  rather than stealing it, and it is the one place this build leaves a file for a person to judge.
- **One writer slot per directory, and nothing inside a slot takes another.** A claim orders processes, not two
  `Store` handles inside this one, so each directory also carries a slot: a commit holds it from before its probe
  until after its frame is on disk and `sync_all` has returned, which is what makes "one writer wins" true here
  instead of merely detectable. A reporting handle never asks for it — a tail caught mid-append is reported and
  left standing, never repaired by a caller that came to look — and one directory's slot is never another's, so a
  busy store cannot stall an unrelated one. `Mutex` is not reentrant, which is why the newer state a conflict reads
  back as a witness is opened through the shared door: no nested acquisition exists to deadlock on.
- **Uniqueness is decided at the commit, not on every cell write.** While the slot is held the scan walks the live
  cells of every property the definition declared unique, so the cost is a pass over those cells per writing
  transaction rather than an index maintained on every write. That is the price of refusing a duplicate a
  transaction created inside its own write set, which no per-instruction check could see.
- **No history destruction.** The journal is append-only; `erase` removes a whole store and `--keep` prunes
  checkpoints to a floor of two. There is no truncate.
- **One migration step per run**, and no chain of storage formats to walk.
- **No `MEM.DROP` / `GR.UNLINK` in any shipped definition.** The lowering, both machines and the tests run them;
  `shop.uar` retires products by flipping `listed`, so the surface examples never delete a row.
  `compiler/image/plan.rs` says why the compiler refuses to invent the instructions.
- **No type-changing migration**, no scripting in bodies, no plugins, no async runtime, no multi-file
  applications.

`src/lib.rs`'s "What is real versus proposed" states the same list with its reasons; when this README and that
section disagree, the crate doc is closer to the code.

---

## 13. Learning this codebase

This section is for reading the *source*. To read the *product* first, with nothing assumed, use
[`book/LEARNER_BOOK.md`](book/LEARNER_BOOK.md).

Sizes below are non-blank lines, counted from this tree, so you can budget a reading session.

| Directory | Lines | Files | Read it for |
|---|---|---|---|
| `src/memory` | 8 977 | 11 | the record alphabet, framing, journals, snapshots, indexes, retention |
| `src/execution` | 7 745 | 13 | the ISA, both machines, the `Host` contract, limits, traps, recovery |
| `src/compiler` | 7 359 | 18 | lowering, ~90 checks, plan ordering, the image, the optimizer |
| `src/cli` | 4 562 | 5 | argument grammar, the reports, and where 0/1/2 is decided |
| `src/dependency` | 4 386 | 10 | delta → schedule → cache settle, impact closure |
| `src/definition` | 3 763 | 6 | surface JSON, the expression grammar, the IR, bodies, migrations |
| `src/lifecycle` | 3 450 | 8 | startup verdicts, activation brackets, migration, shutdown, safety |
| `src/transaction` | 3 241 | 5 | read/write sets, the commit decision, idempotency keys |
| `src/experience` | 1 681 | 5 | the view tree, layout, repaint, the terminal frame |
| `src/value` | 1 305 | 6 | typed literals, the exact decimal, comparisons |
| `src/diagnostic` | 941 | 4 | the code table, locations, the report shape |
| `src/identity` | 533 | 5 | stable symbols, paths, fingerprints |
| `src/lib.rs`, `src/main.rs` | 370 | 2 | the map, the direction, the Safety table; one call |

**Pull this thread.** One write, from a keystroke to a byte on disk:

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

**Which suite answers which question** (20 255 lines, 11 files):

| Question | Test file |
|---|---|
| does the command line behave, including presses and erases | `tests/cli.rs` (4 136) |
| is a definition accepted/refused for the stated reason | `tests/compile.rs` (1 817) |
| what does a directory claim, and may it be carried | `tests/lifecycle.rs` (1 477) |
| does a log survive a kill, and does an index agree | `tests/memory.rs` (2 086) |
| do two writers and a torn tail decide correctly | `tests/transaction.rs` (2 504) |
| did only the reached answers move | `tests/dependency.rs` (2 545) |
| do both machines agree, and do the budgets stop work | `tests/execution.rs` (2 374) |
| is a frame laid out from identity and painted from answers | `tests/experience.rs` (1 054) |
| is the image ordered, and does the optimizer retire work | `tests/image.rs` (814), `tests/optimize.rs` (337) |
| what does each phase actually cost, as counts not timings | `tests/performance.rs` (1 111) |

**Learn it by breaking it.** Every row below was run: edit a copy of `examples\ledger.uar` the way the left column
says, then `& $e compile <file>`, and this is what the engine printed.

| Change | What the engine says |
|---|---|
| a body `set`s a property the unit does not declare | `UAR201 … unit 'ledger.unit.account' has no property 'nickname'`, located at `operations.open_account.body[1]` |
| drop `unit:entry` from `post_entry`'s `writes` | `UAR506` once per statement — the create and both sets — each naming its own `body[n]` |
| give the `query` a `writes` list | `UAR502` `query 'list_accounts' declares writes, so it is not read-only` |
| point the view's button at that query | `UAR502` at `views.book.elements[3]`: *an interaction must reach state through a command* |
| add a key the format does not know | `UAR101 <document>: unknown field 'garbage'` — refused, never ignored |
| declare writes and delete the body | `UAR508` **warning**, and the definition still compiles |
| post `amount=9999999` | `UAR018`, exit 1, `written nothing`, and the log byte-identical (§1.3) |
| call `post_entry` with `--as reader` | `UAR012`, exit 1 — the app refused, the command line was fine |
| rename a property with no `migrations` step | the definition compiles and the *store* is refused at open (`UAR035`); `tests/lifecycle.rs` holds that pair |

---

## 14. Examples and fixtures

| Path | What it teaches |
|---|---|
| [`examples/ledger.uar`](examples/ledger.uar) | the §1 application: two units, one derived total, one capped constraint, three bodies and a pressable button — the smallest document that exercises every engine |
| [`book/plants.uar`](book/plants.uar) | the app *The Little UAR Book* builds chapter by chapter: two units, `sum(waters.ml)` as the derived total, a unique name, a precondition, two capabilities and one list view with a button |
| [`examples/shop.uar`](examples/shop.uar) | the whole language: a unique author-supplied identity, a property derived along a relation, an `n:n` relation carrying attributes, constraints of both severities, three capabilities, two views and five bodies — including the `refuse` that protects inventory |
| [`examples/shop_v2.uar`](examples/shop_v2.uar) | the same shop one schema step later, with a declared rename |
| [`tests/fixtures/valid.uar`](tests/fixtures/valid.uar) | the smallest document that compiles (1 unit, 2 properties) — start a new app from this |
| [`tests/fixtures/restock.uar`](tests/fixtures/restock.uar) | operations with no body, so an optimizer retirement is impossible to claim |
| [`tests/fixtures/fold.uar`](tests/fixtures/fold.uar) | four literal pairs — a derived field `count * (12 - 2)`, a precondition and one write per command — which is where the optimizer's fold is actually counted (`removed: 8`, pinned in `tests/optimize.rs`) |
| [`tests/fixtures/broken.uar`](tests/fixtures/broken.uar), [`rejected.uar`](tests/fixtures/rejected.uar) | what a refusal looks like |

---

## 15. The project's own rules (so your change is accepted first time)

1. **No new dependencies.** The runtime must not become a framework host; every subsystem is in-crate on purpose
   (`Cargo.toml` says so in a comment).
2. **One directory per subsystem, one file per concern.** A new capability joins an engine, it does not create a
   `utils` module.
3. **Doc comments explain the decision, not the syntax.** Every module opens with *why this exists and what it
   must never own*. Write that paragraph before the code.
4. **Tests are sentences.** `a_press_writes_only_through_a_commit`,
   `the_shop_story_runs_through_the_commands_a_person_would_type`. A test name that does not read as a claim
   about the product will get rewritten.
5. **Numbers in reports are asserted exactly.** `tests/optimize.rs` asserts `Optimized { ran: true, removed: 8 }`,
   not `removed >= 1` — a loosened assertion is a weakened test. When a change moves a number, update the
   assertion and say why in a comment.
6. **Every gate before a change lands:** `cargo fmt --check`, `cargo test`,
   `cargo clippy --all-targets -- -D warnings`, and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
   --document-private-items`. `clippy::all` is denied in `Cargo.toml`; docs are `-D warnings`, so an unresolved
   intra-doc link is a build failure.
7. **Verification lives in Rust.** Shell helper scripts are not how this project is checked; an end-to-end claim
   belongs in `tests/`, and `cargo test` is the entry point. Documentation that prints a number is held to the
   same rule — §1 is a test.
