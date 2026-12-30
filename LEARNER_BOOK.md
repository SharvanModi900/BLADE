# The Little UAR Book

**A beginner's guide to the Unified Application Runtime**

*Written for people who have never opened this repository before. No jargon without a plain sentence
beside it.*

---

## How to use this book

You do not need to know how `uar` is written inside. You need a keyboard and about an hour.

Every chapter has the same shape:

| Block | What you do |
|---|---|
| **The idea** | Two or three sentences. Read them once. |
| **Type this** | Copy it into your terminal. |
| **You will see** | What this machine really printed. Not a picture, not a guess — the actual text. |
| **Why it matters** | The one thing to remember. |
| **Try it** | A tiny change so the knowledge becomes yours. |

Everything printed in this book was run on a Windows 11 machine on 22 December 2026 with the build in this
folder. If your output differs, one of us is wrong, and it is probably the book — so `cargo test` exists, and
it is green.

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
17. [Bonus demo: the picture half of this repository](#17-bonus-demo-the-picture-half-of-this-repository)
18. [Cheat sheet](#18-cheat-sheet)

---

## 1. What this thing is

**The idea.** Most programs need four things: a place to keep data, rules about that data, a way to change it,
and a screen. Usually you build those four separately and spend your life gluing them together. UAR says:
describe all four in one file, and the program (`uar.exe`) does the rest.

That description file has the ending `.uar`. It is plain text in JSON — the format that looks like a shopping
list inside curly braces. You can open it in Notepad.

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

You never write: a database query, a migration script, a cache, a screen, a "running total" variable. The
total is *declared*, and the runtime works out which totals a change affects and which line of the screen has
to be repainted.

**Why it matters.** One file, one program, one folder of history. That is the whole mental model. Everything in
this book is a detail of those three.

---

## 2. Before you type anything

**The idea.** You need Rust (one install), then one build command. Then three Windows habits that stop 90 % of
"the docs are lying to me" moments.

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

`cargo build` takes a while the first time. After that it is quick, and this was measured rather than guessed: a
build with nothing changed finished in **0.3 s**, and a build after touching one source file took **7.8 s**. The
second line only saves typing — `$e` now means "the program".

Sit test:

```powershell
& $e status
```

You will see one honest line beginning `milestone 8/8:` and ending with what this build actually guarantees.
It is long on purpose. It is the program admitting exactly how far it reaches.

### 2.3 Three habits that save you an afternoon

**1. A path inside a variable needs `&` in front of it.**

```powershell
& $e compile examples\ledger.uar        # works
$e compile examples\ledger.uar          # Unexpected token 'compile'
```

**2. Old PowerShell has no `&&`. Use `;`** to put two commands on one line.

```powershell
& $e compile book\plants.uar; "exit=$LASTEXITCODE"
```

Read `$LASTEXITCODE` right after the call. It is how you see what the program thought (chapter 6).

**3. Odd characters? Fix the console, not the program.**

```powershell
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; chcp 65001 | Out-Null
```

Without it you may see `ΓåÆ` where the program wrote `→`. The program's bytes are fine; the window is
misreading them.

**Why it matters.** None of this is about UAR. It is about Windows PowerShell. Once the habits are automatic,
every chapter here works exactly as printed.

---

## 3. Your first demo, in two minutes

**The idea.** Before you write anything, see something finished. This repository ships a tiny complete app
called **ledger**: accounts, money in and out, a running balance, and a screen. Type these lines in order, then
read the frames.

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

Stop on three things.

* You typed **no arithmetic**. `balance` was never added up by you. In the file it is one line:
  `"derived": "sum(holds.amount)"`. The `1200` and the `-80` went in as two separate writes and the answer
  `1120` came out — and the line starting `because` explains *why* the program knew to re-check that one
  account's total.
* `version 3` and `469 byte(s)`: your data now lives in the folder you named as a **journal** — a growing list of
  what happened. Close the terminal and open it again; the numbers are still there.
* The screen is printed text. `ui` means "paint one frame of one view", and one frame is all it does. There is
  no event loop and no mouse. A frame is an honest snapshot.

> **A word about line order.** The report goes to *stdout* and the `error[…]` line goes to *stderr*. When you
> run one command in a normal window the two streams can arrive in either order, so `refused` may print before
> or after the error. **The lines are stable; their order is not.** Never write a script that reads the first
> line — read the exit code, or use `--json`.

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

A rule you never wrote (it was already in the file, in nine lines) stopped a fat-finger amount. And look at the
last two lines: the world still holds **3 objects and 2 links**, and the log **was never written**. Not a
partial write, not a balance of `10001119`. The whole call is undone.

**Try it.** Run `& $e memory $f --state $s` and find your two amounts in the history as **v2** (`entry-1`,
`1200`) and **v3** (`entry-2`, `-80`). Then post the same entry again — the version goes up to `4`, because it
is a *new* event rather than an edit of the old one. History is never rewritten here.

> **Note on the numbers above.** They come from a *fresh* folder. If you run the demo twice, your version will
> be `4`, `5`, `6`… That is the journal remembering you, and it is correct. To start clean:
> `& $e erase --state $s --confirm ledger`.

---

## 4. The one file you write

**The idea.** A `.uar` file has eight blocks. Seven of them are just nouns and verbs. You will meet them in the
order you actually need them. Think of **a paper form at a club** — what counts as a member, what a subscription is,
who may take money, what the noticeboard shows:

| Block | In plain words | On that form |
|---|---|---|
| `format`, `app` | "this is a UAR file, and here is its name" | the heading of the form |
| `units` | the **kinds of thing** you keep | "what counts as a Member" |
| `relations` | how things **connect** | "a member may hold many subscriptions" |
| `constraints` | **rules** the data must obey | "no subscription above a million" |
| `capabilities` | **who is allowed** to do what | "only the treasurer takes money" |
| `operations` | the **verbs** — the only way anything changes | the forms you fill in at the desk |
| `views` | the **screen** you look at | the noticeboard |

Here is the whole ledger in miniature, with a plain-words comment on every line. It is `examples\ledger.uar`
cut down to the parts that matter for reading:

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

Three details that cause the most beginner confusion, settled now:

* **`required: true`** means the blank form is refused. **`unique: true`** means a second account called
  `Rent` is refused. Both are *declarations*; you never write the check yourself.
* **A type is exact.** `"text(40)"` is text with a 40-character limit. `"int"` is a whole number.
  `"decimal(2)"` is money with exactly two digits after the point — and `9.999` is refused *before your
  operation runs*, because it does not fit the type (you will see that in chapter 9).
* **`derived` means never stored.** The balance exists only as an answer to a question. That is why it can
  not go out of date.

**Why it matters.** There are no other blocks. When you meet `operations` and `views` in chapter 5 you will
have seen the entire language of a `.uar` file.

**Try it.** Open `examples\ledger.uar` in an editor next to this book. Find each of the seven blocks. There is
nothing hidden in that file that is not in the table above. The same app, laid out exactly the way this chapter
prints it, is sitting next to this book as [`book/book.uar`](book.uar) — 53 lines, and
`& $e compile book\book.uar` answers `accepted: ledger (2 unit(s), 1 relation(s), 3 operation(s), 0 warning(s))`,
the same counts chapter 3 printed for `examples\ledger.uar`.

---

## 5. Build your own app: the plant shelf

**The idea.** You write a real app now: **plants**. Each plant has drinks of water recorded against it, and a
running total of millilitres. It is the ledger with different nouns, which is exactly how you should start your
own work — copy something that already compiles and rename it.

The finished file is in this book's folder: [`book/plants.uar`](plants.uar). It is checked, compiled and run.
Type it along with the steps (or open that file and read it against the steps — the same thing, and faster).

From here on, every chapter continues this one app in `data\plants`. Run the commands in chapter order.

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

That is your habit: **write a little, compile, repeat.** `compile` reads the file and refuses it with a
location if something is off. It never touches your data.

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

Read `"cardinality": "1:n"` as *one plant, many drinks*. `on_delete_inverse: "restrict"` means you cannot
delete a drink that still belongs to a plant — that would silently change a total.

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

* **`query` vs `command`.** A query only reads and may not write anything. A command changes state and *must*
  say what it changes. `list_plants` is `"mode": "query"` with no `writes`; `give_drink` is a `command` that
  declares `writes: ["unit:drink", "rel:waters"]`.
* **`reads` / `writes` is called the footprint**, and it is not paperwork. A body may only touch what its
  footprint declares. Chapter 13 breaks this on purpose and shows you the error.

`"idempotent": true` on `list_plants` says "asking twice is harmless". `give_drink` says `false`, because
watering twice really does give the plant twice as much water. That is a business decision, not a code one.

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

`"kind": "list"` is a table of rows; `"kind": "form"` (you will meet it in chapter 11) is one row spread out
vertically with editable fields. A button names an operation — it holds no logic of its own, so a screen can
never do something the definition did not allow.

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

`info` counts what you declared. When the counts look wrong, you have found the mistake before any data does.

**Why it matters.** You have now written every block that exists. Everything from here is *using* the app you
made.

**Try it.** Copy the file to `target\scratch.uar`, change `"unique": true` on `name` to `false`, compile the
copy, and add two plants both called `Basil` with `--state data\scratch`. Watch whether the second one survives.
It does: `add_plant` prints `executed` and commits, because with `unique` switched off nothing is left to refuse
it — the shelf then shows two rows both named `Basil`. That is what the one word was doing for you.
Then delete the copy. Keep `book\plants.uar` as printed, because the next chapters build on it — and use a
throwaway folder like `data\scratch` whenever you want to poke at something without disturbing the story here.
(`data\` is git-ignored, so nothing you create there can accidentally end up in the repository.)

---

## 6. Verbs: how anything actually happens

**The idea.** Nothing in your app happens by itself. You call one operation, `uar` runs it inside **one
transaction** (all of it or none of it), and it prints a report. That is the entire runtime.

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

Chapter 7 explains every line. For now, three facts to keep.

**1. `name=Monstera` is not a string glued into a query.** The program looks up `name` in your operation's
`inputs`, sees `text(40)`, and reads the value at that type. Too long, wrong shape, unknown argument — it
refuses before your body runs, and it exits with code `2` (you asked wrong), not `1` (the app refused).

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

No `--state` means a fresh, empty world that dies with the process. In that world there is no plant called
Monstera, so the `find` in the body found nothing, so the call was refused and **0 objects remain**. It is a
good habit to test a brand-new idea with no `--state` at all — an instant answer, and nothing to clean up
afterwards.

**3. The exit code tells you who was at fault.**

```powershell
& $e run $p list_plants --as looker --state $s; "exit=$LASTEXITCODE"
```

| Code | Meaning | Whose problem |
|---|---|---|
| `0` | accepted — the call ran and the engines said yes | nobody |
| `1` | rejected — the command line was fine; **your app or its data refused** | the app's rule, or your arguments |
| `2` | could not run — missing file, unknown operation, a flag in the wrong place | the way you typed it |

A lost write race is `1`, not `2`: you asked correctly and the state said no. That distinction is designed, and
it is worth reading a report twice before deciding which of the two you are looking at.

**Try it.** Call an operation that does not exist: `& $e run $p water_everything --as caretaker --state $s`.
Read the answer, note the exit code, and note that the program listed the three operations you *do* have.

---

## 7. Reading a report, line by line

**The idea.** Every `run` report says the same four things: what happened, what it cost, what the state is now,
and what it wrote. Here is chapter 6's report with a plain-English label on each line.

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

Two things about the style of these reports.

* **Numbers, not adjectives.** Nothing here says "fast" or "small". It says `61 step(s)`, so you can compare two
  runs and be sure you are comparing the same thing.
* **The `because` line is the one to read first when a total looks wrong.** It names which object, which
  property and which link caused the recomputation. If it names the wrong thing, your `derived` rule is written
  against the wrong relation.

**Why it matters.** You will spend your time reading these reports instead of writing plumbing. Learn the eleven
lines once and every app here becomes legible.

**Try it.** Give a drink to `Basil`. Look at `repaint`: the same screen element (`watered`) moves, but the
`because` line will name plant **#2**. Same rule, different instance — and the report proves it touched only one
plant.

---

## 8. Numbers you never have to update

**The idea.** A **derived** property is a fact that is *recomputed* instead of *stored*. `total_ml` is
`sum(waters.ml)` — the litres of every drink linked to that plant. You never add it up, so you can never forget
to.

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

Monstera has had two drinks (`300 + 250`) and Basil has had none. Both totals are correct, and neither is
stored anywhere. Look at two lines:

* **`0 recompute`, `13 step(s)`** — a query does not re-add the whole building. It reads the answers that are
  already known to be correct. (13 steps for the whole shelf, against 61 for one drink.)
* **`written nothing: this call read, so it took no version`** — reading costs no diary page. Your journal holds
  *events*, not *looks*.

When you water a plant, the report grows two extra lines that explain the total moving. Chapter 7's drink had:

```text
  reactive   4 change(s) reached 1 answer(s); 0 cached answer(s) dropped
  because    derived 'plants.prop.plant.total_ml' for plant #1 because a link of 'plants.rel.waters' (plant #1 -> drink #1), reached over 'plants.rel.waters'
```

and chapter 12's `memory` report prints the same promise about the file itself: *derived entries are rebuilt
from the state, never read from a file*.

Three rules worth memorising:

1. A derived property is **never written by a body**. Trying to `set` one is refused at compile time.
2. A derived rule may follow a **relation** (`sum(waters.ml)`) or read the **same row** (`stock - reserved`,
   which is how the shop's `available` works).
3. If a rule needs a fact the *caller* supplied — "is there enough stock for **this** order?" — it is not a
   property. It is a `refuse` inside an operation (chapter 9).

**Why it matters.** The classic bug in every program is a stored running total drifting away from the rows it
totals. This removes the bug class by removing the storage.

**Try it.** Paint the shelf: `& $e ui $p --state $s --view shelf`. You will see two rows, `550` and `0`, and one
watering can change only one of them — which is what chapter 11's button press will prove. Then open
`data\plants\state.uamj` in an editor. You will find the word `Monstera` (text is kept as text) and you will not
find `550` anywhere in it. Be careful what you conclude: the journal is **binary**, so even the *stored* `300`
is not sitting there as three characters — this look is about the format, not a proof. The proof is chapter 12's
`memory` report, which states it outright: `derived 14 entr(ies) rebuilt from the state, never read from a file`.

---

## 9. Saying no: rules, types and limits

**The idea.** Your app refuses bad calls at the **earliest honest moment**. There are five doors, cheapest
first, and each prints something different. All five already exist in the files in this repository.

| Door | You declare | You see | Exit |
|---|---|---|---|
| 1. the **type** | `{ "type": "decimal", "scale": 2 }` | `uar: 'price' of 'add_product' is a decimal(2): '9.999' has more fractional digits than the declared scale 2` | `2` |
| 2. an input's **min / max** | `{ "name": "quantity", "type": "int", "min": 1 }` | `error[UAR011] operations.add_stock.inputs.quantity: SEM.MATCH: argument 'quantity': minimum is 1, the value is 0` | `1` |
| 3. a **precondition** | `"precondition": "len(day) >= 1"` | `error[UAR013] operations.give_drink: TX.GUARD: the declared precondition is false` | `1` |
| 4. a **refuse** in a body | `{ "refuse": "row.available < quantity", "message": "the shop does not hold that many" }` | `error[UAR013] operations.record_purchase.body[1]: LOG.REFUSE: the shop does not hold that many` | `1` |
| 5. a **constraint** on the state | `{ "on": "unit:drink", "check": "ml <= 5000" }` | `error[UAR018] … TX.VERIFY: a plant cannot drink five litres in one go` | `1` |

Doors 1–4 look at the *call*. Door 5 looks at the *state the call would leave behind*, which makes it the
strongest and the last one checked.

One thing to notice in that table: `UAR013` appears twice, with **different words after the colon** —
`TX.GUARD: the declared precondition is false` (door 3, about your *arguments*) and
`LOG.REFUSE: the shop does not hold that many` (door 4, about your *data*). Same number, same exit code, two
different things to fix, and the two words tell you which one you are looking at. That was checked by running
`give_drink … day=` (an empty day, so `len(day) >= 1` is false): it prints `TX.GUARD`, exits `1`, and rolls back
with `written nothing`.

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

Read the last two lines together: the version is **still 4** and the log **was never written**. The drink did
not half-happen. `4 object(s) and 2 link(s) remain` is the program promising the world is exactly as it was
before you asked.

Doors 1 and 4 come from the shop, which is the next file you should read. Set its shelf up first (the shop is a
bigger app, so this is the smallest thing you have to do to make its numbers appear):

```powershell
$d = "data\shopdemo"
& $e run examples\shop.uar add_product sku=COFFEE name=Cold-brew price=4.50 --as owner --state $d
& $e run examples\shop.uar add_product sku=TEAPOT name=Pot price=12.00 --as owner --state $d
& $e run examples\shop.uar add_stock sku=COFFEE quantity=3 --as clerk --state $d
```

Each prints `executed` and lands on a new version; the third also prints
`derived 'shop.prop.product.available' … because the field 'shop.prop.product.stock'` — `available` is
`stock - reserved`, another number nobody stored. (Every shop command also prints one
`warning[UAR401] … only warns` line, because the shop declares one warning-severity constraint. It is a
reminder, not a failure: chapter 14.)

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

`body[1]` says **which statement** refused it — the second one, the `refuse` — and the rollback line says no
purchase, no line and no stock change were left behind. The rule lives in the body rather than in `constraints`
because it compares the sale with a quantity only the caller knows.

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

`executed, not durable` is the honest phrase: the body ran, and then the **commit** said no. Look at the two
lines above the refusal — `4 object(s), 2 link(s)` and `version 4` are still exactly what chapter 6 left behind,
so the file is unchanged and no page of the diary was torn off for a plant that was not allowed in. `retry yes`
tells the caller that changing the name is enough. When you build a real program on top of this, that `retry`
word is what you show the user.

**Why it matters.** Every one of these is a *declaration* in the `.uar` file. Not one is an `if` you have to
remember to write in the right place.

**Try it.** In a copy of the file, change `ml <= 5000` to `ml <= 100`, compile, water with `ml=300`, and read
the refusal. It is worth seeing what came back on this machine:

```text
error[UAR018] operations.give_drink: TX.VERIFY: a plant cannot drink five litres in one go
```

The rule changed; the **sentence did not**. The engine checked `ml <= 100` and then quoted *your* message, which
now claims five litres. That is the lesson: a constraint's `check` and its `message` are two separate
declarations, and only the first one is enforced. Change both, and the error becomes true again. That loop is
the whole job of designing rules.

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

`looker` holds exactly one operation (`list_plants`), so `add_plant` refuses — and it refuses **before the body
runs**. It did not create a fern and then delete it. It never started.

Three habits:

* `--as` is **repeatable**: `--as looker --as caretaker` holds both. Leave it out and you hold *nothing*, so any
  gated operation refuses.
* Painting a frame invokes nothing, so `--as` on a plain `ui` is refused:
  `uar: --as and --arg need --press: painting a frame invokes no operation` (exit `2`). An option that would do
  nothing is a lie about what ran, and this project refuses to tell one.
* The shop shows the useful shape: `shopper` looks, `clerk` sells and restocks, `owner` adds products. Three job
  titles, three capability lists, no permission code.

**Why it matters.** Permission rules sit in the definition, where you can read them all at once, instead of
scattered through the places that change data — which is where they get forgotten.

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

Nothing here was written by hand: Monstera's `550` is added by the runtime, and Basil's `0` is what an empty
`sum` answers. `ui` needs no capability, because painting invokes nothing.

Those `#…:1` strings are the row's **identity**: an app-wide fingerprint, a colon, a row number. They are
stable — the same plant keeps the same identity in every frame — which is exactly *why* the program can say
"only this line moved" instead of redrawing the world.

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

* `v4 → v5` — one transaction, one new diary page.
* `1 answer(s) reached` — one derived total depended on what this write changed.
* `closed …` — the session verified the log and left a **checkpoint**, so the next process does not reread the
  whole diary.
* Then the frame, painted from the version that just committed. The press line goes to *stderr* and the frame is
  the whole of *stdout* — that is why piping this to a file gives you a clean frame.

A press that a rule refuses still shows the frame, unchanged, so you can see that nothing moved. The shop needs
one more thing first: chapter 9 left it at version 3 with three coffees, so sell two of them now — this is the
sale chapter 12.1 comes back to, which is why it carries `--key`:

```powershell
& $e run examples\shop.uar record_purchase reference=R2 sku=COFFEE quantity=2 placed_at=2026-12-22T09:05:00 --as clerk --state $d --key till-R2
```

It prints `executed  record_purchase`, answers `total 9.00`, moves the shop to **version 4**, and adds one line
chapter 12 explains: `key 'till-R2' is journaled ahead of this call's records, so a repeat will be answered from
the file`. Now restock the teapot, which really does move a number. Chapter 9's `warning[UAR401]` line prints
above every shop command and is left out of the two blocks below so the lines that matter stay visible:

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

Exit `1` means "something moved"; exit `0` would mean the two frames are identical. The machine did the arithmetic
for you: **`7 line(s) unchanged`**, and one row moved, printed as the `-` / `+` pair — because rows are matched by
identity, not by position. Insert a row above and the comparison does not shift.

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

Four lines to understand:

* **`each naming the version it read from, with no gap in the chain`** — every transaction says "I was written
  knowing version *n*". That is how two programs writing at once get an honest loser instead of a mixed-up file.
* **`checkpoint …snapshot-000000000005.uam`** — a saved snapshot, so a reopening process replays 0 transactions
  instead of 5. `--keep <n>` says how many of those you want kept, and the report prints what it made of the ask
  instead of silently obeying or ignoring it. Asking for one on this folder answered
  `retention  kept 1 checkpoint(s), removed 0 (asked 1; floor 2), recovery starts from version 5` — two is the
  floor, because a store needs somewhere to fall back to.
* **`digest d4154f23200e81d1`** — a fingerprint of the whole state. The same digest elsewhere means the same
  data, byte for byte.
* **`the whole-journal replay produces the same state`** — it rebuilt everything from the beginning and agreed
  with itself. That line *is* the durability test, run on your file, right now.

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

Read the lines that changed shape. `cost 0 step(s)` — the body never ran, so there was nothing to measure.
`memory version 5` — the same version chapter 11.1 left behind after the restock; a replay **takes no page** out
of the diary. And the last line, `notice`, is the program being careful with you: a replay returns the stored
*answer*, not a re-measurement of everything the first call reported, so lines like `cost` and `reactive` are
missing on purpose rather than by accident.

`--key` needs `--state` *and* an operation declaring `"idempotent": true` with `"mode": "command"`. Ask for it
any other way and you get exit `2` — you asked wrong — with a sentence that says which part was missing. All
three of these were run on this machine:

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

The exit code here is `1`, not `2`: the command was well-formed and the **app refused it**. A name is not
authority until it matches the folder's own header. The correct command:

```powershell
& $e erase --state $s --confirm plants
```

```text
erased     'data\plants' (0xdba6c82ea46ba958 at 0.1.0): 724 byte(s) of journal, 1 checkpoint(s)
  left       every other file in the directory, which this command does not own
```

**Why it matters.** A typo in an app name cost you nothing. And `left every other file` is the promise that this
command is narrow: it destroys a journal and its checkpoints, and never wanders through your folder.

**Try it.** Before erasing, run `& $e memory $p --state $s` and write down the `digest`. Then walk chapters 5–11
again into a brand-new folder and compare the digests. This was done for real while the book was written: the
folder was erased, the same five commands were typed again from an empty directory, and `memory` printed
`digest d4154f23200e81d1` both times. Equal digests mean you replayed exactly the same story — which is the most
reassuring thing this book can teach you.

---

## 13. Break it on purpose

**The idea.** The fastest way to learn what a system believes is to offend it politely. Every row below was run
against a copy of `book\plants.uar` in `target\`, and every message is what the machine printed. Make your own
copy and follow along:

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

(Yes, the message says `unit 'unit …'` — an engine being a little too helpful about its own noun. The part you
need is `body[1]` and `'nmae'`.)

It names the **operation**, the **statement index** (`body[1]`, counting from 0) and the **word** it did not
recognise. You never search the file for a typo; the file tells you where it is.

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

The first one *lists your real operations*, which is the kind of error message that ends an argument with the
computer in four seconds. The third is deliberate: `compile` never runs anything, so it refuses a flag that
would only have pretended to.

### 13.5 The Windows gotcha that looks like a broken file

If you save your `.uar` with old PowerShell's `Set-Content`, or with Notepad on some settings, the file starts
with an invisible **byte-order mark**. Then:

```text
error[UAR100] <document>: expected value at line 1 column 1
rejected: 1 error(s), 0 warning(s)
exit=1
```

Your JSON looks perfect. It is the first three bytes of the file. Fix it by saving as *UTF-8 without BOM* (in
PowerShell 5.1: `Copy-Item` an existing good file and edit that, or use VS Code / Notepad++ and pick "UTF-8").
This book hit that exact error while producing section 13.1, so you are not the first.

### 13.6 A truncated file

`compile tests\fixtures\broken.uar` is a checked-in file with a missing bracket:

```text
error[UAR100] <document>: EOF while parsing a list at line 6 column 0
rejected: 1 error(s), 0 warning(s)
exit=1
```

"EOF while parsing a list at line 6" is JSON-speak for *you never closed the `[` that started before line 6*.

**Why it matters.** Every one of these refused **before touching your data**. Compile errors and command-line
errors cost nothing, which is what makes experimenting cheap.

**Try it.** Break something you suspect the checker cannot see: give a `query` a `"writes"` list, point a button
at that query, or declare `derived` and `default` on the same property. Find out whether the engine catches it,
and which code it uses. You are now reading the design, not just the docs.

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
`recovered`, the frame rows and more.)

Every report is the same document, and the machine-readable version never has a line wrapped awkwardly.
`status`, `memory.written`, `lifecycle.verdict` and `recovered` are the four fields that explain almost
anything.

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

All five were run for this book and all five passed on this machine: `cargo test` ended at **831 passed /
0 failed / 2 ignored** (its biggest suites: 516 unit tests, 70 in `tests\cli.rs`, 45 in `tests\memory.rs`),
`cargo fmt --check` exited `0`, `cargo clippy --all-targets -- -D warnings` printed no warning, and the documented
run generated `target\doc\uar\index.html` with no warning either. The two test and lint runs are saved in
`target\book_cargo_test.txt` and `target\book_clippy.txt` — note that `target\` is git-ignored, so those files
exist on the machine that wrote this book and not in a fresh clone. If your results disagree, your tree is not the
tree this book was written against — which is exactly the situation those commands exist to catch.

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

## 17. Bonus demo: the picture half of this repository

**The idea.** Everything above is the **runtime** (`src\`). The folder `crates\` is a different project living in
the same repository: a desktop **drawing engine** (DVR) — windows, text, layout, and an asset engine that loads
images and fonts without wasting memory. It has its own beginner-accessible demo: a real window on your screen.

```powershell
$env:DVR_DEMO_FRAMES = "260"; $env:DVR_DEMO_FLAGS = "auto"
cargo run --release -p first_window --example resource_demo
```

A window opens, tiles appear, and the whole lifecycle runs by itself (that is what `auto` means). One warning
before you type it: `--release` has to compile the drawing crates first, and that is the slow part on a modest
machine — the workspace release build recorded in `target\m6_release_build.txt` took 63 minutes here, and it is a
one-time cost per machine. (`target\` is git-ignored, so those recorded logs only exist on the machine that
wrote this book. Nothing here depends on them.)

When the demo runs it prints what happened as it goes. These are real lines from the run that produced this book
(`target\book_demo_auto.txt`):

```text
DVR resource_demo: segoeui.ttf → face 0; 14 resources registered, 12 tile(s) loading from …\Temp\dvr_resource_demo through a 2-worker, 32-deep queue
DVR resource_demo: 13 tile(s) drew a texture on frame 0 — 14 resources in the engine, 8 of them sharing existing content (6 group(s), 288 KiB never allocated)
DVR resource_demo: 4 tile(s) hidden — references dropped, so the policy sees them as evictable
DVR resource_demo: loss handled — 5 texture(s) given up, 17 resource(s) pulled out of a realized state, 43 batch(es) dropped, 92 glyph(s) kept on the CPU side
DVR resource_demo: device rebuilt (generation 2) — every texture is remade by the next syncs, and 18 logical resource(s) never moved
DVR resource_demo: 260 frames, 14 resources over 6 contents, 5 textures holding 327 KiB, 10 uploads / 29 attaches (74% reused) / 0 releases, … 4 eviction(s), 4 tile(s) retired, device generations 2
```

What you are watching, in one sentence each: twelve tiles come off disk on background threads; only **six**
distinct pictures exist, so **288 KiB is never allocated**; hiding tiles lets the memory policy evict them and
they come back on their own; the graphics device is *destroyed on purpose* and rebuilt, and no id changes. The
last line is the summary: `74% reused` is arithmetic over `10 uploads / 29 attaches` — of the 39 times a tile
asked the device for a picture, 29 were answered by pointing at a texture that already existed instead of making
a new one.

The final report it prints twice (identical both times) is worth reading for the honesty of one line:

```text
  integrity: 0 stale references, 0 illegal transitions, 0 unbalanced releases, 0 dropped completions, 2 version bumps, 0 orphaned followers
```

**If you want to drive it yourself**, clear the two variables and the window keeps painting until you close it
(`DVR_DEMO_FRAMES` is only what makes it stop by itself):

```powershell
Remove-Item Env:DVR_DEMO_FRAMES, Env:DVR_DEMO_FLAGS -ErrorAction SilentlyContinue
cargo run --release -p first_window --example resource_demo
```

Then press keys in the window:

| Key | What it does |
|---|---|
| `N` | add four more tiles while you watch (they cost no decodes and no textures — the content already exists) |
| `H` / `S` | hide the tiles (dropping references) / show them again |
| `E` | tighten the memory budget so the eviction policy has to answer |
| `U` | replace one tile's picture (it keeps drawing the old one until the new decode lands) |
| `F` | swap the font's bytes (the text keeps its place; the shapes are re-drawn) |
| `D` | destroy the graphics device and recover it |
| `X` | retire tiles for good |
| `G` | make the host *decline* one eviction — a copy that cannot be re-read is kept, and the unmet budget is reported |
| `I` | switch between the incremental frame loop and the classic one |
| `R` | print the engine's full report |

That drawing half lives in its own crates under `crates\` (nine of them: `dvr-core`, `dvr-window`,
`dvr-resource` and six more), and the parts worth looking at are the four demos in
`crates\first_window\examples\`: `resource_demo` (the one above), `scene_demo`, `interaction_demo` and
`incremental_demo`. None of it is required for anything in chapters 1–16 — you can use every part of UAR without
ever opening that folder.

---

## 18. Cheat sheet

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
