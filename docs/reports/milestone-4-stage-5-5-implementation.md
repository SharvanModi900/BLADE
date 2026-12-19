# Milestone 4 — Stage 5.5 implementation: verified post-graph reuse

Stage 5.5 of [the Finding B investigation](milestone-4-finding-b-performance-investigation.md), the first approved
production optimization to come out of it. This document records what changed, why it is safe, what was measured, and
what was deliberately *not* done. It closes one bottleneck; it does not close finding `B`.

The single change: during transaction publication, reuse the post-graph that `verify_staged` already folded and
verified, instead of cloning the whole working state a second time. **One full-state graph clone per commit is gone.**
Nothing else about the commit's cost changes — it is still `O(state)`.

## 1 — Original architecture and the bottleneck it left

`Store` keeps two authoritative graphs, `committed` (what the log has acknowledged) and `working`
(`committed` plus the staged write set), and `verify_staged` proves `working == fold(committed, staged)` by
*building that fold on a copy* and comparing digests. Before this step the commit path therefore made **two**
`O(state)` `Graph::clone` calls:

| clone | where | why it existed |
|---|---|---|
| #1 | `verify_staged` — `let mut replayed = self.committed.clone();` | the scratch the fold is proved against |
| #2 | `commit_held` — `self.committed = self.working.clone();` | publication of the acknowledged state |

Clone #1 is inherent to the verification algorithm and is preserved. Clone #2 was redundant: the graph it copied
(`working`) is *digest-equal* to the graph clone #1 produced (`replayed`) — that equality is precisely the check that
just passed — so publishing a fresh copy of `working` reproduced a graph the commit was already holding. This is §3.A
of the investigation, which recommended removing exactly this copy first, ahead of the larger index work (Stage 5.1).

## 2 — Exact source changed

Only one production file, three lines of behaviour:

| file | change |
|---|---|
| [`src/memory/store.rs`](../../src/memory/store.rs) | `verify_staged` returns the graph it verified (`Result<Graph, Error>`, `Ok(replayed)`); `commit_held` captures it (`let verified = …`) and publishes it (`self.committed = verified;`) in place of `self.committed = self.working.clone();` |

Plus tests:

| file | change |
|---|---|
| [`src/memory/store.rs`](../../src/memory/store.rs) `mod tests` | five new unit tests exercising the reuse and both failure paths |
| [`tests/commit_reuse.rs`](../../tests/commit_reuse.rs) | **new** integration binary with a test-only counting allocator proving the clone is gone, plus a public-API reopen check |

`Transaction::commit`, `tx.rs`, the journal, the snapshot, the codec/digest, the index and the graph were **not**
touched. The investigation report (§1.3) matched the tree exactly — `verify_staged` at `store.rs:1136`, clone #1 at
1137, the two digests at 1143, clone #2 at 951 — so there was no discrepancy to stop on.

Source fingerprints at the time of the measurements:

```text
src/memory/store.rs   SHA256 FB9B1404633B5598C642BD4BD30E4DAF995E38346F747844370224AE495848CE
tests/commit_reuse.rs SHA256 33514CC3A5EAADCA7C3633FACD94B29B83668A0D66E7F85739D29A7CA4194B01
```

## 3 — Commit flow, before and after

The order around the journal boundary is unchanged; only the publication line's source moves.

```text
Store::commit_held(admission, expects)
  is_of(slot)                  refuse if the held slot is another directory   — unchanged
  verify_staged()
     replayed = committed.clone()   ── clone #1 (O(state))                    — unchanged
     replayed.fold_all(staged)                                                  — unchanged
     replayed.digest() == working.digest()  else DigestMismatch                — unchanged (algorithm intact)
  staged empty?  → return, take no version                                    — unchanged (verified dropped)
  writable()
  journal.commit_as(expects, staged)   APPEND + flush + sync; `?` on failure  — unchanged
  version = journal.version(); header.version = journal.reached()             — unchanged
- committed = working.clone()          ── clone #2 (O(state))  [REMOVED]
+ committed = verified                 ── move the already-verified graph
  keys.note(record) for each staged record                                    — unchanged
  staged.clear()                                                             — unchanged
  indexes = Indexes::build(&committed, version)  (O(state) rebuild)           — unchanged  [Stage 5.1 territory]
```

Before: two full-state clones (#1 inside verification, #2 for publication). After: **one** — the verification
copy, which is also the published copy.

## 4 — Ownership and lifecycle

- `verify_staged(&self)` borrows the store, builds an owned `replayed` graph, and now **returns it** on the
  digest-equality success path (`Ok(replayed)`). It borrows `&self` only, so the returned graph is a fresh owned
  value the caller can move; the borrow ends at the call.
- `commit_held` holds `&mut self` for the whole body (it already did). Capturing the returned graph in a local
  `verified` introduces no second borrow — `verify_staged`'s `&self` borrow is over the moment it returns. The
  later `self.journal.commit_as(&mut self)`, the `self.committed = verified` assignment (which moves `verified`
  into a field), and `Indexes::build(&self.committed, …)` are each disjoint in borrowck terms and were checked by
  the compiler.
- `working` is now **not cloned** at publication. It is left exactly as the write path built it. Because the
  published `verified` is digest-equal to `working` (the check that passed), the two-graph invariant
  `committed == fold(committed_old, staged)` still holds after commit: `committed` becomes the verified fold, and
  `working` already equalled it. `abort` (`working = committed.clone()`) and the read-your-writes path are
  unaffected.
- The empty-write-set path drops `verified` (it was `committed.clone()` folded with nothing) exactly as the old
  code dropped the scratch copy it built for the same check — no new cost, no leak, no visible state.

No `unsafe` was introduced anywhere; this is a move in place of a clone.

## 5 — Safety and atomicity analysis

All the invariants the brief required are preserved, because none of them were touched:

| invariant | status |
|---|---|
| journal format, snapshot format, store format/version | unchanged — no writer, header or `STORE_FORMAT` edit |
| digest algorithm and values | unchanged — same `FNV-1a` over the same canonical encoding; digests only *compare*, they never feed publication |
| append-only journal semantics, write ordering | unchanged — `journal.commit_as` is byte-for-byte the same call |
| transaction conflict semantics | unchanged — the conflict logic lives in `tx.rs` and `isolation`, not touched |
| recovery / reopen behaviour | unchanged — the published graph is digest-identical, so the log a reopen replays to the same state is the same log |
| public API behaviour | unchanged — `commit`/`commit_as`/`commit_held` signatures and returns identical |
| error semantics | unchanged — every `Kind` and message identical; `verify_staged` still produces `DigestMismatch` |
| atomicity guarantees | strengthened in the strict sense: the *exact graph that passed verification* is what becomes visible |

Journal boundary, the part the brief singled out:

- **Before the append.** `verify_staged` runs first; a failure returns `Err` through `?` at line 930, before
  `writable()`, before `journal.commit_as`, and before any mutation of `committed`/`version`. Nothing is appended,
  the committed half does not move, and the un-verified graph is never installed. (Proved by
  `a_verification_failure_publishes_nothing_and_appends_no_frame`.)
- **During the append.** `let frame_bytes = self.journal.commit_as(…)?;` sits *above* the publication line. An
  append failure propagates through `?` before `self.committed = verified` executes, so a commit that could not
  write cannot publish, and cannot leave memory ahead of the log. (Proved by `a_failed_append_publishes_nothing`.)
- **After the append.** Once the frame is durable, publication is the infallible move `self.committed = verified`
  — no allocation, no fallible step — so there is no new failure mode that could desync memory from a committed
  journal. `Indexes::build` follows; if *that* were to fail it returns `Err` exactly as it did before (it already
  ran after the append), and it is unchanged behaviour, not something Stage 5.5 introduced.

Readers observe a consistent graph/index pair for the same reason as before: `committed` and `indexes` are updated
inside the single held writer slot, and `verified` is the same content `working.clone()` would have produced.

## 6 — Tests added

Five in `src/memory/store.rs`'s `mod tests`, reaching inside only where the existing module already does (the
`store.committed = broken` precedent at line 2911):

| test | proves |
|---|---|
| `a_commit_publishes_the_verified_graph_not_a_second_copy_of_working` | publication equals an independent `fold(committed, staged)` recomputation, `working` and `committed` still agree, and `Indexes` equal a fresh rebuild of the published graph, and `verify()` passes |
| `a_verification_failure_publishes_nothing_and_appends_no_frame` | a `DigestMismatch` commit leaves `committed`, `version` and the log byte-count untouched and keeps the write set for retry (§5 *before the append*) |
| `a_failed_append_publishes_nothing` | a failed append (journal removed) leaves `committed` and `version` unmoved and the write set retained (§5 *during the append*) |
| `the_reused_graph_reopens_as_the_same_state_including_a_key_record` | a transaction carrying a no-op `Record::Executed` publishes and replays identically after reopen, key included |
| `a_commit_of_nothing_after_reuse_still_takes_no_version` | the empty-write-set short-circuit is intact — the returned graph is dropped, no version, no frame |

Two in `tests/commit_reuse.rs` (integration, public API only):

| test | proves |
|---|---|
| `a_commit_allocates_like_one_graph_clone_rather_than_two` | **the clone-elimination proof.** A test-only thread-gated counting allocator (nothing in `src` is instrumented) reconstructs the *pre-5.5* commit cost — two `state().clone()`s + two digests + an index build — and asserts the real commit allocates strictly less, by roughly one full-state clone's worth. Reverting the fix makes this test fail (observed: 8079 vs a 8061 reference), so it is a genuine discriminator rather than a vacuous one. |
| `a_reused_publication_reopens_identically_through_the_public_api` | through the public surface on a real directory, the graph published without the second clone still reopens byte-for-byte identical |

No existing test was weakened, changed or deleted. The `commit_reuse` allocator deliberately avoids the naive
"commit < 2 × clone" bracket: the report (§3) already showed two digests + an index build each allocate on the
order of a clone, so the reference is reconstructed from the same passes to isolate the *one* clone that changed.

## 7 — Verification gates

All four pass on the modified tree:

```powershell
cargo fmt --check                                        # exit 0
cargo clippy --all-targets -- -D warnings                # exit 0
$env:RUSTDOCFLAGS="-D warnings"; cargo doc --no-deps --document-private-items   # exit 0
cargo test --no-fail-fast                                # exit 0
```

`cargo test`: **831 passed, 0 failed, 2 ignored** — up from the pre-step 824 by exactly the 7 tests added here
(5 store unit + 2 integration); the 2 ignored are the pre-existing `#[ignore]`d scale benchmarks. No unrelated
failure was observed and no check was relaxed to reach green.

## 8 — Benchmark methodology

Harness: the existing Finding B baseline, `tests/performance.rs::the_milestone_4_memory_baseline`, unchanged.

```text
cargo test --release --test performance -- --ignored --nocapture --test-threads=1 the_milestone_4
```

Because a change of this kind is invisible to isolated component probes (the `clone`/`digest`/`index`/`clash`
probes call those functions directly and their code did not change), the signal is the **end-to-end commit** timing
(`update n records`, a one-cell update committed through `commit_as` → `commit_held`). To control for the machine-load
drift the investigation had to flag (§2.2), both figures were measured **in this session, back to back**: the tree as
fixed, then the tree with `clone #2` temporarily restored, then reverted. Both runs completed under comparable load
(whole-harness wall time 160.5 s "after" vs 171.1 s "before"). Environment: Windows x86_64, 12 logical CPUs,
`lto = "fat"`, `codegen-units = 1`, `--test-threads=1`, state sizes 1 000 / 10 000 / 100 000 rows, one-cell write
set.

## 9 — Before / after measurements

One-cell update commit, microseconds (the commit `clone #2` lived in):

| rows | before p50 | after p50 | p50 ratio | before min | after min | min ratio |
|---:|---:|---:|---:|---:|---:|---:|
| 1 000 | 10 256 | 7 719 | **0.75** | 4 362 | 3 003 | **0.69** |
| 10 000 | 101 138 | 75 134 | **0.74** | 48 096 | 38 735 | **0.81** |
| 100 000 | 1 026 911 | 862 333 | **0.84** | 599 768 | 450 563 | **0.75** |

The isolated `clone` probe (unchanged code, so run-to-run noise — quoted to size the state, not as a difference):
~0.3–0.7 ms at 1 000, ~6.8–8.7 ms at 10 000, ~60–66 ms at 100 000 rows. The p50 saving at each size is on the order
of one full-state clone (25–26 % at 1 K and 10 K; 16 % at 100 K), and the min saving 19–31 %. At 100 K the observed
p50 saving (≈165 ms) exceeds a single isolated clone (≈60–66 ms); the honest reading is that a *second* full copy
inside a commit costs more than its isolated clone time suggests — it doubles the working set touched during
publication and the allocator pressure that goes with it — so removing it returns more than the standalone probe.
This is a latency improvement on one pass of the commit, **not** a claim about the whole path (§10).

The write-set ladder still reproduces (a 1 000-cell commit is within noise of a 1-cell commit): the cost is the
state reasoned over, not what changed — the property finding `B` rests on, untouched by this step.

## 10 — Remaining limitations

This removes **one** of the four full-state passes the investigation counted. A commit is still `O(state)` because
of, in order of remaining cost at 100 K rows from this run:

- the **index rebuild** (`component indexes` ~386–422 ms) — Stage **5.1**, incremental indexing, *not implemented*;
- the **two digests** (~176–194 ms) — reducible only by an incremental/cached digest, which changes digest *values*
  and is therefore a `STORE_FORMAT` decision (Stage **5.4**), *not implemented*;
- the transaction-layer **`clash`** uniqueness scan (~152–160 ms) — *not touched*;
- the surviving **verification clone** (~60–66 ms) — inherent to the preserved verification algorithm.

Do not read "one clone removed" as "the transaction path is optimized." Finding `B` is not closed; only its §3.A
publication copy is. `Graph::exists`'s linear member scan (finding `J`) also still rides on the fold inside
`verify_staged` and is unchanged.

## 11 — Explicit confirmations

- **Stage 5.1 (incremental index) was NOT implemented.** `Indexes::build` is still a full `O(state)` rebuild at
  `commit_held`; no incremental maintenance, no new index structure.
- Stages **5.2** (write-set overlay), **5.3** (copy-on-write graph) and **5.4** (incremental/cached digest) were
  NOT implemented. No new dependency, no new serialization, no persistent index, no overlay, no CoW.
- The verification algorithm is unchanged: `verify_staged` still folds `staged` onto a copy of `committed` and still
  requires the digest match before anything is written or published. No safety check was skipped, weakened or
  replaced.
- No journal, snapshot, store-format, version or digest change; no `STORE_FORMAT` bump.
- Work stopped here. Further stages (5.1 and beyond) need their own explicit architectural approval.
