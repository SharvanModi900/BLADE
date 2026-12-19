# Milestone 4 — memory engine baseline

Step 1 of [the audit closure brief](../UAR_MASTER_PLAN.md), recorded before any behaviour changes. It exists so that
every later claim about the Memory Engine's cost is a number somebody measured on this tree rather than an
impression, and so that a fix can be checked against a figure that was fixed in advance. Nothing here optimized
anything: the only file this step changed is [`tests/performance.rs`](../../tests/performance.rs), and no `src` file
was touched. Findings are named by the letter the audit gave them, and one new limit found *by* this measurement is
named `I` — it was not in the audit.

Reproduce with:

```text
cargo test --release --test performance -- --ignored --nocapture --test-threads=1 the_milestone_4
cargo test --release --test performance -- --ignored --nocapture --test-threads=1 a_bigger_store
```

Both tests are `#[ignore]`d on purpose. They are slow by construction — the thing being measured is a commit whose
cost grows with the state — and the default suite must stay fast and non-flaky. As measured here they take 192.91 s
(the baseline) and 214.32 s (the probe); the probe was rewritten once mid-step, and its first form cost 2 099.11 s
for the same claims, which is itself one of the measurements in §8's `J`. Neither test asserts a single
duration. What they assert is state: a store that was populated, closed and reopened has to come back with the
digest it held, and a transaction the log refuses has to leave the log alone. A measurement of a broken engine is
not a baseline.

## 1 Machine and build profile

| | |
|---|---|
| machine | AMD Ryzen 5 5500U, 6 physical cores / 12 logical, 2.10 GHz base |
| memory | 15.35 GiB installed |
| storage | Solidigm P41PL NVMe 512 GiB, the volume the test directory lives on |
| operating system | Windows 11 Home Single Language, 10.0.26200 |
| toolchain | rustc 1.100.1 (20ddd0171 2026-11-25), cargo 1.100.1, `x86_64-pc-windows-msvc` |
| profile | `[profile.release]`: `opt-level` 3 default, `lto = "fat"`, `codegen-units = 1`, `panic = "unwind"` |
| dependencies | `serde 1.0.219`, `serde_json 1.0.140` — no bench harness was added |
| printouts | the program's own `platform` row reads OS, arch, pointer width and `available_parallelism` at run time |

The store directories live under the system temporary directory on the NVMe volume. `cargo test --release` was
already built, so no compilation landed inside a timed section.

## 2 Workload

`examples/shop.uar`, the repository's own example definition, driven through [`Host`] — the same boundary a
compiled operation writes through. One `product` unit, **six stored cells per row** (`sku`, `name`, `price`,
`stock`, `reserved`, `listed`), so one row is one `Create` record plus six `Set` records: seven records per row.

Representative sizes are **1 000, 10 000 and 100 000 rows**, as decided for this step. 1 000 000 rows is a limit
probe, reported in §7, and is not a performance requirement.

Iteration counts, chosen to keep the whole baseline near three minutes while still producing a spread worth
reading. A size of 100 000 does the least work per case precisely because its work is the most expensive:

| workload | 1 000 rows | 10 000 rows | 100 000 rows |
|---|---|---|---|
| population batch (rows per commit) | 1 000 (1 commit) | 5 000 (2 commits) | 5 000 (20 commits) |
| single-cell update commits | 200 | 100 | 30 |
| write-set rounds per width | 3 | 2 | 1 |
| write-set widths | 1, 10, 100, 1 000 | same | same |
| journal appends per width (§5) | 300 | 300 | 300 |

Everything a timed section could accidentally include was hoisted out of it before the run: the definition is
compiled once, the schema is built once, and the symbols for the unit and the six fields are resolved once by
[`Baseline::new`], so no name lookup happens inside a measurement. Timed sections are one call each — one commit,
one clone, one digest, one index rebuild, one clash scan, one append, one open — and each is reported as
`min / p50 / p95 / max / mean` in microseconds, because the interesting fact about a commit that occasionally takes
four times longer is that it happened at all.

## 3 Initial population, separate from ordinary transaction cost

Population is seeding a shelf: `Create` plus six writes per row, committed in batches. It is reported apart from the
per-transaction numbers because they are different shapes of work — a migration-shaped expense paid once against a
cost an application pays on every click.

| rows | commits | records | total wall | µs per row | last batch |
|---|---|---|---|---|---|
| 1 000 | 1 | 7 000 | 44.21 ms | 44.2 | 33.06 ms |
| 10 000 | 2 | 70 000 | 1 984.89 ms | 198.5 | 882.98 ms |
| 100 000 | 20 | 700 000 | 84 947.56 ms | 849.5 | 3 911.07 ms |

Ten times the rows costs 4.5 times the *per-row* cost, and the last batch of the 100 000-row population costs 118
times what the only batch of the 1 000-row population cost. Seeding is therefore quadratic in the store's own size,
not linear in the rows being added: the cost belongs to how big the state has become, not to how much was written.

## 4 Ordinary transactions

### 4.1 Single-object update commit latency

One cell written, one commit. The smallest transaction an application makes.

| rows in state | n | min | p50 | p95 | max | mean |
|---|---|---|---|---|---|---|
| 1 000 | 200 | 2.94 ms | 10.90 ms | 14.28 ms | 42.77 ms | 11.18 ms |
| 10 000 | 100 | 56.29 ms | 113.01 ms | 142.85 ms | 190.40 ms | 114.77 ms |
| 100 000 | 30 | 476.59 ms | 1 120.13 ms | 1 242.81 ms | 1 279.50 ms | 1 109.05 ms |

Divide the p50 by the number of rows the store holds and the quotient is flat: **10.9, 11.3 and 11.2 µs per row of
state**. A one-cell commit is therefore `≈ 2.9 ms + 11.2 µs × rows`, and the linear term is the whole story above
about 3 000 rows. **A single click that changes one price on a 100 000-row store costs 1.12 seconds.** This is
finding `B`, confirmed and quantified.

### 4.2 Small and large write-set commit latency

Widths of 1, 10, 100 and 1 000 writes in one transaction. `x of y` is how many of the attempted writes became
records, and it is a real property of the store rather than noise: a write that leaves a cell holding the value it
already held stages nothing, because there is nothing for the log to remember.

| rows | 1 write | 10 writes | 100 writes | 1 000 writes |
|---|---|---|---|---|
| 1 000 | 1 of 1, 12.55 ms | 9 of 10, 11.75 ms | 92 of 100, 10.18 ms | 1 000 of 1 000, 14.20 ms |
| 10 000 | 1 of 1, 107.15 ms | 9 of 10, 120.75 ms | 89 of 100, 120.92 ms | 900 of 1 000, 145.68 ms |
| 100 000 | 1 of 1, 1 079.09 ms | 9 of 10, 1 186.08 ms | 89 of 100, 1 093.23 ms | 900 of 1 000, 1 130.55 ms |

The write set is nearly free next to the state. At 100 000 rows, a transaction a thousand times bigger than the
smallest one costs 4.8% more. A caller that batches a thousand changes into one transaction instead of a thousand
transactions saves 999 × 1.1 s of *commit* work only because there is one commit — the per-commit cost is
unchanged, and the batching is worth doing for exactly that reason, not because a bigger frame is cheaper per
record.

### 4.3 What a commit is made of

`Store::commit_held` ([`store.rs:900-947`](../../src/memory/store.rs)) performs, in order: admission revalidation,
`verify_staged` ([`store.rs:1119-1139`](../../src/memory/store.rs)) which clones the committed graph, folds the
staged records into the clone and **digests both** the clone and the working graph; a second clone of the working
graph over the committed one; `Keys::note` per record; and a **full `Indexes::build`**. Each of those O(state)
steps was called once, on the state the population left behind, to attribute the cost.

| component (one call) | 1 000 rows | 10 000 rows | 100 000 rows | calls per commit |
|---|---|---|---|---|
| graph clone | 0.83 ms | 11.82 ms | 93.46 ms | 2 |
| graph digest (encode + fingerprint) | 1.08 ms | 21.90 ms | 215.83 ms | 2 |
| `Indexes::build` | 2.17 ms | 45.65 ms | 425.00 ms | 1 |
| `Store::clash` uniqueness scan | 0.82 ms | 15.03 ms | 163.58 ms | 0 (see note) |
| append + `flush` + `sync_all` (§5) | ~1.55 ms | ~1.50 ms | ~1.90 ms | 1 |
| **predicted commit** | **8.6 ms** | **115 ms** | **1 044 ms** | |
| measured p50 (§4.1) | 10.9 ms | 113 ms | 1 120 ms | |

The prediction is the composition above, arithmetic, with no fitted parameter, and it lands within 21% at 1 000
rows, 2% at 10 000 and 7% at 100 000. A commit's cost is these passes; nothing else is close.

Note on `clash`: uniqueness enforcement lives in the **transaction** layer
([`tx.rs:505`](../../src/transaction/tx.rs)), not in `Store::commit_held`, so a store-level commit — which is what
the tables above measured — does not pay it. The full `Transaction::commit` path costs the table's figure **plus one
clash scan**: about 15% more at 100 000 rows.

Two consequences worth stating plainly. `Indexes::build` over the whole graph is the single largest term (40% of a
commit at 100 000 rows) even though every record the commit just wrote says exactly which cells moved. And
`verify_staged`'s two digests each encode the entire state to bytes to fingerprint it (43% of the commit), which is
why a one-record transaction costs more than a thousand-record one would suggest.

## 5 Journal append and synchronization

A `Journal` on its own, in a directory of its own, with none of the store's reasoning: frames built **before** the
clock starts, 300 appends each. Every append writes, flushes and `sync_all`s before returning.

| records per frame | bytes per frame | bytes per record | min | p50 | p95 | max |
|---|---|---|---|---|---|---|
| 1 | 54 | 54 | 0.87 ms | 1.55 ms | 2.31 ms | 2.92 ms |
| 10 | 207 | 20 | 0.89 ms | 1.50 ms | 2.16 ms | 2.79 ms |
| 100 | 1 737 | 17 | 0.98 ms | 1.75 ms | 2.32 ms | 2.93 ms |
| 1 000 | 17 037 | 17 | 1.18 ms | 1.90 ms | 2.57 ms | 3.27 ms |

Durability costs **about 1.5 ms and is almost size-independent** — a thousand-fold change in frame size moves the
median by 0.4 ms, which is encoding, not I/O. A frame's fixed overhead is about 37 bytes, and a bare `Create` record
encodes to 17 bytes.

This is the most decision-relevant number in the report. At 100 000 rows the append is **0.17% of a commit**. Group
commit, buffered writes, or any other scheme for making the file cheaper cannot recover more than 1.5 ms of an
1 120 ms transaction, so this baseline does not propose them. The target for any future optimization is the state
reconstruction, not the disk.

## 6 Store reopening, recovery, and journal and snapshot sizes

| rows | reopen shared, no checkpoint | reopen exclusive | encoded state | checkpoint |
|---|---|---|---|---|
| 1 000 | 24.71 ms (212 frames, 10 404 records) | 28.43 ms | 218.7 KiB | 8.06 ms, 218.8 KiB |
| 10 000 | 444.71 ms (109 frames, 72 097 records) | 386.24 ms | 2 196.2 KiB | **refused** (2 248 942 byte field) |
| 100 000 | 24 278.59 ms (53 frames, 701 028 records) | 23 823.30 ms | 22 147.4 KiB | **refused** (22 678 942 byte field) |

| rows | journal after the workload | bytes per object | journal ÷ encoded state |
|---|---|---|---|
| 1 000 | 355.4 KiB | 363 | 1.62 |
| 10 000 | 2 398.8 KiB | 245 | 1.09 |
| 100 000 | 23 454.0 KiB | 240 | 1.06 |

Three things fall out of this.

**Replay is superlinear.** Per record replayed: 2.4 µs at 1 000 rows, 6.2 µs at 10 000, 34.6 µs at 100 000. Folding
a `Create` calls `Graph::exists`, which scans the unit's member list
([`graph.rs:555-559`](../../src/memory/graph.rs), called from [`graph.rs:211-232`](../../src/memory/graph.rs)), so
replaying *n* instances is quadratic in *n*. Recovery of a 100 000-row store takes 24 seconds, and it is a *shared*
read-only open: `uar status` pays it too.

**A checkpoint bought nothing at 1 000 rows** — 24.41 ms with one versus 24.71 ms without, replaying zero frames
versus 212. A store's open has a fixed cost of about 24 ms (header, log scan, `Keys::build` over the whole history,
`Indexes::build`, audit) that dwarfs folding 212 small frames at this size. The checkpoint file itself is 218.8 KiB
for a 218.7 KiB state, so the trade is nearly neutral in bytes; it pays only on stores whose log holds far more
records than cells do.

**Above about 4 600 rows a checkpoint cannot be written at all**, which is §7. Together with the numbers above that
is the compounding problem this step exists to expose: recovery is quadratic, the only remedy for it is a snapshot,
and the snapshot is unavailable to precisely the stores that need it. This is not a slowness; it is a wall.

## 7 Limits, and the answer for 1 000 000 rows

Found by walking into them, not by reading the constants. Raw output, one run of
`a_bigger_store_meets_the_encoding_limits` passed in 214.32 s. Every line but the last two reproduced from an
earlier, slower form of the same probe: the frame ceiling refused at the same record count with a byte-identical
log, and the checkpoint ceiling stopped at the same batch:

```text
== uar milestone 4 limit probe ==
  bytes per record       33 for a create plus six writes, 17 for a bare create, so one frame holds about 246723 creates
  frame ceiling          308403 creates in one transaction, 5242851 bytes claimed, gave RecordTooLarge UAR045
  refusal cost           the log holds 248.1 KiB after 2 commits, exactly the 248.1 KiB it held before, so the refused frame wrote nothing
  checkpoint ceiling     last checkpoint at 4500 rows, whose state encoded to 1011442 bytes against a field limit of 1048576
  first refusal          4750 rows, 1067692 encoded bytes: RecordTooLarge UAR045 : …snapshot: a field runs to 1067692, and this format carries at most 1048576
  section ceiling        1048577 cells on one instance, built in 569.52 ms, encoded to 33792.1 KiB, decoded as nothing, because the reader refuses above MAX_ITEMS
  state walk             150000 rows in 155 s, 900000 cells, journal 35234.4 KiB, first batch 622.98 ms and last 4332.71 ms
```

| ceiling | where it binds | measured |
|---|---|---|
| **one transaction** | `MAX_FRAME` = 4 MiB per journal frame | 246 723 bare creates, or about 127 100 create-plus-six-writes rows. 308 403 creates (5 242 851 bytes claimed) was refused `RecordTooLarge` / `UAR045`, and the log was byte-for-byte unchanged. Promise kept, cost of the refusal is the frame build alone |
| **one checkpoint** | `MAX_BLOB` = 1 MiB, because a snapshot writes the encoded graph as one field ([`snapshot.rs:285-298`](../../src/memory/snapshot.rs) → [`codec.rs:135-142`](../../src/memory/codec.rs)) | **4 500 rows** (1 011 442 bytes) is the largest shop-shaped store that checkpoints; 4 750 rows (1 067 692 bytes) is refused |
| **one encoded section** | `MAX_ITEMS` = 1 048 576, enforced by the **reader** ([`graph.rs:520-522`](../../src/memory/graph.rs)) and not by the writer | 1 048 577 cells written onto one instance encode to 33 792.1 KiB without complaint and **decode as nothing**. A state past this bound is writable, digestible, commitable and un-restorable |
| **the machine** | memory and time, not the format | the walk is capped at 150 000 rows by design. Uncapped, it committed **225 000 rows** (1 350 000 cells, journal 52 959.6 KiB) in 1 929 s: past ~200 000 rows a single 5 000-row batch took ~310 s of wall time against ~70 s of CPU, with about 2 GiB of the 15.35 GiB free. Nothing refused it; the machine simply stopped keeping up |

**Does 1 000 000 rows succeed? No — and it fails for reasons that have nothing to do with speed.** At the measured
rates a 1 000 000-row shop store would hold 6 000 000 cells (5.7× past the reader's section bound, so it could
never be restored from an image), an encoded state of roughly 224 MB and a journal of roughly 240 MB. Populating it
in 5 000-row batches, extrapolated from the measured per-batch growth, is on the order of an hour of wall time in
the commit path alone, before recovery — which, at the 150 000-row replay rate, would be minutes per open, with no
checkpoint available because the checkpoint ceiling is 4 500 rows. 1 000 000 rows is not a workload this substrate
can be asked to operate; §8 says what would have to change for it to even be a question.

## 8 What this changes about the audit

| finding | what the measurement says |
|---|---|
| `B` — commit is O(state) | **Confirmed and attributed.** 11.2 µs per row of state per commit, dominated by two full graph encodes (43%) and one full index rebuild (40%); the disk is 0.17%. The fix is incremental, not I/O |
| `G` — journal is never truncated | **Confirmed, and worse than "slow".** The log is 1.06-1.62× the state it describes, and `open` folds all of it. Since a checkpoint is unavailable above 4 500 rows, the O(log) open is currently *unavoidable* rather than merely untidy |
| `E` — declaration violations journalled, refused at next open | Not exercised here: the workload writes only legal values. Unchanged by this step |
| **`I`, new: the snapshot format carries the state as one `MAX_BLOB` field** | Not in the audit, because the audit reasoned about sizes from `MAX_FRAME` and `MAX_ITEMS`. A store of about 4 600 shop rows is the largest that can be checkpointed at all, which makes `KEEP_CHECKPOINTS`, the checkpoint trade, and fast recovery inapplicable to any store above a few thousand rows. **This is a format question, so it needs its own decision — Step 4's brief says to stop and explain rather than change a persistence format without demonstrated need, and this is the demonstration.** It is deliberately not fixed here |
| **`J`, new: identity lookups are linear scans** | `Graph::exists` scans a unit's member list, and it sits on three paths: `Store::write` (twice per write, one of them a `debug_assert`), `Graph::fold`'s `Create` arm during replay, and every read that resolves an instance. Measured effect: 41 µs per cell write at 100 000 members, 34.6 µs per record replayed, and 986 s versus 569.52 ms to build the same 1 048 577-cell section a million-instance way and a one-instance way. Cheapest change in this report per unit of benefit, and it is a *memory* change, not a format change |

## 9 Measurement limitations

Stated so that nobody quotes a figure harder than the method supports.

1. **One machine, one run, no isolation.** A laptop CPU with boost, SMT and an interactive desktop. Other
   applications were running; free physical memory was about 2 GiB during the longest section, which is why §7's
   wall-clock/CPU gap is reported as a machine limit rather than an engine property. Windows Defender's real-time
   scanning applies to every journal and snapshot write and is not controlled.
2. **No memory-footprint measurement.** `std` reports nothing, and adding a crate for one number was ruled out by
   the two-dependency limit. Peak RSS during the 100 000-row case and the walk was not recorded, so §7's memory
   statements are inferences from working-set observations, not measurements.
3. **Timings are printed, never asserted, and this file's own rule still holds**: everything *pinned* about these
   tests is a count or a digest. No test in the repository fails because a machine got slower, and a re-run on other
   hardware is expected to produce different numbers from the same code.
4. **Store-level commits, not the full transaction path.** `§4` measures `Store::commit_as`, which is what
   `Transaction::commit` calls after its log probe and uniqueness decision. The complete path additionally pays one
   `clash` scan (§4.3) and, for keyed requests, a ledger record. So these figures are a floor for a real
   application call, not the whole of one.
5. **`sync_all` on one NVMe on one volume** with the journal, snapshots and the temp directory on it. The 1.5 ms
   append is a property of this storage stack, and on a different one §5's fixed cost will differ; its *shape*
   (size-independent) will not.
6. **Write sets overlap.** A 1 000-write set touches 1 000 cells of one property on rows picked by striding, so some
   writes are no-ops and stage nothing (reported as `x of y`). It measures a burst of edits to one screen of rows,
   not a spread of unrelated ones.
7. **A workload of one unit, six properties, no relations and no edge attributes.** The relation and edge-attribute
   sections of the encoding are therefore near-empty, and §7's section-bound arithmetic is specific to how many
   cells a row has. A definition with more stored properties hits both the checkpoint ceiling and the section bound
   at proportionally *fewer* rows.
8. **The population batch size is a choice, not a property of the engine** (5 000 rows). A larger batch changes the
   population total and not the per-commit curve.
9. **Two of these figures come from a superseded form of the probe.** The 986 s attributed to `J` in §8 was measured
   while building a million instances, before the section probe was rewritten to put a million fields on one
   instance; both figures are reported side by side, because the gap between them *is* the finding. The 225 000-row
   uncapped walk (§7 "the machine") comes from the first, uncapped run of the walk, which was stopped by hand rather
   than by a refusal, so it is quoted as a machine observation and not as an engine limit.

## 10 Method notes for the next step

Nothing here was changed, and nothing here should be quoted as a target. Step 2 (`Fix A`, identity replay
validation) is a correctness change whose approved rule is: reject `Create` when `obj.seq <= counter(unit)` and the
identity is not currently live, keep the existing sequence-zero and already-live refusals, and permit legitimate
forward jumps. On this baseline `Fix A` costs one comparison per record inside `fold`, which already scans the
member list, so it should be free — if it is not, this report is the evidence that something else was touched.

The optimization this data supports, and which is *not* authorized by Step 1, is `J` first (identity lookup), then
`B` (incremental digest and index), then the `I` format decision. Neither `A` nor `E` nor `H` changes a measured
number, which is the point of taking the baseline first.

[`Host`]: ../../src/execution
[`Baseline::new`]: ../../tests/performance.rs
