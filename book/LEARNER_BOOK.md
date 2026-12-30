# The Little UAR Book

**A beginner's guide to the Unified Application Runtime**

*Written for people who have never opened this repository before. No jargon without a plain sentence
beside it.*

---

## How to use this book

You need a keyboard and about half an hour. Blocks marked `powershell` go into your terminal; every other block
is what this machine really printed on 22 December 2026 — not a picture, not a guess. The chapters follow **one**
app in order, so do not skip ahead. If your output disagrees, run `cargo test`: it is green, so one of us is
wrong, and it is probably this book.

You only ever write **one** file. That is the whole point of this project.

---

## Contents

1. [What this thing is](#1-what-this-thing-is)
2. [Before you type anything](#2-before-you-type-anything)
3. [Your first demo, in two minutes](#3-your-first-demo-in-two-minutes)
4. [The one file you write](#4-the-one-file-you-write)
5. [Build your own app: the plant shelf](#5-build-your-own-app-the-plant-shelf)
6. [Verbs: how anything actually happens](#6-verbs-how-anything-actually-happens)
7. [Reading a report, line by line](#7-reading-a-report-line-by-line)
8. [Numbers you never have to update](#8-numbers-you-never-have-to-update)
9. [Saying no: rules, types and limits](#9-saying-no-rules-types-and-limits)
10. [Doors and keys: who may do what](#10-doors-and-keys-who-may-do-what)
11. [The screen: views, buttons and comparing two folders](#11-the-screen-views-buttons-and-comparing-two-folders)
12. [The diary: nothing is lost and nothing is half-done](#12-the-diary-nothing-is-lost-and-nothing-is-half-done)
13. [Break it on purpose](#13-break-it-on-purpose)
14. [Fix-it guide](#14-fix-it-guide)
15. [What to build next](#15-what-to-build-next)
16. [Words, in plain language](#16-words-in-plain-language)
17. [Cheat sheet](#17-cheat-sheet)

---

## 1. What this thing is

Most programs need four things and build them separately: a place to keep data, rules about that data, a way to
change it, and a screen. Then you spend your life gluing them. UAR says: describe all four in **one file**, and
the program (`uar.exe`) does the rest. That file ends in `.uar` and is plain text in JSON — the format that looks
like a shopping list inside curly braces. You can open it in Notepad.

**Why this exists at all.** AI was supposed to make that repetitive work go away, and it did away with the *typing* —
not the repetition. Open almost anything AI has written and the same three hundred lines are there again: create,
read, update, delete; a null check; a length check; a running total that is updated and then hoped to match; a screen
showing a number nobody re-checked. AI types that faster than anyone, and still gets it wrong in a new way each time,
because typing the glue again is not understanding the glue. So `uar` keeps the glue and you keep the description:
one file per app, instead of the same code in every file of every app, forever.

**The three things on your disk.**

| Thing | Where | Who makes it |
|---|---|---|
| the **definition** | `examples\ledger.uar`, `book\plants.uar` — one `.uar` file | you, once |
| the **state** (the data, saved) | a folder you name, e.g. `data\plants` | `uar`, on the first write |
| the **program** | `target\debug\uar.exe` | `cargo build` |

You never write a database query, a migration script, a cache, a screen or a "running total" variable. The total
is *declared*, and the runtime works out which totals a change affects and which line of the screen has to be
repainted. One file, one program, one folder of history: everything in this book is a detail of those three.

---

## 2. Before you type anything

### 2.1 Get Rust

Check first — it may already be there:

```powershell
rustc --version
cargo --version
```

Two numbers means you are done. If not, install from <https://rustup.rs>, close the terminal, open a new one,
and try again. This project was built with:

```text
rustc 1.100.1 (20ddd0171 2026-11-25)
cargo 1.100.1 (3acc79c0c 2026-11-05)
```

### 2.2 Build

```powershell
cd D:\UAR
cargo build
$e = ".\target\debug\uar.exe"
```

Measured rather than guessed: a build with nothing changed finished in **0.3 s**, and after touching one source
file **7.8 s**. The last line only saves typing — `$e` now means "the program". Then prove it is there:

```powershell
& $e status
```

You will see one honest line beginning `milestone 8/8:`. It is long on purpose: the program admitting exactly how
far it reaches.

### 2.3 Three Windows habits that save you an afternoon

```powershell
& $e compile examples\ledger.uar        # works: a path inside a variable needs & in front
$e compile examples\ledger.uar          # Unexpected token 'compile'
& $e compile book\plants.uar; "exit=$LASTEXITCODE"     # old PowerShell has no && — use ;
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; chcp 65001 | Out-Null
```

Read `$LASTEXITCODE` right after the call: it is how you see what the program thought (chapter 6). Without the
last line you may see `ΓåÆ` where the program wrote `→` — the bytes are fine, the window is misreading them.
None of this is about UAR; it is Windows PowerShell. Once the habits are automatic, every chapter here works
exactly as printed.

---

## 3. Your first demo, in two minutes

This repository ships a tiny complete app called **ledger**: accounts, money in and out, a running balance, a
screen. Type these in order.

```powershell
$f = "examples\ledger.uar"; $s = "data\bk_ledger"
& $e compile $f
& $e run $f open_account name=Rent --as keeper --state $s
& $e run $f post_entry account_name=Rent memo=flat amount=1200 --as keeper --state $s
& $e run $f post_entry account_name=Rent memo=power amount=-80 --as keeper --state $s
& $e ui $f --state $s --view book
```

You will see (the two long reports are cut to the lines this chapter talks about — every line shown is real):

```text
accepted: ledger (2 unit(s), 1 relation(s), 3 operation(s), 0 warning(s))
```

```text
executed  post_entry  on ledger 0.1.0  via interpreter
  balance  1120
  repaints   1 binding(s) this write reached:
    binding  value
    total    1120
  cost       64 step(s), depth 2, 18 row(s), 1 recompute, 1 verify, 0 answered
  state      3 object(s), 2 link(s)
  memory     version 3, 3 transaction(s), 469 byte(s) in 'data\bk_ledger'
  written    4 record(s) committed: read version 2, produced 3, 166 frame byte(s), 11 read fact(s) validated
  reactive   4 change(s) reached 1 answer(s); 0 cached answer(s) dropped
  because    derived 'ledger.prop.account.balance' for account #1 because a link of 'ledger.rel.holds' (account #1 -> entry #2), reached over 'ledger.rel.holds'
```

```text
view book (list) of ledger.unit.account
  Accounts
  grid  1 row(s)
   row                  total
   #98943be865026e75:1   1120
  [Post entry]
  1 row(s)
```

Three things to notice.

* You typed **no arithmetic**. In the file, `balance` is one line: `"derived": "sum(holds.amount)"`. The `1200`
  and the `-80` went in as two writes, `1120` came out, and the `because` line says why the program re-checked
  that one account.
* `version 3, 469 byte(s)`: your data now lives in the folder you named, as a **journal** — a growing list of what
  happened. Close the terminal, open it again, the numbers are still there.
* The screen is printed text. `ui` paints **one frame** of one view and exits: no event loop, no mouse.

> **Line order.** The report goes to *stdout*, the `error[…]` line to *stderr*, and the two can arrive in either
> order. **The lines are stable; their order is not** — so read the exit code or use `--json`, never "the first
> line".

**Now make it say no.**

```powershell
& $e run $f post_entry account_name=Rent memo=oops amount=9999999 --as keeper --state $s
```

```text
refused  post_entry  on ledger 0.1.0  via interpreter
error[UAR018] operations.post_entry: TX.VERIFY: one entry is capped, so a typo is not a fortune
  help: the state breaks a declared invariant; correct the data or the rule
# the call was rolled back whole: 3 object(s) and 2 link(s) remain
  written    nothing: the activation was undone and the log was never written
```

A rule you never wrote (it was already in the file, in nine lines) stopped a fat-finger amount — and the last two
lines say the world still holds **3 objects and 2 links** and the log **was never written**. Not a partial write,
not a balance of `10001119`: the whole call is undone.

**Try it.** Run `& $e memory $f --state $s` and find your amounts in the history as **v2** (`entry-1`, `1200`)
and **v3** (`entry-2`, `-80`). Then post the same entry again: the version goes to `4`, because it is a *new*
event, not an edit. History is never rewritten here. Those numbers are from a *fresh* folder — run the demo twice
and you will see `4`, `5`, `6`…, which is the journal remembering you. To start clean:
`& $e erase --state $s --confirm ledger`.

---

## 4. The one file you write

A `.uar` file has eight blocks, and seven of them are nouns and verbs. Think of **a paper form at a club** — what
counts as a member, what a subscription is, who may take money, what the noticeboard shows:

| Block | In plain words | On that form |
|---|---|---|
| `format`, `app` | "this is a UAR file, and here is its name" | the heading of the form |
| `units` | the **kinds of thing** you keep | "what counts as a Member" |
| `relations` | how things **connect** | "a member may hold many subscriptions" |
| `constraints` | **rules** the data must obey | "no subscription above a million" |
| `capabilities` | **who is allowed** to do what | "only the treasurer takes money" |
| `operations` | the **verbs** — the only way anything changes | the forms you fill in at the desk |
| `views` | the **screen** you look at | the noticeboard |

The whole ledger in miniature, with a plain-words comment on every line — `examples\ledger.uar` cut to what
matters for reading:

```jsonc
{
  "format": "uar/1",                              // which version of this file format
  "app": { "name": "ledger", "version": "0.1.0" }, // a name, and a version you control

  "units": [                                      // kinds of thing
    {
      "name": "account",
      "title": "name",                            // which property names an account out loud
      "properties": [
        { "name": "name", "type": "text(40)", "required": true, "unique": true },
        { "name": "balance", "type": "int", "derived": "sum(holds.amount)" } // never stored
      ]
    },
    {
      "name": "entry",
      "properties": [
        { "name": "memo", "type": "text(80)", "required": true },
        { "name": "amount", "type": "int", "required": true }
      ]
    }
  ],

  "relations": [                                  // how they connect
    { "name": "holds", "from": "account", "to": "entry", "cardinality": "1:n",
      "on_delete": "cascade" }                    // delete the account, its entries go too
  ],

  "constraints": [                                // rules
    { "name": "entry_is_within_a_million", "on": "unit:entry", "check": "amount <= 1000000",
      "message": "one entry is capped, so a typo is not a fortune", "severity": "error" }
  ],

  "capabilities": [                               // permission groups
    { "name": "reader", "operations": ["list_accounts"] },
    { "name": "keeper", "operations": ["list_accounts", "open_account", "post_entry"] }
  ]
}
```

Three details that trip people up, settled now:

* **`required: true`** refuses the blank form; **`unique: true`** refuses a second account called `Rent`. You
  never write either check.
* **A type is exact.** `"text(40)"` caps length, `"int"` means whole, `"decimal(2)"` means two digits after the
  point — so `9.999` is refused *before your operation runs* (chapter 9).
* **`derived` means never stored.** The balance exists only as an answer, which is why it cannot go out of date.

There are no other blocks: once you meet `operations` and `views` in chapter 5 you have seen the entire language.

**Try it.** Open `examples\ledger.uar` and find the seven blocks — nothing is hidden in it that is not in the
table above. The same app, laid out as this chapter prints it, is next to this book as
[`book/book.uar`](book.uar): 53 lines, and `& $e compile book\book.uar` answers
`accepted: ledger (2 unit(s), 1 relation(s), 3 operation(s), 0 warning(s))` — the counts chapter 3 printed.

---

## 5. Build your own app: the plant shelf

Now you write a real app: **plants**, each with drinks of water recorded against it and a running total of
millilitres. It is the ledger with different nouns — which is how you should start your own work too: copy
something that already compiles and rename it. The finished file is
[`book/plants.uar`](plants.uar); type along, or open it beside the steps. From here every chapter continues this
one app in `data\plants`, so run the commands in chapter order.

### 5.1 Start from the smallest file that compiles

```jsonc
{
  "format": "uar/1",
  "app": { "name": "plants", "version": "0.1.0" },
  "units": [
    {
      "name": "plant",
      "title": "name",
      "properties": [
        { "name": "name", "type": "text(40)", "required": true, "unique": true }
      ]
    }
  ]
}
```

Save it as `book\plants.uar`. Then:

```powershell
& $e compile book\plants.uar
```

```text
accepted: plants (1 unit(s), 0 relation(s), 0 operation(s), 0 warning(s))
```

That is the habit: **write a little, compile, repeat.** `compile` refuses with a location and never touches your
data.

### 5.2 Add the second kind of thing, and the link between them

A drink is a separate thing with a day and an amount. A plant *has* drinks.

```jsonc
"units": [
  { "name": "plant", "title": "name", "properties": [
      { "name": "name", "type": "text(40)", "required": true, "unique": true },
      { "name": "total_ml", "type": "int", "derived": "sum(waters.ml)" } ] },
  { "name": "drink", "title": "day", "properties": [
      { "name": "day", "type": "text(16)", "required": true },
      { "name": "ml", "type": "int", "required": true } ] }
],
"relations": [
  { "name": "waters", "from": "plant", "to": "drink", "cardinality": "1:n",
    "on_delete": "cascade", "on_delete_inverse": "restrict" }
]
```

Read `"cardinality": "1:n"` as *one plant, many drinks*. `on_delete_inverse: "restrict"` means a drink that still
belongs to a plant cannot be deleted — that would silently change a total.

### 5.3 Add the rule

```jsonc
"constraints": [
  { "name": "one_drink_is_sane", "on": "unit:drink", "check": "ml <= 5000",
    "message": "a plant cannot drink five litres in one go", "severity": "error" }
]
```

That sentence in `"message"` is what the user will read. Write it for a human, not for a log file.

### 5.4 Add the verbs

Each operation says what it needs, what it reads, what it writes, and the steps of its body.

```jsonc
"operations": [
  { "name": "list_plants", "mode": "query", "requires": "looker", "reads": ["unit:plant"],
    "outputs": [ { "name": "name", "type": "text(40)" }, { "name": "total_ml", "type": "int" } ],
    "idempotent": true },
  { "name": "add_plant", "mode": "command", "requires": "caretaker", "writes": ["unit:plant"],
    "inputs": [{ "name": "name", "type": "text(40)", "required": true }],
    "outputs": [{ "name": "name", "type": "text(40)" }],
    "precondition": "len(name) >= 1", "idempotent": false,
    "body": [ { "create": "plant", "as": "p" },
              { "set": "p.name", "to": "name" },
              { "return": ["p.name"] } ] },
  { "name": "give_drink", "mode": "command", "requires": "caretaker",
    "reads": ["unit:plant", "unit:drink", "rel:waters"], "writes": ["unit:drink", "rel:waters"],
    "inputs": [ { "name": "plant_name", "type": "text(40)", "required": true },
                { "name": "day", "type": "text(16)", "required": true },
                { "name": "ml", "type": "int", "required": true } ],
    "outputs": [{ "name": "total_ml", "type": "int" }],
    "precondition": "len(day) >= 1", "idempotent": false,
    "body": [ { "find": "plant", "as": "p", "where": "p.name == plant_name" },
              { "create": "drink", "as": "d" },
              { "set": "d.day", "to": "day" },
              { "set": "d.ml", "to": "ml" },
              { "link": "waters", "from": "p", "to": "d" },
              { "return": ["p.total_ml"] } ] }
]
```

Two words do a lot of work here:

* **`query` vs `command`.** A query only reads. A command changes state and *must* say what it changes.
* **`reads` / `writes` is the footprint**, and not paperwork: a body may only touch what it declares. Chapter 13
  breaks this on purpose and shows you the error.

`"idempotent": true` says "asking twice is harmless"; `give_drink` says `false`, because watering twice really
does water twice. That is a business decision, not a code one.

### 5.5 Add the permissions

```jsonc
"capabilities": [
  { "name": "looker", "operations": ["list_plants"] },
  { "name": "caretaker", "operations": ["list_plants", "add_plant", "give_drink"] }
]
```

### 5.6 Add the screen

```jsonc
"views": [
  { "name": "shelf", "unit": "plant", "kind": "list", "elements": [
      { "kind": "heading", "name": "title", "label": "The shelf" },
      { "kind": "table", "name": "grid", "bind": "plant" },
      { "kind": "status", "name": "watered", "bind": "total_ml" },
      { "kind": "button", "name": "water", "label": "Give a drink", "operation": "give_drink" } ] }
]
```

`"kind": "list"` is a table of rows; `"kind": "form"` (chapter 11) is one row spread out with editable fields. A
button only *names* an operation — it holds no logic, so a screen can never do what the definition did not allow.

### 5.7 Compile the whole thing

```powershell
& $e compile book\plants.uar
& $e info book\plants.uar
```

```text
accepted: plants (2 unit(s), 1 relation(s), 3 operation(s), 0 warning(s))
```

```text
plants 0.1.0
2 units / 4 properties / 1 relations / 0 attributes / 1 constraints / 3 operations / 2 capabilities / 1 views / 4 elements / 30 symbols
accepted: true
```

`info` counts what you declared; when the counts look wrong you have found the mistake before any data does.

**Try it.** Copy the file to `target\scratch.uar`, set `"unique"` on `name` to `false`, compile the copy and add
two plants both called `Basil` with `--state data\scratch`. The second one survives: `add_plant` prints `executed`
and commits, because nothing is left to refuse it, and the shelf shows two rows named `Basil`. That is what the
one word was doing. Then delete the copy, keep `book\plants.uar` as printed (the next chapters build on it), and
use a throwaway folder like `data\scratch` to poke at things — `data\` is git-ignored, so nothing there can end up
in the repository.

---

## 6. Verbs: how anything actually happens

Nothing happens by itself: you call one operation, `uar` runs it inside **one transaction** (all of it or none of
it) and prints a report. That is the entire runtime.

```powershell
$p = "book\plants.uar"; $s = "data\plants"
& $e run $p add_plant name=Monstera --as caretaker --state $s
& $e run $p add_plant name=Basil --as caretaker --state $s
& $e run $p give_drink plant_name=Monstera day=mon ml=300 --as caretaker --state $s
& $e run $p give_drink plant_name=Monstera day=tue ml=250 --as caretaker --state $s
```

The third one printed this, in full:

```text
executed  give_drink  on plants 0.1.0  via interpreter
  total_ml  300
  repaints   1 binding(s) this write reached:
    binding  value
    watered  300
  cost       61 step(s), depth 2, 11 row(s), 1 recompute, 1 verify, 0 answered
  state      3 object(s), 1 link(s)
  lifecycle  current  (abort restores a clone, 2 checkpoint(s) kept, orderly shutdown required: false)
  memory     version 3, 3 transaction(s), 396 byte(s) in 'data\plants'
  written    4 record(s) committed: read version 2, produced 3, 164 frame byte(s), 11 read fact(s) validated
  reactive   4 change(s) reached 1 answer(s); 0 cached answer(s) dropped
  because    derived 'plants.prop.plant.total_ml' for plant #1 because a link of 'plants.rel.waters' (plant #1 -> drink #1), reached over 'plants.rel.waters'
  recovered  the beginning of the log, then 2 transaction(s) / 4 record(s)
```

Chapter 7 labels every line. For now, three facts.

**1. `name=Monstera` is not a string glued into a query.** The program finds `name` in the operation's `inputs`,
sees `text(40)` and reads the value *at that type*. Too long, wrong shape, unknown argument — it refuses before
your body runs, with exit `2` (you asked wrong), not `1` (the app refused).

**2. Without `--state`, nothing is remembered.**

```powershell
& $e run $p give_drink plant_name=Monstera day=mon ml=300 --as caretaker; "exit=$LASTEXITCODE"
```

```text
error[UAR016] operations.give_drink.body[0]: MEM.FIND: none of the 0 instances searched holds 'plants.prop.plant.name' = Monstera
  help: the definition or the state contradicts what the checker proved
refused  give_drink  on plants 0.1.0  via interpreter
# the call was rolled back whole: 0 object(s) and 0 link(s) remain
exit=1
```

No `--state` means a fresh, empty world that dies with the process: the `find` matched nothing, so the call was
refused and **0 objects remain**. Testing an idea with no `--state` at all is a good habit — instant answer,
nothing to clean up.

**3. The exit code tells you who was at fault.**

```powershell
& $e run $p list_plants --as looker --state $s; "exit=$LASTEXITCODE"
```

| Code | Meaning | Whose problem |
|---|---|---|
| `0` | accepted — the call ran and the engines said yes | nobody |
| `1` | rejected — the command line was fine; **your app or its data refused** | the app's rule, or your arguments |
| `2` | could not run — missing file, unknown operation, a flag in the wrong place | the way you typed it |

A lost write race is `1`, not `2`: you asked correctly and the state said no.

**Try it.** Call something that does not exist — `& $e run $p water_everything --as caretaker --state $s` — and
note the exit code and that the program listed the three operations you *do* have.

---

## 7. Reading a report, line by line

Every `run` report says the same four things: what happened, what it cost, what the state is now, what it wrote.
Here is chapter 6's report with a plain-English label on each line.

| Line | What it is telling you |
|---|---|
| `executed give_drink … via interpreter` | the verb ran. The other words you will see are `refused` (the app said no), `replayed` (chapter 12) and `executed, not durable` (chapter 9). `via interpreter` / `via bytecode` names which of the two machines ran it — same answers; `--engine` picks |
| `total_ml 300` | the operation's declared **output**, from its `{ "return": [...] }` |
| `repaints` with one row per binding (`watered 300`) | which pieces of the screen have to be drawn again, as a table: the binding, then the value it now shows. Only the pieces that actually moved |
| `cost 61 step(s), depth 2, 11 row(s), 1 recompute, 1 verify, 0 answered` | work done, as **counts, not seconds**. `steps` = instructions retired; `depth` = how far one read nested into another derivation; `recompute` = derived answers recalculated; `verify` = rules checked |
| `state 3 object(s), 1 link(s)` | the whole app right now: 3 things (2 plants + 1 drink) and 1 connection |
| `lifecycle current (…)` | what the folder `data\plants` *is*: `fresh` (just created), `current` (this build, this definition, this schema), `migrated` (carried across a declared schema change) or `refused` |
| `memory version 3, 3 transaction(s), 396 byte(s)` | the diary: page 3, 3 entries, 396 bytes on disk |
| `written 4 record(s) committed: read version 2, produced 3, …` | the transaction: it **read** version 2, was **given** version 3, and appended 4 records (create + two sets + one link) |
| `reactive 4 change(s) reached 1 answer(s); 0 cached answer(s) dropped` | of the 4 facts that changed, 1 derived answer depended on them — the total. **0 dropped** means nothing cached became a lie |
| `because derived '…total_ml' for plant #1 because a link of '…waters' (plant #1 -> drink #1)` | the *reason*. This is the Dependency Engine showing its work: the total moved because a new link appeared, not because it felt like it |
| `recovered the beginning of the log, then 2 transaction(s) / 4 record(s)` | what it had to replay from disk before your call could even start |

Two things about the style. **Numbers, not adjectives** — nothing says "fast", it says `61 step(s)`, so two runs
are comparable. And **read the `because` line first when a total looks wrong**: it names the object, the property
and the link that caused the recomputation, so if it blames the wrong thing your `derived` rule points at the
wrong relation. Learn these eleven lines once and every app in this book becomes legible.

**Try it.** Give a drink to `Basil`: the same element (`watered`) repaints, but the `because` line now names plant
**#2** — same rule, different instance, and one plant touched.

---

## 8. Numbers you never have to update

A **derived** property is *recomputed* instead of *stored*: `total_ml` is `sum(waters.ml)`, the millilitres of
every drink linked to that plant. You never add it up, so you can never forget to.

```powershell
& $e run $p list_plants --as looker --state $s
```

```text
executed  list_plants  on plants 0.1.0  via interpreter
  name      Monstera, Basil
  total_ml  550, 0
  cost       13 step(s), depth 1, 6 row(s), 0 recompute, 0 verify, 0 answered
  state      4 object(s), 2 link(s)
  memory     version 4, 4 transaction(s), 560 byte(s) in 'data\plants'
  written    nothing: this call read, so it took no version
```

Monstera had two drinks (`300 + 250`), Basil none; both totals are right and neither is stored. Two lines matter:
**`0 recompute`, `13 step(s)`** — a query reads answers already known to be correct instead of re-adding the
building (13 steps for the whole shelf against 61 for one drink) — and **`written nothing`**, because reading costs
no diary page. Your journal holds *events*, not *looks*.

Watering adds two lines that explain the total moving. Chapter 7's drink had:

```text
  reactive   4 change(s) reached 1 answer(s); 0 cached answer(s) dropped
  because    derived 'plants.prop.plant.total_ml' for plant #1 because a link of 'plants.rel.waters' (plant #1 -> drink #1), reached over 'plants.rel.waters'
```

and chapter 12's `memory` report promises the same about the file itself, outright: `derived 14 entr(ies) rebuilt
from the state, never read from a file`.

Three rules: a derived property is **never written by a body** (`set` on one is refused at compile time); a derived
rule may follow a **relation** (`sum(waters.ml)`) or read the **same row** (`stock - reserved`, the shop's
`available`); and a rule needing a fact the *caller* supplied is not a property but a `refuse` inside an operation
(chapter 9). The classic bug — a stored total drifting from the rows it totals — cannot happen when nothing is stored.

**Try it.** Paint the shelf (`& $e ui $p --state $s --view shelf`): two rows, `550` and `0`, and one watering moves
only one of them. Then open `data\plants\state.uamj` in an editor — you will find `Monstera` (text is kept as text)
and not `550`. Do not over-read that: the journal is **binary**, so even the stored `300` is not three characters.
The proof is the line above, which `memory` states outright for the whole file.

---

## 9. Saying no: rules, types and limits

**The idea.** Your app refuses bad calls at the **earliest honest moment**. Five doors, cheapest first, each
printing something different; all five already exist in this repository.

| Door | You declare | You see | Exit |
|---|---|---|---|
| 1. the **type** | `{ "type": "decimal", "scale": 2 }` | `uar: 'price' of 'add_product' is a decimal(2): '9.999' has more fractional digits than the declared scale 2` | `2` |
| 2. an input's **min / max** | `{ "name": "quantity", "type": "int", "min": 1 }` | `error[UAR011] operations.add_stock.inputs.quantity: SEM.MATCH: argument 'quantity': minimum is 1, the value is 0` | `1` |
| 3. a **precondition** | `"precondition": "len(day) >= 1"` | `error[UAR013] operations.give_drink: TX.GUARD: the declared precondition is false` | `1` |
| 4. a **refuse** in a body | `{ "refuse": "row.available < quantity", "message": "the shop does not hold that many" }` | `error[UAR013] operations.record_purchase.body[1]: LOG.REFUSE: the shop does not hold that many` | `1` |
| 5. a **constraint** on the state | `{ "on": "unit:drink", "check": "ml <= 5000" }` | `error[UAR018] … TX.VERIFY: a plant cannot drink five litres in one go` | `1` |

Doors 1–4 look at the *call*; door 5 looks at the *state the call would leave behind*, so it is the strongest and
the last checked. Notice `UAR013` appears twice with **different words after the colon** — `TX.GUARD` (door 3,
about your *arguments*) and `LOG.REFUSE` (door 4, about your *data*): same number, same exit, two different things
to fix, and the words tell you which one you have. That was checked by running `give_drink … day=` (an empty day,
so `len(day) >= 1` is false): it prints `TX.GUARD`, exits `1`, and rolls back with `written nothing`.

Run door 5 on your own app:

```powershell
& $e run $p give_drink plant_name=Monstera day=wed ml=9000 --as caretaker --state $s
```

```text
refused  give_drink  on plants 0.1.0  via interpreter
error[UAR018] operations.give_drink: TX.VERIFY: a plant cannot drink five litres in one go
  help: the state breaks a declared invariant; correct the data or the rule
# the call was rolled back whole: 4 object(s) and 2 link(s) remain
  memory     version 4, 4 transaction(s), 560 byte(s) in 'data\plants'
  written    nothing: the activation was undone and the log was never written
```

Read the last two lines together: the version is **still 4** and the log **was never written** — the drink did not
half-happen, and `4 object(s) and 2 link(s) remain` promises the world is exactly as it was. Doors 1 and 4 come
from the shop, so set its shelf up first (the smallest thing that makes its numbers appear):

```powershell
$d = "data\shopdemo"
& $e run examples\shop.uar add_product sku=COFFEE name=Cold-brew price=4.50 --as owner --state $d
& $e run examples\shop.uar add_product sku=TEAPOT name=Pot price=12.00 --as owner --state $d
& $e run examples\shop.uar add_stock sku=COFFEE quantity=3 --as clerk --state $d
```

Each prints `executed` and a new version; the third also prints
`derived 'shop.prop.product.available' … because the field 'shop.prop.product.stock'` — `available` is
`stock - reserved`, another number nobody stored. Every shop command also prints one `warning[UAR401] … only warns`
line, because the shop declares one warning-severity constraint: a reminder, not a failure — chapter 14.

Door 1 — a number that does not fit its type:

```powershell
& $e run examples\shop.uar add_product sku=BAD name=Nope price=9.999 --as owner --state $d; "exit=$LASTEXITCODE"
```

```text
uar: 'price' of 'add_product' is a decimal(2): '9.999' has more fractional digits than the declared scale 2
exit=2
```

Nothing was refused *by the app* — the number never fit the type, so there was no call to run.

Door 4 — a business rule written inside the body. There are 3 in stock, and someone asks for 5:

```powershell
& $e run examples\shop.uar record_purchase reference=R1 sku=COFFEE quantity=5 placed_at=2026-12-22T09:00:00 --as clerk --state $d; "exit=$LASTEXITCODE"
```

```text
error[UAR013] operations.record_purchase.body[1]: LOG.REFUSE: the shop does not hold that many
  help: the precondition was not met; change the call, not the runtime
refused  record_purchase  on shop 0.1.0  via interpreter
# the call was rolled back whole: 2 object(s) and 0 link(s) remain
exit=1
```

`body[1]` names **which statement** refused it — the `refuse` — and the rollback line says no purchase, no line and
no stock change survived. The rule lives in the body, not in `constraints`, because it compares the sale with a
quantity only the caller knows.

**One door behaves differently: `unique`.**

```powershell
& $e run $p add_plant name=Basil --as caretaker --state $s
```

```text
executed, not durable  add_plant  on plants 0.1.0  via interpreter
  name    Basil
  state      4 object(s), 2 link(s)
  lifecycle  current  (abort restores a clone, 2 checkpoint(s) kept, orderly shutdown required: false)
  memory     version 4, 4 transaction(s), 560 byte(s) in 'data\plants'
  written    REFUSED [UAR056] - 2 record(s) gained no transaction and the file is unchanged
  detail     transaction: 'plants.prop.plant.name' is declared unique and #e3cbd96063aef69e:2 and #e3cbd96063aef69e:3 both hold "Basil"; the write set is refused whole, so nothing this transaction staged reached the log
  help       the value is already in use by a live instance: change this call's value, or erase the instance holding it — nothing else will make the two agree
  retry      yes - the remedy is on the caller's side, and the help line says which
```

`executed, not durable` is the honest phrase: the body ran, then the **commit** said no. The two lines above the
refusal — `4 object(s), 2 link(s)` and `version 4` — are still exactly what chapter 6 left behind, so the file is
unchanged and no diary page was torn off for a plant that was not allowed in. `retry yes` is the word your own
program shows the user: changing the name is enough.

**Try it.** In a copy of the file, change `ml <= 5000` to `ml <= 100`, compile, water with `ml=300`, and read the
refusal — this is what came back on this machine:

```text
error[UAR018] operations.give_drink: TX.VERIFY: a plant cannot drink five litres in one go
```

The rule changed; the **sentence did not** — the engine checked `ml <= 100` and then quoted *your* message, which
still claims five litres. A constraint's `check` and its `message` are two separate declarations and only the first
one is enforced, so change both. That loop is the whole job of designing rules.

---

## 10. Doors and keys: who may do what

**The idea.** A **capability** is a named bunch of operations. An operation says which capability it needs
(`"requires": "caretaker"`). When you call, you say which keys you hold with `--as`. No key, no call.

```powershell
& $e run $p add_plant name=Fern --as looker --state $s
```

```text
refused  add_plant  on plants 0.1.0  via interpreter
error[UAR012] operations.add_plant: CAP.CHECK: the caller does not hold 'plants.cap.caretaker'
  help: grant the capability, or call an operation the caller holds
# the call was rolled back whole: 4 object(s) and 2 link(s) remain
  written    nothing: the activation was undone and the log was never written
```

`looker` holds exactly one operation (`list_plants`), so `add_plant` refuses **before the body runs** — it did not
create a fern and then delete it; it never started. Two habits follow. `--as` is **repeatable**: `--as looker --as
caretaker` holds both, and leaving it out means you hold *nothing*, so any gated operation refuses.

Painting a frame invokes nothing, so `--as` on a plain `ui` is refused with `uar: --as and --arg need --press:
painting a frame invokes no operation` (exit `2`) — an option that would do nothing is a lie about what ran. And the
shop shows the useful shape: `shopper` looks, `clerk` sells and restocks, `owner` adds products — three job titles,
three capability lists, no permission code. Permission rules therefore sit in the definition, where you can read
them all at once, instead of scattered through the places that change data.

**Try it.** Add a fourth capability, `waterer`, holding only `give_drink`. Water a plant `--as waterer`, then
try to `add_plant --as waterer`. You have built "a volunteer may water but may not adopt" without writing any
logic.

---

## 11. The screen: views, buttons and comparing two folders

**The idea.** `ui` paints **one frame** of **one view** from a store that already exists, opening it read-only:
painting changes nothing. Except `--press`, which runs the button's operation through exactly the same
transaction path `run` uses.

```powershell
& $e ui $p --state $s --view shelf
```

```text
view shelf (list) of plants.unit.plant
  The shelf
  grid  2 row(s)
   row                  watered
   #e3cbd96063aef69e:1      550
   #e3cbd96063aef69e:2        0
  [Give a drink]
  2 row(s)
```

Nothing here was written by hand: Monstera's `550` is added by the runtime and Basil's `0` is what an empty `sum`
answers, and `ui` needs no capability because painting invokes nothing. Those `#…:1` strings are the row's
**identity** — an app-wide fingerprint, a colon, a row number — and they are stable, the same plant keeping the
same identity in every frame, which is exactly *why* the program can say "only this line moved" instead of
redrawing the world.

### 11.1 Pressing a button

```powershell
& $e ui $p --state $s --view shelf --press water --arg plant_name=Basil --arg day=tue --arg ml=60 --as caretaker
```

```text
press  'water' → plants.op.give_drink  committed  v4 → v5  4 record(s), 164 byte(s)  1 answer(s) reached, 0 dropped
closed     version 5 (5 transaction(s), 0 record(s) staged-and-discarded, 724 byte(s) of log), checkpoint data\plants\snapshot-000000000005.uam
view shelf (list) of plants.unit.plant
  The shelf
  grid  2 row(s)
   row                  watered
   #e3cbd96063aef69e:1      550
   #e3cbd96063aef69e:2       60
  [Give a drink]
  2 row(s)
```

`v4 → v5` is one transaction and one new diary page; `1 answer(s) reached` means one derived total depended on what
this write changed; `closed …` means the session verified the log and left a **checkpoint**, so the next process does
not reread the whole diary. Then comes the frame, painted from the version that just committed. The press line goes
to *stderr* and the frame is the whole of *stdout* — that is why piping this to a file gives you a clean frame.

A press that a rule refuses still shows the frame, unchanged, so you can see that nothing moved. The shop needs
one more thing first: chapter 9 left it at version 3 with three coffees, so sell two of them now — this is the
sale chapter 12.1 comes back to, which is why it carries `--key`:

```powershell
& $e run examples\shop.uar record_purchase reference=R2 sku=COFFEE quantity=2 placed_at=2026-12-22T09:05:00 --as clerk --state $d --key till-R2
```

It prints `executed  record_purchase`, answers `total 9.00`, moves the shop to **version 4** and adds one line
chapter 12 explains: `key 'till-R2' is journaled ahead of this call's records, so a repeat will be answered from the
file`. Now restock the teapot, which really does move a number — and remember that chapter 9's `warning[UAR401]`
line prints above every shop command but is left out of the two blocks below so the lines that matter stay visible:

```powershell
& $e ui examples\shop.uar --state $d --view counter --press restock --arg sku=TEAPOT --arg quantity=2 --as clerk
```

```text
press  'restock' → shop.op.add_stock  committed  v4 → v5  1 record(s), 72 byte(s)  1 answer(s) reached, 0 dropped
closed     version 5 (5 transaction(s), 0 record(s) staged-and-discarded, 1129 byte(s) of log), checkpoint data\shopdemo\snapshot-000000000005.uam
view counter (list) of shop.unit.product
  Stock on hand
  grid  2 row(s)
   row                  availability
   #f9083a4943d59e22:1             1
   #f9083a4943d59e22:2             2
  [Add stock]
  [Record purchase]
  2 row(s)
```

Then ask for nine of them:

```powershell
& $e ui examples\shop.uar --state $d --view counter --press sell --arg reference=R9 --arg sku=TEAPOT --arg quantity=9 --arg placed_at=2026-12-22T10:00:00 --as clerk
```

```text
press  'sell' → shop.op.record_purchase  refused at activation  UAR013  error[UAR013] operations.record_purchase.body[1]: LOG.REFUSE: the shop does not hold that many
  help: the precondition was not met; change the call, not the runtime
closed     version 5 (5 transaction(s), 0 record(s) staged-and-discarded, 1129 byte(s) of log), checkpoint data\shopdemo\snapshot-000000000005.uam
view counter (list) of shop.unit.product
  Stock on hand
  grid  2 row(s)
   row                  availability
   #f9083a4943d59e22:1             1
   #f9083a4943d59e22:2             2
  [Add stock]
  [Record purchase]
  2 row(s)
```

Exit `1`, the version is **still 5**, and the availability column did not budge.

### 11.2 The form view

The shop's second view is `"kind": "form"`: one row spread out vertically, with editable fields. `--select`
chooses which row to stand on, counting from `0`:

```powershell
& $e ui examples\shop.uar --state data\shopdemo --view price_tag --select 0
```

```text
view price_tag (form) of shop.unit.product
  row #f9083a4943d59e22:1
  sku        COFFEE
  price*     4.50
  available  1
  [Set price]
  * the caller may edit this field
  2 row(s)
```

The `*` marks the field whose property is `"writable": true` in the view. `available` has no star because it is
derived — there is nothing to edit.

### 11.3 Comparing two folders

`--diff` paints the same view from a second store, treats it as *later*, and prints only the lines that moved.
Copy the folder, water one plant more, compare:

```powershell
Copy-Item $s data\plants_later -Recurse
& $e run $p give_drink plant_name=Basil day=wed ml=40 --as caretaker --state data\plants_later
& $e ui $p --state $s --view shelf --diff data\plants_later
```

```text
view shelf (list) of plants.unit.plant
  The shelf
  grid  2 row(s)
   row                  watered
   #e3cbd96063aef69e:1      550
   #e3cbd96063aef69e:2       60
  [Give a drink]
  2 row(s)
-    #e3cbd96063aef69e:2       60
+    #e3cbd96063aef69e:2      100
  7 line(s) unchanged
```

Exit `1` means "something moved"; `0` would mean the two frames are identical. The machine did the arithmetic for
you — **`7 line(s) unchanged`** and one row moved as the `-` / `+` pair — and rows are matched by identity, not by
position, so inserting a row above does not shift the comparison.

**Try it.** Press a button by a heading's name: `--press title`. Exit `2`, and the program tells you what to
press instead: `'title' is a heading of 'shelf' and not a button; press water instead`.

---

## 12. The diary: nothing is lost and nothing is half-done

**The idea.** Your state folder is a **journal**: records are appended, never edited. `memory` reads it back and
proves it agrees with itself.

```powershell
& $e memory $p --state $s
```

```text
verified  'data\plants' at version 5 (5 transaction(s), 16 record(s), 724 byte(s))
  lifecycle  current  (abort restores a clone, 2 checkpoint(s) kept, orderly shutdown required: false)
  state      5 object(s), 3 link(s), 8 cell(s), 0 edge attribute(s)
  digest     d4154f23200e81d1
  schema     every stored field is declared, none of them derived, and each still fits its type
  recovered  checkpoint data\plants\snapshot-000000000005.uam at version 5, then 0 transaction(s) / 0 record(s)
  isolation  5 transaction(s), each naming the version it read from, with no gap in the chain
  derived    14 entr(ies) rebuilt from the state, never read from a file, and the whole-journal replay produces the same state
  history    the last 5 transaction(s), one row per record:
    version  read  record
         v1    v0  create plant-1
         v1    v0  set plant-1.name = Monstera
         v2    v1  create plant-2
         v2    v1  set plant-2.name = Basil
         v3    v2  create drink-1
         v3    v2  set drink-1.day = mon
         v3    v2  set drink-1.ml = 300
         v3    v2  link plant-1-waters->drink-1
         v4    v3  create drink-2
         v4    v3  set drink-2.day = tue
         v4    v3  set drink-2.ml = 250
         v4    v3  link plant-1-waters->drink-2
         v5    v4  create drink-3
         v5    v4  set drink-3.day = tue
         v5    v4  set drink-3.ml = 60
         v5    v4  link plant-2-waters->drink-3
```

That history is your whole story, in the order it happened: two plants adopted (v1, v2 — chapter 6), two drinks
given to Monstera (v3, v4 — chapter 6) and the one you pressed from the screen (v5, `ml = 60`, chapter 11.1).
Notice what is **not** in it: no `set plant-1.total_ml`. The totals were never events, so they never appear as
one.

Four lines to understand. **`each naming the version it read from, with no gap in the chain`** — every transaction
says "I was written knowing version *n*", which is how two programs writing at once get an honest loser instead of a
mixed-up file. **`checkpoint …snapshot-000000000005.uam`** — a saved snapshot, so a reopening process replays 0
transactions instead of 5; `--keep <n>` says how many you want kept and the report prints what it made of the ask
instead of silently obeying or ignoring it — asking for one here answered
`retention  kept 1 checkpoint(s), removed 0 (asked 1; floor 2), recovery starts from version 5`, because a store
needs somewhere to fall back to. **`digest d4154f23200e81d1`** — a fingerprint of the whole state; the same digest
elsewhere means the same data, byte for byte. And **`the whole-journal replay produces the same state`** — it
rebuilt everything from the beginning and agreed with itself, which *is* the durability test, run on your file now.

### 12.1 The double-click problem, solved in the file

The shop's `record_purchase` is `"idempotent": true`, which is what lets a call carry `--key` — and you already
did that in chapter 11.1, where the sale printed this line:

```text
  key        'till-R2' is journaled ahead of this call's records, so a repeat will be answered from the file
```

Now type that **identical command again**, character for character, key included:

```powershell
& $e run examples\shop.uar record_purchase reference=R2 sku=COFFEE quantity=2 placed_at=2026-12-22T09:05:00 --as clerk --state $d --key till-R2
```

You get the same answer, and the whole report is shorter because almost nothing happened:

```text
replayed  record_purchase  on shop 0.1.0  via interpreter
  total   9.00
  cost       0 step(s), depth 0, 0 row(s), 0 recompute, 0 verify, 0 answered
  state      4 object(s), 2 link(s)
  key        'till-R2' was answered before: the log holds that answer and this call added no byte
  lifecycle  current  (abort restores a clone, 2 checkpoint(s) kept, orderly shutdown required: false)
  memory     version 5, 5 transaction(s), 1129 byte(s) in 'data\shopdemo'
  written    nothing: the log had already answered 'till-R2', so this call took no version and wrote no byte
  recovered  checkpoint data\shopdemo\snapshot-000000000005.uam at version 5, then 0 transaction(s) / 0 record(s)
  notice     the log answered this request, and only its outputs were journaled: this is the first call's answer and not its whole report
```

Read the lines that changed shape: `cost 0 step(s)` — the body never ran, so there was nothing to measure;
`memory version 5` — the same version chapter 11.1 left behind, because a replay **takes no page** out of the diary;
and the last line, `notice`, is the program being careful with you — a replay returns the stored *answer*, not a
re-measurement of everything the first call reported, so `cost` and `reactive` are missing on purpose.

`--key` needs `--state` *and* an operation declaring `"idempotent": true` with `"mode": "command"`. Ask for it any
other way and you get exit `2` — you asked wrong — with a sentence naming the missing part. All three of these were
run on this machine:

```text
uar: `--key` needs `--state`: only a journaled store can remember that a request was answered
uar: 'give_drink' does not declare itself idempotent, so '--key water-fri' is refused: whether the same call twice is one fact or two is the definition's decision, not the command line's
uar: 'list_plants' is a query, so '--key look-1' has no effect to keep from happening twice
```

The middle one is the point of the whole design: *watering twice must water twice*, and the definition — not the
command line — is what says so.

### 12.2 Deleting is the one hard thing, so it is one narrow command

```powershell
& $e erase --state $s --confirm shop; "exit=$LASTEXITCODE"
```

```text
not erased  'data\plants'
error[UAR034] store.erase: erase: 'data\plants' belongs to the application whose identity is 0xdba6c82ea46ba958; `--confirm shop` means 0xf99e5117e30227ea, so this is not the store that name describes
  help: point --state at this application's own directory
exit=1
```

The exit code is `1`, not `2`: the command was well-formed and the **app refused it** — a name is not authority until
it matches the folder's own header. The correct command:

```powershell
& $e erase --state $s --confirm plants
```

```text
erased     'data\plants' (0xdba6c82ea46ba958 at 0.1.0): 724 byte(s) of journal, 1 checkpoint(s)
  left       every other file in the directory, which this command does not own
```

A typo in an app name cost you nothing, and `left every other file` is the promise that this command is narrow: it
destroys a journal and its checkpoints and never wanders through your folder.

**Try it.** Before erasing, run `& $e memory $p --state $s` and write down the `digest`; then walk chapters 5–11
again into a brand-new folder and compare. This was done for real while the book was written: the folder was erased,
the same five commands were typed again from an empty directory, and `memory` printed `digest d4154f23200e81d1` both
times. Equal digests mean you replayed exactly the same story.

---

## 13. Break it on purpose

**The idea.** The fastest way to learn what a system believes is to offend it politely. Every row below was run
against a copy of `book\plants.uar` in `target\` and every message is what the machine printed; make your own copy
and follow along:

```powershell
Copy-Item book\plants.uar target\scratch.uar
& $e compile target\scratch.uar; "exit=$LASTEXITCODE"
```

After every change below, run that second line again. Each block shows the `exit=` line PowerShell prints, so
you can see who is at fault without looking anything up.

### 13.1 A misspelled property

Change `{ "set": "p.name", "to": "name" }` into `{ "set": "p.nmae", "to": "name" }`:

```text
error[UAR201] operations.add_plant.body[1]: unit 'unit 'plants.unit.plant'' has no property 'nmae'
rejected: 1 error(s), 0 warning(s)
exit=1
```

Yes, the message says `unit 'unit …'` — an engine being a little too helpful about its own noun. What you need is
`body[1]` and `'nmae'`: the error names the **operation**, the **statement index** (counting from 0) and the **word**
it did not recognise, so you never search the file for a typo — the file tells you where it is.

### 13.2 A key the format does not know

Add `"garbage": 7` next to `"format"`:

```text
error[UAR101] <document>: unknown field 'garbage'; it is not part of the UAR definition format
rejected: 1 error(s), 0 warning(s)
exit=1
```

Nothing is quietly ignored. A misspelled key that *would* have mattered — say `"scle": 2` instead of `"scale"` —
silently meaning "no scale" is exactly the failure this refuses.

### 13.3 A body that writes what its signature never promised

Delete `"unit:drink"` from `give_drink`'s `writes` (so it becomes `"writes": ["rel:waters"]`):

```text
error[UAR506] operations.give_drink.body[1]: 'give_drink' creates an instance of 'drink', which its signature never declared it writes
error[UAR506] operations.give_drink.body[2]: the body of 'give_drink' writes 'd.day' onto a 'drink' it never declared it writes
error[UAR506] operations.give_drink.body[3]: the body of 'give_drink' writes 'd.ml' onto a 'drink' it never declared it writes
rejected: 3 error(s), 0 warning(s)
exit=1
```

One deleted word, three precise complaints. This is why the footprint (chapter 5.4) is not paperwork: the
runtime uses it to decide what a call may touch, so a lie about it is refused rather than rewarded.

### 13.4 Three ways to get exit code 2 (you asked wrong)

Type each of these on its own line and read the exit code:

```powershell
& $e run book\plants.uar water_everything --as caretaker --state data\plants; "exit=$LASTEXITCODE"
& $e compile does_not_exist.uar; "exit=$LASTEXITCODE"
& $e compile book\plants.uar --engine bytecode; "exit=$LASTEXITCODE"
```

```text
uar: 'plants' declares no operation named 'water_everything'. It declares: add_plant, give_drink, list_plants
exit=2

uar: does_not_exist.uar: 'not found'
exit=2

uar: `--engine`, `--max-steps`, `--max-depth`, `--max-rows`, `--max-impact` and `--key` belong to `uar run`
exit=2
```

The first one *lists your real operations* — the kind of message that ends an argument with the computer in four
seconds. The third is deliberate: `compile` never runs anything, so it refuses a flag that would only have pretended to.

### 13.5 The Windows gotcha that looks like a broken file

If you save your `.uar` with old PowerShell's `Set-Content`, or with Notepad on some settings, the file starts
with an invisible **byte-order mark**. Then:

```text
error[UAR100] <document>: expected value at line 1 column 1
rejected: 1 error(s), 0 warning(s)
exit=1
```

Your JSON looks perfect; it is the first three bytes of the file. Save as *UTF-8 without BOM* — in PowerShell 5.1,
`Copy-Item` a good file and edit that, or use VS Code / Notepad++ and pick "UTF-8". This book hit this exact error.

### 13.6 A truncated file

`compile tests\fixtures\broken.uar` is a checked-in file with a missing bracket:

```text
error[UAR100] <document>: EOF while parsing a list at line 6 column 0
rejected: 1 error(s), 0 warning(s)
exit=1
```

"EOF while parsing a list at line 6" is JSON-speak for *you never closed the `[` that started before line 6*.

Every one of these refused **before touching your data**: compile and command-line errors cost nothing, which is
what makes experimenting cheap.

**Try it.** Break something you suspect the checker cannot see — give a `query` a `"writes"` list, point a button at
that query, or declare `derived` and `default` on the same property — and see whether it is caught and with which
code. You are now reading the design, not just the docs.

---

## 14. Fix-it guide

Only the things a beginner actually meets. (The full table lives in [`../README.md`](../README.md) §9.)

| You see | It means | What to do |
|---|---|---|
| `Unexpected token 'compile' in expression or statement` | PowerShell needs the call operator | type `& $e compile …` |
| `ΓåÆ` / `ΓÇö` in output | the console is misreading UTF-8 | `[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; chcp 65001` |
| `expected value at line 1 column 1` on a file that looks fine | a byte-order mark | re-save as UTF-8 **without** BOM (13.5) |
| `warning[UAR401] … only warns` | your app has a `severity: "warning"` constraint (the shop does) | nothing — it is a reminder, not a failure. Exit code did not change |
| `UAR012 CAP.CHECK` | `--as` named a capability that lacks this operation | pass the right capability, or add the operation to its list |
| `UAR011` / `UAR010` | an argument is missing or not typed as declared | check the operation's `inputs` |
| `UAR013 … LOG.REFUSE` | your own `refuse` statement fired | the location says which statement; change the call |
| `UAR013 … TX.GUARD` | the operation's `precondition` was false about your arguments | change the argument; same code as the row above, different words, different fix |
| `UAR018 TX.VERIFY` | a constraint is untrue of the state the call *would* have left | change the value, or change the rule — nothing was written either way |
| `UAR016 MEM.FIND` | a `find` matched nothing | the name/`where` value does not exist yet; create it first, or run with the right `--state` |
| `UAR056` | two live rows would share a `unique` value | use another value; `retry yes` says asking again is the caller's fix |
| `UAR034` from `erase` | your `--confirm` names a different app than the folder holds | use the name the message's header identity belongs to |
| `UAR034` from `run` | that folder already holds a **different** app's store | pick another `--state` folder — one folder, one application |
| `ui needs a store and a view` | `ui` requires both | `& $e ui <file> --state <dir> --view <name>` |
| `--as and --arg need --press` | you asked a plain frame to invoke something | add `--press <button>` |
| your version number jumped after a failed call | it did not: `version` stays and `written nothing` prints | read the `written` line, not the first line |

**The one habit that fixes most mysteries:** add `--json`.

```powershell
& $e run $p list_plants --as looker --state $s --json
```

```json
{
  "app": "plants",
  "cost": { "answered": 0, "peak_depth": 1, "recomputed": 0, "rows": 8, "steps": 13, "verified": 0 },
  "memory": { "commits": 5, "version": 5, "written": { "outcome": "nothing to write",
    "reason": "a call that writes nothing takes no version, so it cannot conflict" } },
  "status": "executed"
}
```

(That is the real document with its longer branches left out — `--json` also prints `limits`, `lifecycle`,
`recovered`, the frame rows and more.) Every report is the same document, and the machine-readable version never has
a line wrapped awkwardly: `status`, `memory.written`, `lifecycle.verdict` and `recovered` explain almost anything.

---

## 15. What to build next

**The idea.** Three apps, each teaching the block the plant shelf did not.

| App | What it forces you to learn |
|---|---|
| **Todo list** | a `bool` you flip in a body (`"done"`), a `query` that filters, a `derived` `sum(not done)` count of what is left |
| **Library ledger** | an `n:n` relation (many members, many books) with an **attribute** on the relation itself (`due_on`), and a constraint reading `this.due_on` |
| **Gym log** | a `decimal(1)` weight, `min`/`max` on inputs, a `unique` date so a day can be logged once, and a `derived` best lift |

Then read [`examples\shop.uar`](../examples/shop.uar) — 4 units, 4 relations, one `n:n` with attributes, five
constraints of both severities, three capabilities, two views, seven operations including a `refuse` that
protects stock. It is the same language as chapter 5 with every feature switched on.

**Check your work like the project does.**

```powershell
cargo build
cargo test                                    # the whole suite; if it is green, the docs are true
cargo fmt --check
cargo clippy --all-targets -- -D warnings
$env:RUSTDOCFLAGS = "-D warnings"; cargo doc --no-deps --document-private-items
```

All five passed on this machine: `cargo test` ended at **831 passed / 0 failed / 2 ignored** (its biggest suites: 516
unit tests, 70 in `tests\cli.rs`, 45 in `tests\memory.rs`), `cargo fmt --check` exited `0`, clippy printed no
warning, and `cargo doc` generated `target\doc\uar\index.html` with no warning either. The saved runs
(`target\book_cargo_test.txt`, `target\book_clippy.txt`) live under the git-ignored `target\`, so they exist on the
machine that wrote this book and not in a fresh clone. If your results disagree, your tree is not the tree this book
was written against — exactly the situation those commands exist to catch.

`cargo test` runs the real `uar.exe` as a subprocess and asserts on its exit codes, its stdout and the bytes its
store ends up holding. If you add a fixture and a test under `tests\`, you have contributed in the way this
repository wants: **verification lives in Rust**, and a claim in a document is held to that same rule.

**Where to read next.**

| Document | For |
|---|---|
| [`../README.md`](../README.md) | the reference. §4 commands, §5 the document, §6 expressions, §8 every `UARnnn` |
| [`docs/UAR_MASTER_PLAN.md`](../docs/UAR_MASTER_PLAN.md) | the authoritative design: what each engine must own and must never own |
| `src\lib.rs` | one file: the map, the direction, the Safety table |
| `tests\cli.rs` | the product's stories, told as commands a person would type |

---

## 16. Words, in plain language

| Word | Plain meaning here |
|---|---|
| **definition** | your `.uar` file. The description of the app |
| **state** | the data, on disk, in the folder you passed to `--state` |
| **unit** | a kind of thing ("a plant") |
| **property** | a fact about one thing ("its name") |
| **relation** | a connection between two kinds of thing ("a plant has drinks") |
| **cardinality** | how many on each side: `1:1`, `1:n`, `n:1`, `n:n` |
| **derived** | a fact computed from other facts and never stored |
| **constraint** | a rule the *state* must obey |
| **precondition** | a rule about the *call* that must be true before the body runs |
| **operation** | a verb. `query` = reads only. `command` = changes state |
| **footprint** | the `reads` / `writes` list. A promise about what a body may touch |
| **capability** | a named group of operations. You hold one with `--as` |
| **view** | a screen: `list` (rows) or `form` (one row, editable fields) |
| **element** | one part of a view: a heading, a table, a status line, a field, a button |
| **frame** | one painted snapshot of one view. `uar ui` paints exactly one and exits |
| **transaction** | one all-or-nothing change. It either commits a new version or writes nothing |
| **version** | the page number of the diary. Every accepted write takes the next one |
| **journal** | the appended list of transactions (`state.uamj`) |
| **checkpoint / snapshot** | a saved picture of the state at a version, so reopening does not reread everything |
| **digest** | a fingerprint of the state. Equal digests mean equal data |
| **idempotent** | "doing it twice is the same as once". Makes a replay safe with `--key` |
| **migration** | a declared step that carries an old store across a schema change |
| **engine** | which machine retires the instructions: `interpreter` (default) or `bytecode`. Same answers |
| **`UARnnn`** | the number on every refusal. `100`–`104` the file format, `110`–`112` names, `200`–`214` resolution ("that name is not declared"), `300`–`309` typing, `400`–`403` constraints, `500`–`513` operations, `600`–`604` views, `700`–`704` expressions, `800`–`802` dependency (checked at compile time), `900`–`902` the compiled image, `000`–`029` running, `030`–`049` the store, `050`–`059` the transaction, `060`–`069` dependency at run time, `070`–`079` the frame, `080`–`083` the store's lifecycle |

---

## 17. Cheat sheet

```powershell
# set up once per window
cd D:\UAR; cargo build; $e = ".\target\debug\uar.exe"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; chcp 65001 | Out-Null

# the app
& $e compile <file>                    # is the definition valid?
& $e info    <file>                    # what did I declare? (counts)
& $e status                            # how far does this build reach?

# the data
& $e run <file> <op> name=value --as <cap> --state <dir>
& $e run <file> <op> ... --state <dir> --engine bytecode     # same answer, other machine
& $e run <file> <op> ... --state <dir> --key <text>          # replay-safe (idempotent commands)
& $e run <file> <op> ... --as <cap>                           # no --state = a world that dies with the process

# the screen
& $e ui <file> --state <dir> --view <name> [--select 0] [--width 100]
& $e ui <file> --state <dir> --view <name> --press <element> --arg k=v --as <cap>
& $e ui <file> --state <dir> --view <name> --diff <other-dir>

# the file
& $e memory <file> --state <dir> [--keep 3]
& $e erase  --state <dir> --confirm <app-name>

# when stuck
--json                                 # the same report as one document
& $e help                              # every command, and what each flag is for
```

Three sentences to keep:

* **You write one file.** `uar` owns the data, the rules, the memory and the screen.
* **Exit `0` yes, `1` the app refused, `2` you asked wrong.**
* **Nothing half-happens.** If the report says `written nothing`, your diary really is untouched.
