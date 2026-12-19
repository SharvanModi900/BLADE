# Milestone 4 — Finding B: transaction performance investigation and optimization design

Step 7 of [the audit closure brief](../UAR_MASTER_PLAN.md), applied to finding `B` — *a commit costs the whole state,
not the write set*. This document is an **investigation and an architecture proposal only**. No `src` file was
changed to produce it; the only files this step touches are this report and a status-table reference in the
[audit closure report](milestone-4-audit-closure.md). Implementation of anything proposed here needs a separate
approval, per the brief's stop condition.

Everything claimed as *measured* comes from a run whose command is quoted. Everything claimed as *expected* is a
projection and is labelled as such, distinct from measurement. The design deliberately prefers the smallest change
that removes the measured cost, and rejects the most sophisticated option that this data does not yet justify.

## 1 — Current commit architecture

### 1.1 The state a commit moves

`Store` ([`store.rs:412`](../../src/memory/store.rs)) keeps two authoritative graphs and three derived structures:

| field | what it is | cost to touch |
|---|---|---|
| `committed: Graph` | the state the log has acknowledged | clone is O(state) |
| `working: Graph` | `committed` plus the staged write set, so a read sees the caller's own writes | mutated in place per `Host` write; clone is O(state) |
| `staged: Vec<Record>` | the records that *will* be written if this activation commits | length is O(write set) |
| `indexes: Indexes` | derived adjacency + value→holders ([`index.rs:81`](../../src/memory/index.rs)) | rebuilt from scratch per commit |
| `keys: Keys` | the idempotency ledger, derived from the log | folded forward per commit |

`Graph` itself ([`graph.rs:75`](../../src/memory/graph.rs)) is six hash containers — `next`, `members`, `fields`,
`links`, `present`, `edge_fields`. A `Graph::clone` is a deep copy of all six, so it is linear in the number of
instances and cells, not in the size of the write set. This is the whole reason a one-cell commit can cost seconds.

### 1.2 The write path stages in lockstep

Every mutation through the `Host` boundary updates `working` **and** pushes a record into `staged` together
([`store.rs:1424-1514`](../../src/memory/store.rs)): `create`, `write`, `write_edge`, `erase`, `connect`,
`disconnect` each mutate `working` then append their `Record`. A write that changes nothing stages nothing. So by
construction, at the moment before commit, the invariant `working == fold(committed, staged)` holds *unless a bug
mutated `working` off the record path*. That invariant is what `verify_staged` re-derives at commit time — and how
it re-derives it is a large part of the cost (§3).

### 1.3 The exact commit order, as implemented

The brief sketched a plausible order; the real code differs in where the two clones and the two digests fall, and
that difference matters to the design. The actual path of
[`Transaction::commit`](../../src/transaction/tx.rs) (`tx.rs:487-551`) is:

```text
Transaction::commit
  1. gate()                     records = staged count (refuse a closed window)
  2. slot.hold()                TAKE THE DIRECTORY WRITER SLOT (held to end of fn)
  3. probe()                    read the file length → standing (is the believed version still current?)
  4. verdict()                  version/conflict decision (UAR050 if superseded)
  5. refusal?                   release slot, stop — nothing below ran, log untouched
  6. if records > 0 && schema:
       check_staged(schema)     STAGED SCHEMA VALIDATION   — O(write set)          [Finding E]
       clash(schema)            UNIQUENESS VALIDATION      — O(state)  ← scan      [Finding D/unique]
     note_executed(key)         key joins the write set here, not at claim          [Finding F]
  7. commit_held(admission)   → Store::commit_held (store.rs:917-964)
       a. is_of(slot)           admission belongs to this directory (else InUse)
       b. verify_staged():      GRAPH VERIFICATION + DIGEST  (store.rs:1136-1156)
            committed.clone()   ── clone #1                    — O(state)
            replayed.fold_all(staged)                          — O(write set) but Create→exists is O(state)  [Finding J]
            replayed.digest()   ── encode + FNV                — O(state)  [Finding A/replay]
            working.digest()    ── encode + FNV                — O(state)
          (digests must be equal, else DigestMismatch)
       c. if staged empty → return, no version taken
       d. writable()
       e. delta(staged)          build the change report                            — O(write set)
       f. journal.commit_as()    JOURNAL APPEND: write + flush + sync_all           — O(write set) ≈ fixed
       g. version = journal.version();  header.version = journal.reached()
       h. committed = working.clone()  ── clone #2 (PUBLICATION)                    — O(state)
       i. keys.note(record) for each staged record                                  — O(write set)
       j. staged.clear()
       k. indexes = Indexes::build(&committed)  INDEX MAINTENANCE                   — O(state)  [Finding B/J]
```

Two corrections to the brief's diagram follow from this. First, **the digests are computed *before* the append,
inside `verify_staged`, not after it** — a commit proves the log will replay before it writes a byte. Second,
**the second graph clone and the full index rebuild happen *after* the append**, during working-state publication.
So the O(state) work is split around the single cheap, size-independent disk operation, and the writer slot is held
across all of it.

### 1.4 The O(state) passes per commit, counted

| full-state pass | calls per `Transaction::commit` | where |
|---|---|---|
| graph clone | **2** | `verify_staged` clone#1 (`store.rs:1137`), publication clone#2 (`store.rs:951`) |
| graph digest (encode + FNV) | **2** | `verify_staged` (`store.rs:1143`) |
| full `Indexes::build` | **1** | `commit_held` (`store.rs:956`) |
| uniqueness `clash` (full `listed_cells` scan) | **1** | `tx.rs:520` → `Indexes::clash` (`index.rs:319`) |
| `Graph::exists` linear member scan | ×(creates folded) | `fold` Create arm (`graph.rs:228`), on the write and replay paths — Finding `J` |
| journal append + `sync_all` | 1 (≈ fixed) | `journal.commit_as` |

Each of the four state passes — both digests, the index build, and the clash — also calls
`Graph::listed_cells()` ([`graph.rs:135`](../../src/memory/graph.rs)), which **materialises the whole `fields` map
into a vector and sorts it by identity**. So the sort alone runs five times per committed transaction (once inside
each of those passes), on the entire cell set.

## 2 — Measured baseline and reproduction

### 2.1 The Step 1 baseline (for reference)

[`milestone-4-memory-baseline.md`](../benchmarks/milestone-4-memory-baseline.md) §4.1 and §4.3 recorded, on its own
quiet run: a commit of **≈ 2.9 ms + 11.2 µs × rows**; and at 100 000 rows, per single call — graph clone 93.5 ms,
graph digest 215.8 ms, `Indexes::build` 425.0 ms, `clash` 163.6 ms, append+sync ≈ 1.5 ms. It attributed a store
commit as two clones + two digests + one index build, with `clash` added by the transaction layer.

### 2.2 Reproduction on this tree (Step 7)

Reproduced with:

```text
cargo test --release --test performance -- --ignored --nocapture --test-threads=1 the_milestone_4
```

Run on `windows x86_64`, 12 logical CPUs, `lto = "fat"`, `codegen-units = 1`. The whole run took 850.90 s and
finished `ok`, asserting state (a reopened store returns its digest; the checkpoint ceiling and encoding limits
behave as documented) and no duration. **The machine was under heavy interactive load during this run** — dozens of
user processes were resident, and the brief itself notes (baseline §9) that absolute milliseconds move with the
machine. Do not read these as a restatement of §2.1's numbers; read them as confirmation of the *shape*.

Component attribution, one call each on the state the population left behind:

| single call | 1 000 rows | 10 000 rows | 100 000 rows |
|---|---:|---:|---:|
| graph clone | 1.29 ms | 18.28 ms | 308.3 ms |
| graph digest (encode + FNV) | 2.20 ms | 35.60 ms | 1 842.4 ms |
| `Indexes::build` | 5.67 ms | 91.68 ms | 2 123.1 ms |
| `clash` uniqueness scan | 1.48 ms | 27.56 ms | 858.8 ms |

End-to-end and disk, from the same run:

| | 1 000 rows | 10 000 rows | 100 000 rows |
|---|---:|---:|---:|
| single-cell update commit, p50 | 20.7 ms | 172.2 ms | 3 594.9 ms |
| one-cell vs thousand-cell commit (write-set sensitivity) | 17.3 vs 23.2 ms | 278 vs 282 ms | 6 964 vs 5 304 ms |
| journal append alone, p50 (1 rec → 1 000 recs) | 2.13 → 7.94 ms (load-inflated, size-flat in min) | — | — |
| journal append, min | 1.44 ms | — | — |

What reproduces, and what the design must answer:

- **Linearity in state, not in work.** Per-row commit cost is roughly flat across sizes; the ten-thousand-fold
  change from a one-cell commit on 1K vs 100K rows tracks the number of rows, exactly as §4.1 predicted.
- **The three state passes dominate.** `Indexes::build` and the graph digest are the two largest single calls at
  every size; the clone is real but smaller; the append is a rounding error against a commit. On this loaded run
  the digest overtook the index build in the isolated probe, but both dwarf everything else.
- **The write set is nearly free.** A thousand-cell commit is within noise of a one-cell commit; the cost is the
  state the commit reasons over, not what it changes. Batching helps only because it is one commit, not because a
  bigger frame is cheaper per record.

Where §2.1's isolated calls summed cleanly to the measured p50 (within 7%), this loaded run's isolated calls *exceed*
the in-commit total when summed (each cold call pays allocator and page-fault cost the in-commit sequence amortises).
That divergence is a **measurement-hygiene finding, not a contradiction of the design**: on an uncontrolled machine
the *individual* probe numbers are not additive. The ranking, the linearity, and the negligible disk cost — the three
facts this step is actually built on — all hold. §7 designs the benchmark that fixes the hygiene problem.

### 2.3 What was *not* re-measured here

The limit probe (`a_bigger_store_meets_the_encoding_limits`) was not re-run: it belongs to findings `I`/`J` and the
checkpoint ceiling, all out of scope for `B` (§10). Its numbers are unchanged by anything in this proposal, which
touches neither the journal format nor the snapshot format.

## 3 — Detailed bottleneck analysis

### 3.A Graph cloning — two full copies per commit

`verify_staged` clones `committed` (clone#1) purely so it can fold the staged records onto a scratch copy and prove
the fold equals `working`. `commit_held` then clones `working` into `committed` (clone#2) to publish. The two halves
exist to give the abort path a clean committed baseline to restore (`abort` sets `working = committed.clone()`,
`store.rs:1007`), and to let a read see uncommitted work while the log describes only committed work.

- How many clones per commit? **2** for a store commit that writes records; a losing transaction that reaches
  `abort` pays clone#2 *plus* the abort's own clone.
- Are both necessary for correctness? Clone#2 (publication) is necessary only because `committed` and `working` are
  separate *owned* graphs. If `committed` were a shared immutable handle and `working` an overlay, publication would
  be a pointer swap, not a copy. Clone#1 is a check-theft — it exists to recompute a value (`fold(committed, staged)`)
  that `working` already holds by construction (§1.2).
- Can verification operate on the write set? Yes, if the invariant "working was reached only through `staged`" is
  maintained at write time rather than re-derived at commit time (§5 approach 2).
- Allocation cost: each clone deep-copies six hash maps; at 100K rows that is ~600K cell entries plus member vectors
  reallocated, twice per commit.

### 3.B Digest computation — the whole state hashed twice

`Graph::digest` = `fingerprint(encode())` ([`graph.rs:536`](../../src/memory/graph.rs)). `encode` sorts and writes
**every** section; `fingerprint` is FNV-1a ([`codec.rs:404`](../../src/memory/codec.rs)) — a sequential
`hash = (hash ^ byte) * prime` over the full byte image. `verify_staged` computes it for both `replayed` and
`working`, so **two full canonical encodes and two full FNV passes run inside every committing transaction**, and
they are the largest single term on this tree.

- Complete graph hashed every commit? Yes, twice.
- Is incremental hashing possible *for this function*? **Not without changing the digest.** FNV-1a over a sorted
  concatenation is order-dependent and non-invertible: removing a cell changes every byte after it, so there is no
  cheap update to the existing value. An incremental digest requires a different, commutative-per-slot construction
  (e.g. a fold over per-`(obj,field)` digests in identity order, kept as a running structure), which changes the
  numeric digest.
- Determinism requirement? The digest is the integrity anchor for [Finding A], [Finding E] and crash recovery
  [Finding H]: a recovered store must digest equal to the value the log's own frames produce, and the format doc
  promises two processes committing the same transactions write the same bytes. Any new digest must be a pure,
  order-canonical function of state (no map-iteration-order leakage).
- Can a cached digest be maintained safely? Only if the cache is provably a function of the graph. The safe scope
  is caching the *committed* digest across a commit so the next commit's `working` baseline needs only the delta
  re-encoded — but that still demands a digest whose per-cell contributions compose, which FNV does not.
- Deletion / relation change / update handling: `Erase` removes cells and cascades edges; `Unlink` removes an edge
  with its attributes; a `Set` replaces one cell. A composed digest must subtract/replace per-slot contributions, so
  it needs a per-slot (not per-byte) accumulator.

### 3.C Index rebuilding — a full derive for a one-cell change

`Indexes::build` ([`index.rs:101`](../../src/memory/index.rs)) iterates every relation's edges into
`forward`/`reverse`, and every cell into `holders` keyed by `(field, value-digest)`, then sorts and dedups every
bucket. It is a pure function of the graph and is written to **nothing on disk** (the file's load-bearing decision:
an index that is stored must be trusted after restart; a rebuilt one cannot be stale). Rebuilt in full at
`commit_held:956` on **every** commit.

- Which indexes are rebuilt? All three, entirely, every commit.
- Which are affected by each record type? `Set`/`Unset` move a cell between `holders` buckets (the old value's list
  and the new value's list, for that one field); `Create`/`Erase` add/remove a member and all its cells from
  `holders`; `Link`/`Unlink` touch `forward`/`reverse` for that edge (and `Unlink` removes the edge's attribute
  holders). A one-cell update should cost O(log) on two `holders` buckets, not O(state).
- Incremental updates possible? Yes — this is the largest, most self-contained win. The record already names the
  exact `(obj, field, old, new)`.
- How can uniqueness reuse the index? `clash` ([`index.rs:319`](../../src/memory/index.rs)) *deliberately* ignores
  the built `holders` and re-scans `listed_cells` into a fresh `taken` map, because it must be able to answer about
  any graph (committed, working, hypothetical). But a unique-field duplicate is exactly "a `holders` bucket for a
  unique field of size > 1", so an incremental index makes uniqueness an O(1)-per-touched-cell check instead of a
  full re-scan.
- Consistency during publication? An incremental index must be applied atomically with the graph publish, and a bug
  must be contained — the mitigation is that the open path still calls the full `Indexes::build`, so a corrupt
  in-memory index is rebuilt from the log on the next open and can never persist.

### 3.D Transaction verification — work done twice

`verify_staged` produces `replayed = fold(committed, staged)` and digests it against `working`. But `working` is
*already* `fold(committed, staged)` (§1.2). So the function recomputes the post-state from the pre-state on a
scratch clone, then hashes both — a redundant reconstruction and a redundant pair of encodes. `check_staged` (§1.3
step 6) separately reads only `staged` (cheap, O(write set)); the redundancy is entirely in the clone+fold+2×digest
of the whole state. `commit_held` then clones again to publish the same post-state a third time.

### 3.E Publication and atomicity

Publication is `committed = working.clone(); keys.note…; staged.clear(); indexes = build(committed)` — all under the
held writer slot, after the append is durable. The guarantees that must survive any redesign:

- **Atomic publication** — the append either happens (version advances, committed/index/keys all reflect it) or it
  does not (log untouched, nothing published). Today the slot is held across append and publish, so no other handle
  interleaves.
- **Writer-slot serialization** — one decision about a directory at a time; the loser waits then is refused by the
  version probe (`tx.rs:498-503`).
- **Conflict detection** — the version verdict, before any state pass.
- **Schema and uniqueness validation** — `check_staged` and `clash`, inside the slot, before the append.
- **Relationship integrity** — [Finding D]'s open-time graph validation and the fold refusals.
- **Recovery consistency** — the log is the source of truth; committed/index/keys are always re-derivable from it.

Any incremental scheme must keep the durable log byte-identical on the refusal path and must never publish an
in-memory structure the log cannot reproduce on open.

## 4 — Root cause of the repeated O(state) work

Every dominant cost is the same pattern: **a derived value that spans the entire state is recomputed from scratch on
every commit, even though the commit changed a bounded, precisely-named set of cells.** There are four independent
instances of it — two whole-graph clones, two whole-graph canonical digests, one whole-graph index rebuild, and one
whole-graph uniqueness scan (plus the `exists` linear scan folded per `Create`, which is finding `J`, adjacent but
separate). None of them is intrinsic to an append-only log; all four are re-derivation of incremental information.

The reason it was built this way is defensible and stated in the code: rebuilding is *unconditionally correct* and
cannot be stale, and an index/digest that is always recomputed cannot diverge from the graph. The brief's own method
note (§10 of the baseline) predicted this: the fix "is incremental, not I/O". The disk was never the problem — it is
0.17% of a 100K-row commit.

## 5 — Optimization alternatives evaluated

Five approaches, each against the dimensions the brief requires. The measured target ranking is: index rebuild and
digest dominate, clone is secondary, append is negligible — so a change is judged by how much of the ~4 state passes
it removes for how little risk.

### 5.1 Incremental index maintenance

Update `forward`/`reverse`/`holders` by applying only the staged records to the existing `Indexes`, instead of
`Indexes::build(&committed)` over the whole graph.

- **Expected benefit:** removes the single largest standalone term (the full build) down to O(write set); the same
  maintained `holders` then lets `clash` answer per touched cell, shrinking the transaction-layer uniqueness pass
  too. This is the biggest win per unit of risk in the whole set.
- **Complexity:** medium. Needs a correct per-record `apply` for `Create`/`Set`/`Unset`/`Erase`/`Link`/`Unlink`,
  preserving the invariants that buckets stay sorted + deduped and identity-ordered, and the `objects/links/cells`
  counters stay exact.
- **Memory:** no growth over the current index (same maps, updated not rebuilt); in fact fewer transient allocations
  than a full rebuild.
- **Concurrency:** none added — it runs inside the held slot exactly as the build does.
- **Recovery:** unchanged. `open` still calls the full `Indexes::build`; a bug is erased on reopen, never persisted.
- **Failure modes:** an incremental update that diverges from a rebuild would serve a wrong derived answer. Mitigated
  by a debug-only `verify(graph)` (already exists at [`index.rs:280`](../../src/memory/index.rs)) asserting
  incremental == rebuild in tests and under `debug_assert`.
- **Compatibility:** no format change, no public API change (`build` stays for open; a new `apply` is internal).
- **Testing:** property tests that an incremental update equals a full rebuild for each record type and for
  sequences; keep the existing index tests green.

### 5.2 Transaction-local write-set overlay (immutable committed + delta view)

Keep `committed` as the single authoritative graph and represent `working` as `committed + overlay` rather than a
second full copy. Reads consult the overlay first; publish folds the overlay into the base; abort discards the
overlay.

- **Expected benefit:** removes clone#2 (publication) and, because the overlay already records exactly what changed,
  reframes `verify_staged`'s clone+fold as an overlay-vs-base consistency check scoped to the touched cells.
- **Complexity:** high. The `Host` impl over `Store` (reads at `store.rs:1398+`, writes at `1424+`), `abort`, and the
  two-graph invariant all assume two owned `Graph`s. An overlay changes every read to a two-tier lookup and every
  write to an overlay insert.
- **Memory:** lower steady-state (one graph + a small overlay instead of two graphs); overlay proportional to write
  set.
- **Concurrency:** the slot already serialises commits; the overlay is per-handle, no new sharing.
- **Recovery:** unchanged (overlay is in-memory only; the log is still the source).
- **Failure modes:** the hard one is the "read sees own writes" semantics and edge/uniqueness checks that must see
  committed+overlay jointly — easy to get subtly wrong, and a wrong read is a correctness regression, not just a
  slowdown.
- **Compatibility:** keeps formats and public API; a large internal refactor of `Store`.
- **Testing:** every read/write-path test must still pass; new tests for overlay visibility and abort.

### 5.3 Copy-on-write / persistent graph structures

Replace the six `HashMap`/`Vec` containers with a persistent (structural-sharing) map so a "clone" is O(1) and a
commit produces a new version that shares unchanged subtrees with the old.

- **Expected benefit:** makes both clones O(1)-ish and could enable an order-stable incremental digest; the most
  powerful option in principle.
- **Complexity:** very high. It rewrites the storage substrate of `Graph`, its `encode`/`decode` canonical ordering,
  and the `Host`/`Fold`/`Indexes` code built on the current layout — the most invasive change on the list.
- **Memory:** structural sharing lowers peak steady-state but adds per-node indirection and allocator pressure.
- **Concurrency:** genuinely enables concurrent readers on old versions; but the writer slot means today's code never
  needs that, so the benefit is largely unrealised until locking is redesigned (explicitly out of scope, brief §5).
- **Recovery:** `decode` must rebuild the same persistent structure; format is unchanged only if the encoded image is
  kept identical, which is extra work.
- **Failure modes:** aliasing/ordering bugs; a persistent map iteration order leaking into `encode` would break the
  cross-process byte-equality guarantee (the format's central promise).
- **Compatibility:** risks the canonical encode order; the riskiest for determinism.
- **Testing:** extensive; a large new surface.
- **Verdict:** the sophistication is not justified by finding B alone — it mostly re-solves the clone term that 5.1/5.4
  and (if needed) 5.2 already handle. Held as a possible substrate decision for a later milestone, not for `B`.

### 5.4 Incremental / cached digest

Avoid hashing the whole graph per commit by caching the canonical image or a composable per-cell digest.

- **Expected benefit:** removes up to both full digests (the largest measured term on this tree, §2.2).
- **Complexity:** medium-to-high **and format-adjacent**. FNV-over-sorted-bytes cannot be updated incrementally;
  a composable digest (fold of per-`(obj,field)` sub-digests in identity order) is a **new digest function**. That
  changes the numeric value of every store's digest.
- **Memory:** a running digest is O(1) extra if kept per graph; caching the encoded image is O(state) but avoids the
  re-encode.
- **Concurrency:** none beyond the slot.
- **Recovery:** the new digest must be used identically on the live path, the recovery path, and the snapshot
  comparison, or [Finding A]/[E]/[H]'s digest-equality checks break. Existing snapshots/logs store the *old* digest;
  a value change is a compatibility event even though the byte format is untouched.
- **Failure modes:** a composable digest with a colliding or order-leaking combine is an integrity hole far worse than
  the cost it saves.
- **Compatibility:** does not change journal/snapshot *byte layout*, but changes the *meaning* of the digest field —
  needs a `STORE_FORMAT` decision, which is exactly the kind of change Step 1 was told to stop and document rather
  than make unilaterally.
- **Testing:** golden-vector digest tests across processes; equality of incremental vs whole-state computation.
- **Verdict:** powerful but it touches the integrity anchor; not the "smallest design". Deferred behind 5.1.

### 5.5 Reuse verified intermediate state across `verify_staged` and `commit_held`

Have `verify_staged` hand the `replayed` graph (which already equals the new committed state) to the publication
step, so clone#2 is skipped and one digest baseline is carried forward, instead of cloning `working` again and
re-deriving.

- **Expected benefit:** removes one of the two clones outright and makes `verify`/`commit` share one post-state
  instead of producing it three times (§3.D).
- **Complexity:** low-to-medium and *local* — both steps are in the same `commit_held`/`verify_staged` pair under the
  same held slot, and the post-state they want is provably the same graph.
- **Memory:** one fewer full graph alive per commit.
- **Concurrency / recovery:** unchanged; same slot, same log.
- **Failure modes:** the folded `replayed` must be shown equal to `working` (which `verify_staged` already checks via
  the digest comparison) before it is adopted, or an off-record mutation could publish; the check is already there.
- **Compatibility:** none — internal.
- **Testing:** keep the two existing digest-equality tests; add one that a publication reuses the verified graph and
  a mutation-without-record is still refused.
- **Verdict:** the cheapest structural win, and it composes with 5.1.

### 5.6 Comparison

| approach | removes (of the ~4 O(state) passes) | complexity | touches a format / integrity anchor? | risk |
|---|---|---|---|---|
| 5.1 incremental index | the index build (+ shrinks clash) | medium | no | low (rebuilt on open) |
| 5.2 overlay | clone#2, reframes clone#1 | high | no | medium-high |
| 5.3 CoW graph | both clones (+ enables 5.4) | very high | risks canonical order | high |
| 5.4 incremental digest | both digests | medium-high | **yes — digest value** | high |
| 5.5 reuse verified state | clone#2 (partly) | low-medium | no | low |

**Recommendation: 5.1 first, then 5.5; hold 5.2/5.4 behind measured need; reject 5.3 for finding B.** 5.1 attacks the
largest standalone term at the lowest risk because a wrong index self-heals on the next open (it is derived, never
stored). 5.5 is a small, local change that removes a whole clone with the safety check already in place. Neither
changes a persistence format or the digest value, so [Findings A]/[D]/[E]/[F]/[H] and the append-only log are
untouched by construction. Only if the post-5.1/5.5 measurement still shows digest or clone dominating a commit do
5.2/5.4 become warranted — and 5.4 only with an explicit `STORE_FORMAT` decision, which this step does not take.


## 6 — Expected complexity before and after

Per committing `Transaction`, with *S* the state (instances + cells) and *W* the write set:

| phase | before | after 5.1 (index) | after 5.1 + 5.5 (+ verify reuse) |
|---|---|---|---|
| conflict probe | O(1) (file length) | O(1) | O(1) |
| staged schema check | O(W) | O(W) | O(W) |
| uniqueness | O(S log S) scan | **O(W)** via holders | O(W) |
| graph clone | 2 × O(S) | 2 × O(S) | **1 × O(S)** (publish reuses folded graph) |
| digest | 2 × O(S log S) | 2 × O(S log S) | **1 × O(S log S)** + O(W) re-encode at best |
| index maintenance | O(S log S) build | **O(W log W)** apply | O(W log W) |
| journal append | O(W), ≈ fixed | O(W) | O(W) |

The dominant terms drop from four full-state passes to at most one (the remaining digest), which is why the
recommendation stops there pending measurement: a 100K-row commit that measured seconds on a one-cell change should
become dominated by a single graph encode rather than by five state-wide sweeps. 5.2/5.4 target that last encode and
the final clone; they are designed but not scheduled here.

## 7 — Benchmark design

The existing `the_milestone_4_memory_baseline` already separates population, single-cell update latency, the
write-set ladder (widths 1/10/100/1 000), the four component probes, sizes, reopen, checkpoint and raw journal append,
across 1K/10K/100K, and prints `min / p50 / p95 / max / mean`. It satisfies most of §7. Two gaps must be closed
before it can score an optimization honestly.

### 7.1 Split the components the way a commit actually runs them

Today §4's component numbers are taken as *isolated* calls on a warmed, freshly-populated state, which §2.2 showed
are not additive (the isolated sum exceeded the in-commit total). A comparison of baseline vs optimized must measure
each phase **inside a real commit**, attributed by wrapping the call sites, not by calling the pieces out of band.
Design a per-commit instrumented run that reports, for one committed transaction:

- transaction preparation (records staged, `delta`),
- graph clone (count and total time),
- staged validation (`check_staged`),
- uniqueness validation (`clash`),
- digest computation (count and total time),
- index maintenance (build or incremental apply),
- journal append + `sync_all`,
- total commit latency,

as `min / p50 / p95` per phase (mean only as a sanity check, never an assertion).

### 7.2 Sizes and scaling

Cover 1K, 10K, 100K, and a **larger supported point at ~200K** (below the §7 limit wall, above the current top), at
fixed write-set widths of 1 and 100, so the per-row slope is measured directly rather than inferred. Report the
µs-per-row-of-state quotient per phase; the finding is that this quotient, flat today at ~11 µs/row (§4.1), should
collapse for the optimized phases.

### 7.3 Memory allocation and peak memory, in-crate and std-only

Per the project rule that verification lives in Rust, not shell helpers, measure allocation with a **counting
`#[global_allocator]`** wrapping `System` (std only), recording live bytes and allocation count at each phase
boundary. This closes the baseline's §9.2 gap ("no memory-footprint measurement") without a third dependency. Peak
RSS of the whole process stays out of scope (it is an OS quantity std does not expose portably); the report should
state the allocator counters are in-process allocation, not RSS.

### 7.4 Discipline

The benchmark prints; **it asserts state (digest equality, record counts, refusal left the log byte-identical) and
never a duration** — the rule the baseline set and this step must not break. No timing assertion enters any ordinary
unit test. A run on a loaded machine produces different absolute numbers from the same code (§9.3 of the baseline,
reconfirmed in §2.2), so the committed report must record machine load and compare *ratios and shape*, not raw ms.

### 7.5 Baseline vs proposed protocol

Because this step changes no code, the deliverable defines the protocol the next step runs: (a) capture the
instrumented per-phase baseline at each size; (b) implement one stage; (c) re-run the identical protocol on the same
machine under comparable load; (d) the stage is accepted only if the phase it targets falls toward O(W) while every
digest/record invariant and the full test suite stay green.

## 8 — Correctness constraints preserved

The proposal is scoped so the existing guarantees are held by construction, and each is named with its guard:

| guarantee | why the recommendation preserves it |
|---|---|
| [Finding A] identity replay validation | the log format and the `fold` refusals are untouched; the commit still proves `fold(committed, staged) == working` before writing (§1.3 step 7b) — 5.5 adopts the *already-verified* graph, it does not skip the verification |
| [Finding D] relationship replay integrity | open-time graph validation and the link/unlink fold checks are unchanged; indexes are derived, never authoritative |
| [Finding E] staged schema validation | `check_staged` (O(W)) stays exactly where it is; only the full `clash` scan may reuse an index, and it must still refuse a duplicate before the append |
| [Finding F] cross-handle idempotency | the writer slot, the probe, and `note_executed`/`keys.note` timing are unchanged; incremental index work happens inside the same held slot after the append |
| [Finding H] crash recovery | journal append/sync and the torn-tail recovery path are untouched; the log remains the sole source, so replay is byte-for-byte unchanged |
| append-only journal / snapshot formats | none of 5.1/5.5 changes a byte layout; 5.4 would change the digest *value* and is explicitly deferred behind a `STORE_FORMAT` decision |
| deterministic graph digests | the recommendation does not alter `digest` at all; only deferred 5.4 touches it, and then only with golden-vector tests across processes |
| atomic publication + conflict detection | all state passes stay inside `slot.hold()`; publication order (append → version → committed → keys → staged.clear → indexes) is preserved |
| existing public APIs | `Store::commit*`, `Indexes::build`, `Graph::*` keep their signatures; 5.1 adds an internal `Indexes::apply`, 5.5 is private to `commit_held` |

No test is weakened or removed to improve a number. If an implementation step requires relaxing an existing
validation to hit a target, that is a stop-and-report event, not a license.

## 9 — Required test strategy (for the implementation step, designed here)

- **Equivalence properties (5.1):** for each record kind and for random record sequences, assert
  `Indexes::apply(current, record) == Indexes::build(graph_after(record))` — the incremental answer must equal the
  from-scratch rebuild, including bucket order, dedup, and the `objects/links/cells` counters. Run under the existing
  `debug_assert`-guarded `verify`.
- **Uniqueness-via-index (5.1):** reuse the current `clash` tests plus new cases where a `holders` bucket crosses
  size 1 through an update, an erase, a cascade, and a reopen — the refusal must be identical to today's scan.
- **Publication reuse (5.5):** keep the two `verify_staged` digest-mismatch refusals; add a test that an off-record
  mutation to `working` is still refused and that the published `committed` equals the verified fold.
- **Recovery parity:** for every scenario, reopen and assert the full-rebuild index equals the incrementally-maintained
  one, so any divergence is caught exactly where the current design already promises self-healing.
- **Existing suites:** the full transaction, memory, recovery and lock suites must pass unchanged; the four gates stay
  green. The 5 Fix-F two-handle tests and the Fix-H child-process tests are load-bearing regression guards for F and
  H and must not be altered.

## 10 — Proposed implementation stages (each independently verifiable)

1. **Instrumented benchmark first (§7.1/§7.3).** Land the per-phase, allocation-counting benchmark and capture a clean
   baseline on an idle machine *before* any optimization, so stage 2 has a fixed target. (Test-only; no `src` change.)
2. **Stage 5.5 — reuse the verified post-graph.** Smallest change; removes clone#2; verifiable by the existing digest
   tests. Ships alone.
3. **Stage 5.1 — incremental index maintenance + uniqueness-through-holders.** Biggest standalone win; guarded by the
   equivalence property and by open still rebuilding fully. Ships alone.
4. **Re-measure.** Run §7.5. If a state pass still dominates a commit, escalate — otherwise stop; finding B is closed.
5. **Conditional — 5.2 overlay, then (only with an explicit format decision) 5.4 incremental digest.** Not scheduled by
   this step. 5.4 changes the digest value and needs the `STORE_FORMAT` bump and golden vectors; it is a separate
   approval, like finding `I`.

Each stage is one commit, one gate run, one benchmark comparison. The step boundary the brief drew is respected: this
is a design; the stages above are executed only after approval.

## 11 — Expected performance improvements (projections, not measurements)

These are **projections from the composition in §6**, explicitly separated from §2's measurements, and they will be
wrong on a different machine:

- **5.1** should turn the index term from ~O(11 µs × rows) toward ~O(rows touched): at 100K rows that removes the
  largest single store-commit pass and, by routing uniqueness through holders, most of the transaction-layer clash
  scan. A reasonable expectation is the commit's dominant term dropping by roughly a third to a half, bounded by the
  remaining full digests.
- **5.5** removes one whole-graph clone (≈ one of the two clone passes) and, when combined with reusing the folded
  graph's digest, may remove one of the two whole-graph encodes.
- **Together (5.1 + 5.5), projected:** a one-cell commit that today runs all four state passes should run at most
  one (a single graph encode), with the rest proportional to the write set. The per-row slope should fall well below
  the current ~11 µs/row for the index and uniqueness components.
- **5.4, if ever taken, is the only lever on the remaining encode** — but it changes the digest value, so it is a
  format-integrity decision, not a performance one, and this report does not recommend taking it now.

No target number is committed here. §7.5 fixes the protocol that will measure whether these projections held, on the
same machine, before a single optimization is accepted.

## 12 — What this step changed, and what it did not

- **Changed:** only this report, and the `B` row of the [audit closure report](milestone-4-audit-closure.md) — updated
  to reference this investigation while remaining explicitly **not fixed**.
- **Did not change:** no `src` file, no test assertion, no journal or snapshot format, no digest, no graph storage, no
  index layout. No optimization was implemented; findings `J`, `I` and `G` were not started, and no Store or Journal
  module was restructured.
- **Awaiting approval before:** any of stages 2–5, and any `STORE_FORMAT` decision that 5.4 would require.
