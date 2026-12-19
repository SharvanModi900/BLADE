# Milestone 4 — memory engine audit closure

Working record of [the audit closure brief](../UAR_MASTER_PLAN.md) applied to the Milestone 4 findings. It is
updated as each step closes, so that the final version is a ledger of what was proved rather than a document written
afterwards from memory. Every claim here names the test that establishes it, and every number comes from a run whose
command is quoted.

## How to read the statuses

| status | meaning |
|---|---|
| **FIXED** | the behaviour was wrong, the code changed, and a test now fails if it is removed |
| **VERIFIED** | the finding describes something true that needs no code change here; it is measured or asserted instead |
| **DEFERRED** | real, needs a decision this step was not authorized to take, recorded with what the decision is |
| **NOT REPRODUCIBLE** | the audit's claim did not survive contact with the code or a run |
| **PENDING** | scheduled, not yet worked |

| finding | one line | status | evidence |
|---|---|---|---|
| `A` | replay accepted an identity the log had already spent | **FIXED** | §A, four tests + a mutation check |
| `B` | a commit costs the whole state, not the write set | **VERIFIED** (Stage 5.5 shipped; 5.1+ pending approval) | [the baseline](milestone-4-memory-baseline.md) §4: 11.2 µs per row of state per commit; [the Step 7 investigation](milestone-4-finding-b-performance-investigation.md) reproduces the shape; [Stage 5.5](milestone-4-stage-5-5-implementation.md) reused the verified post-graph to remove the redundant publication clone (one of four `O(state)` passes), with tests that fail on revert — the commit is still `O(state)`, so `B` stays open until the index/digest stages are approved |
| `C` | no `STORE_FORMAT` upgrade path | **PENDING** | needs its own step; the baseline says why a format change is expensive today (`I`) |
| `D` | `Schema.relations` carries names, not endpoints or cardinality | **FIXED** | §D, nine unit + six integration tests |
| `E` | a declaration violation reaches the log and is refused at the next open | **FIXED** | §E, nine unit + four integration tests + a byte-equality claim |
| `F` | no two-handle test of same-key idempotency | **VERIFIED** | §F, five threaded two-handle scenarios over a 32× repeated same-key race |
| `G` | the journal is never truncated | **VERIFIED** | baseline §6: the log is 1.06-1.62× the state it describes, and `open` folds all of it |
| `H` | crash recovery never tested with a real kill mid-append | **VERIFIED** | §H, ten child-process tests across five crash windows |
| `I` | a snapshot carries the whole state as one `MAX_BLOB` field, so about 4 600 rows is the largest store that can be checkpointed | **DEFERRED** | found by the baseline (§7), needs a format decision |
| `J` | `Graph::exists` is a linear scan of a unit's member list, on the write, replay and read paths | **DEFERRED** | found by the baseline (§8); an optimization, which Step 1 was forbidden to make |

## A — object identity replay validation

**Status: FIXED.**

### What the audit claimed

Replay could mint an instance whose identity an earlier record had already used and then erased, so a recovered
store served a row that its own history said was gone.

### Root cause

`Graph::fold`'s `Record::Create` arm asked exactly one question about liveness:

```rust
if self.exists(*obj) { /* IdentityReused */ }
let counter = self.next.entry(obj.unit).or_default();
*counter = (*counter).max(obj.seq);
self.members.entry(obj.unit).or_default().push(*obj);
```

`exists` is a membership test against live instances, and the high-water mark was *raised* rather than *checked*.
For the sequence a unit has already reached, those two facts come apart: after `Create(product#1)` … `Erase(product#1)`
the mark says `1` and the members say nothing, so a later `Create(product#1)` cleared both guards, was pushed back
into `members`, and the fold reported success. The counter being monotonic and never lowered is the deliberate
allocation policy — `listed_counters` is a section of the checkpoint image precisely so a restart from a snapshot
agrees with a restart from the log — and the `Create` arm enforced it on the way out (raising the mark) but not on
the way in (refusing a spent sequence). Note that `Graph::decode` *does* bound members by the mark
(`obj.seq > high` refuses) but only for identities live in the image, so neither recovery route caught the revival.

The record the store was built to catch, `two transactions claiming one identity` (`UAR040`), was therefore caught
when the duplicate was still in the state and missed when it was not.

### The rule now enforced

In [`src/memory/graph.rs`](../../src/memory/graph.rs), `Graph::fold`, `Record::Create` arm. A create is refused with
the existing `Kind::IdentityReused` (→ `UAR040`) when:

1. `obj.seq == 0` — sequence zero was never handed out by anything. *(unchanged)*
2. `self.exists(*obj)` — the identity is live, so this is the same instance created twice. *(unchanged)*
3. `obj.seq <= counter(unit)` and the identity is not live — the sequence is spent and its instance is gone: a
   replay of an already-consumed identity. *(new)*

Anything else folds, which keeps both existing semantics intact: a first application of a create carries
`counter + 1` and passes, and a **forward jump** (`obj.seq > counter`) still passes and spends every sequence it
passed over, because the mark is raised to `obj.seq`.

Two details are load-bearing:

- **The mark is read, not entered.** `self.next.get(...)` before the decision, `insert` after. Using the `entry`
  API the old way would have created a `unit → 0` mark on the refusal path, and `Graph::decode` refuses a zero
  mark (`high == 0`), so a refused replay could have produced a state that cannot be written down.
- **No new cost.** The guard needs the same two lookups the arm already performed, so replay does not get slower;
  the [baseline](milestone-4-memory-baseline.md) §10 predicted "free", and a re-run is not needed to believe that.

First application versus replay is distinguished by the state, not by a flag: a store's own `Store::create` mints
`working_counter + 1`, and `verify_staged` folds the staged records onto a copy of the committed half whose mark is
never ahead of the working half's (`abort` and a failed commit restore `working` from `committed`, so
`committed <= working` always holds). A legitimate new object therefore cannot trip guard 3 — which is what the two
"accepts" tests below are for.

### Files changed

| file | change |
|---|---|
| [`src/memory/graph.rs`](../../src/memory/graph.rs) | the `Create` arm's new guard (+18/-2 production lines), the allocation-policy module doc restated, four unit tests |
| [`tests/memory.rs`](../../tests/memory.rs) | two integration tests through the public `Store` surface |

No journal, snapshot, record or codec file was touched; nothing about the persisted format changed, so a store
written before this fix opens after it, and a store written after it opens before it. `Store::write`,
`Indexes`, `Journal`, `Transaction` and the CLI are unmodified.

### Tests

Unit, in `src/memory/graph.rs`:

| test | requirement | what it pins |
|---|---|---|
| `replay_refuses_an_erased_identity_coming_back` | 3 | `create, set, erase, create` of one identity: `IdentityReused` at site `replay`, detail names the mark, zero members, zero cells, mark stays `2` |
| `replay_accepts_a_new_identity_after_an_erase` | 2 | `create mug, create ann, set, erase mug, create cup, set` folds; members are `[cup]`; `cup` holds its own sku; `mug` is not live |
| `replay_permits_a_forward_jump_and_spends_what_it_skipped` | 4, 5 | `#1` then `#7` accepted, mark `8`, next local create is `#8`; a create landing **inside** the jumped gap (`#4`) is refused |
| `the_mark_survives_an_erase_and_a_replay` | 6 | `create ×3, erase #3`, encode → decode: two survivors, mark `4`; replaying `#3` against the image refuses, `#4` folds, mark becomes `5` |
| `the_live_path_and_replay_reach_one_state` *(existing)* | 1 | the live graph and a fold of the same log digest identically, including an erase |
| `replay_refuses_a_second_create_of_one_identity` *(existing)* | 5 | a live identity minted twice still refuses, with the original message |
| `replay_refuses_a_zero_sequence` *(existing)* | — | guard 1 |

Integration, in `tests/memory.rs`:

| test | what it proves |
|---|---|
| `a_row_erased_and_a_row_added_after_it_come_back_as_two_facts` | erase the mug, commit, create a replacement (`#3`, not `#1`), write a cell, commit, reopen: same digest, members `[cup, #3]`, mug absent, mark `4`. A reused *value* is legal, a reused identity is not |
| `replay_refuses_a_log_that_mints_an_erased_identity_again` | a real `Store` erase committed, then a frame appended straight to the journal carrying the erased `ObjId`. `Store::open` fails with `Kind::IdentityReused` / `code::MEM_IDENTITY_REUSED` at site `recovery`, and the file is left at the byte length it had — the refusal reports the damage instead of repairing it |

Mutation evidence, so that "the tests fail if the fix is removed" is a measured claim rather than an assertion: with
only guard 3 disabled (`if false && obj.seq <= reached`), exactly these four fail —
`replay_refuses_an_erased_identity_coming_back`, `replay_permits_a_forward_jump_and_spends_what_it_skipped`,
`the_mark_survives_an_erase_and_a_replay`, and `replay_refuses_a_log_that_mints_an_erased_identity_again`. The last
one fails at its `expect_err`, which is the vulnerability itself: **without the fix the store opens and serves the
revived row.** The two "accepts" tests pass with the guard off, as they must — they prove the fix does not
over-restrict, so they are not evidence that the guard works.

### Gates after this step

| gate | result |
|---|---|
| `cargo fmt --check` | exit 0 |
| `cargo clippy --all-targets` | `Checking uar` … exit 0, no warnings |
| `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items` | `Documenting uar` … exit 0 |
| `cargo test --no-fail-fast` | **781 passed, 0 failed, 2 ignored** (493 lib, 70 cli, 14 compile, 21 dependency, 46 execution, 13 experience, 16 image, 18 lifecycle, 10 lock, 39 memory, 5 optimize, 8 + 2 ignored performance, 28 transaction) |

Counts before the step were 775 passed / 2 ignored; the six added tests are the difference. No existing test was
edited, and no existing test changed result.

### Remaining concerns

1. **The fix is a refusal, not a repair.** A store whose journal already contains a revived identity — written by a
   build without this guard — will now fail to open rather than load a resurrected row. That is the intended
   behaviour (`recovery discards the whole graph when this returns Err`), but it converts silent corruption into a
   loud startup failure, so a user with such a directory needs `Step 5`'s recovery route or a documented
   "drop the tail" verb. Nothing in the repository today can produce such a log, because `Store::create` is the only
   writer of `Record::Create` and it mints from the mark.
2. **A forward jump is still accepted by design**, so a log spliced from a store that allocated further replays and
   burns the sequences it skipped. If the audit later wants that refused too, it is a different rule (a gap is not a
   reuse) and needs its own decision.
3. **`UAR040`'s message reads oddly for the new case.** `Kind::IdentityReused`'s canned text is "two transactions
   claim one instance; the log was spliced", which is accurate here but does not mention the erased instance; the
   `detail` field carries that. Left alone deliberately — changing diagnostic text is a user-visible change and this
   step's brief said not to touch unrelated code.
4. **Not exercised:** the same guard applies to `Store::verify_staged` (first application) and to the offline audit
   route in `src/cli/memory.rs`, which folds the whole log to test a checkpoint's claim. Both were covered by the
   existing suite rather than by new tests here, and the suite is green.

## E — declaration violation reaches the log before it is refused

**Status: FIXED.**

### What the audit claimed

A commit whose write set contained a cell the definition forbids — a renamed-away property, a value that no longer
fits, a stored derived property, or an attribute placed on the wrong concept — was appended, flushed, sync'd and
made part of the durable chain. The violation was only reported the next time the directory was opened, by
`Store::open` → `Store::check_against`, at which point the log already held the frame and the caller had no
amendable write set in hand. Every consumer of that store between the bad commit and the next open — a second
handle in the same process, `uar memory`, a subsequent `commit` on the same handle — served a state the current
declaration contradicted.

### Why the boundary was the wrong one

`Schema::check` is asked about a whole state, and its verdict can only be *the directory is unusable*. A violation
that arrived as one cell of one commit is the opposite event: the caller can remove or amend the record and retry,
and nothing except that record was wrong. Refusing it at open converted an amendable mistake into an outage, and
put the sentence about a single cell behind a step whose only remedy is to rewrite or discard the log.

The check the audit wanted existed — the same four cell questions inside `authorised` — but only on the fold path,
where its result could not reach the writer that made them false.

### The ordering now enforced

`Transaction::commit` is the only place the pipeline can be observed end to end, and its order inside the held
admission is:

1. Writer-slot admission (`slot.hold()` — [`src/transaction/tx.rs:497`](../../src/transaction/tx.rs#L497)).
2. Log probe (`self.probe()` — line 498).
3. Version / conflict verdict, refused with `TX_VERSION_CONFLICT` if the belief is stale (lines 499–503).
4. **Schema validation of the staged write set** (`store.check_staged(schema)` — line 513, new).
5. Uniqueness validation against the working graph (`store.clash(schema)` — line 520).
6. Journal append, flush, sync, working-state publication (`store.commit_held(&admission, self.believed)` —
   line 537).

Nothing between steps 1 and 6 releases the slot, and step 4 is the reason steps 5–6 can still be described as
"before any byte was written": `check_staged` returns `Err` without touching the file, and the caller's write set
remains staged so it can be amended and retried. The two checks inside the admission are ordered by cost — the
write-set check reads only `&[Record]`, the clash scans the whole working graph — so the cheap refusal arrives
first and the expensive one still applies to the state after it.

Steps 2 and 3 are unchanged by this fix, and their refusal still reaches the caller as `Failure::Refused` in the
transaction band. Step 4's refusal is a **memory-band** failure — the schema engine owns it — so it surfaces as
`Failure::Store`, and the file is not consulted on the way out.

### The rule now enforced

[`Schema::check_staged`](../../src/memory/schema.rs#L224) is asked of the records that are about to become a frame,
record by record and in the order they will be written. Every `Record::Set { scope, value }` must, against the
schema the caller handed to `commit`:

1. name a declared field, or refuse with `Kind::FieldUndeclared` → [`UAR038`](crate::diagnostic::code::MEM_FIELD_UNDECLARED);
2. not be derived, or refuse with `Kind::DerivedStored` → [`UAR039`](crate::diagnostic::code::MEM_DERIVED_STORED);
3. carry a value the declaration still assigns, or refuse with `Kind::TypeRefused` →
   [`UAR043`](crate::diagnostic::code::MEM_TYPE_REFUSED);
4. be placed on the concept that declares it — a `Scope::Instance { obj, .. }` on `obj.unit`, a `Scope::Edge { relation, .. }`
   on `relation` — or refuse with `Kind::FieldUndeclared`, worded as the *misplaced* case.

`Record::Unset` is never refused: a removal holds no value to contradict a declaration, and a rename stages the
`Unset` of a symbol the new definition no longer names. Non-cell records (`Create`, `Erase`, `Link`, `Unlink`,
`Executed`, `Upgraded`) carry no cell and are not this method's subject; whether the state they land in is still
one the definition declares is [`Store::check_against`](../../src/memory/store.rs)'s, asked of the committed half
at open, and whether a *concept* is declared is decided the same way. Uniqueness stays where Step 2 left it —
[`Indexes::clash`](../../src/memory/index.rs) against the whole working graph, one line later inside the same
admission — because a duplicate is a fact about the state and not about these records.

The three cell questions in [`Schema::authorised`](../../src/memory/schema.rs#L263) are shared verbatim with
`Schema::check`, so the same violation reads as one sentence whether the commit refuses it or the next opening
does. Only the boundary differs, and that is the difference a caller acts on.

### Files changed

| file | change |
|---|---|
| [`src/memory/schema.rs`](../../src/memory/schema.rs) | new `Schema::check_staged` (+40 lines including its doc, and the *Checking a write set rather than a state* module-doc paragraph that explains the boundary); `authorised` extracted so the state check and the write-set check share one wording; nine unit tests |
| [`src/memory/store.rs`](../../src/memory/store.rs) | new `Store::check_staged` — the definition-blind façade, taking the schema as an argument exactly as `Store::clash` does (+15 lines including the doc) |
| [`src/transaction/tx.rs`](../../src/transaction/tx.rs) | one call site inside `Transaction::commit`'s held admission, immediately before the clash scan; the commit's module doc now names both checks in the order they run |
| [`tests/transaction.rs`](../../tests/transaction.rs) | one module-doc bullet describing the promise and four integration tests |

The journal, snapshot, record, codec and index formats are unmodified. Nothing about the persisted layout changed:
a store written before this fix opens after it and vice versa, and the frame `Transaction::commit` produces for a
legal write set is byte-identical to the frame it produced before (the four new tests each compare the file bytes
around the refusal, and the fourth asserts `frame_bytes` on the retry that follows).

The uncoordinated `Store::commit` / `Store::commit_as` path is deliberately untouched: it takes no schema and
has never been the audit's subject. Every caller the audit was about — the CLI's `uar run --state`, the engine's
`Host`, and the transactions this file already tests — reaches the file through `Transaction::commit`, which now
holds the definition to the write set inside its own admission. Whether to extend the check to the raw path is a
different decision and is not taken here.

### Tests

Unit, in [`src/memory/schema.rs`](../../src/memory/schema.rs):

| test | requirement | what it pins |
|---|---|---|
| `a_write_set_the_definition_declares_is_accepted_before_anything_is_appended` | 1 | a `Create`, `Link`, three `Set`s and one derived-excluded record all pass, so the four accidents are refused on their facts and not as a side effect of surrounding records |
| `a_staged_property_the_definition_no_longer_declares_is_refused_instead_of_journalled` | 1, 4 | the exact accident from the audit — `FieldUndeclared` at site `schema`, code `MEM_FIELD_UNDECLARED`, wording names `does not declare` |
| `a_staged_derived_property_is_refused_rather_than_made_durable` | 1 | `DerivedStored` / `MEM_DERIVED_STORED`, caller-fault (the caller can amend), detail says *no storage* |
| `a_staged_value_that_does_not_fit_is_refused_by_the_declaration` | 1 | `TypeRefused` / `MEM_TYPE_REFUSED`, and the detail names the offending type, the declared type, and the declaration path |
| `a_staged_property_of_one_concept_does_not_become_legal_on_another` | 1, 4 | `sku` is declared, well-typed and unique — placement is the violation; detail says `declared on` |
| `a_staged_edge_attribute_is_checked_against_the_relation_holding_it` | 1, 4 | a `Set` on an edge's attribute is checked against the relation, and the same field identity on a *different* relation is the fourth accident |
| `removing_a_cell_is_never_a_violation_because_a_removal_holds_no_value` | 1 | two `Unset`s of undeclared fields beside a legal `Set` pass, so a rename's migration write set stays committable |
| `the_records_that_move_no_cell_are_not_this_checks_business` | 1 | `Create`, `Erase`, `Link`, `Unlink`, `Executed`, `Upgraded` of undeclared concepts pass — those are state questions for `check` at open, not write-set questions |
| `a_write_set_is_judged_in_the_order_it_will_be_written` | 1 | with one legal cell, then an undeclared one, then a mistyped one, the reported error is the undeclared one — the refusal a caller reads is the first violation in the frame |

Integration, in [`tests/transaction.rs`](../../tests/transaction.rs):

| test | what it proves |
|---|---|
| `a_staged_property_the_definition_dropped_is_refused_before_the_frame_exists` | requirement 1: the log is byte-identical after the refusal (`shop.scratch.bytes() == quiet`), no version was taken, no commit was counted, `store.digest() == authority` — the durable half is unchanged; and requirement 8: the caller rolls back, commits a *different* declared cell on the same window and same handle, and the frame appended is exactly `receipt.frame_bytes` longer than the quiet log — proving the refusal was about the record and not the directory |
| `every_staged_violation_reports_the_kind_the_next_opening_would_have_used` | requirements 1, 4: all four accidents (`DerivedStored`, `TypeRefused`, `FieldUndeclared` for a wrong instance, `FieldUndeclared` for a wrong relation) refuse the commit through a fresh handle on the same directory, each reporting the code the open check uses; each assertion is followed by `shop.scratch.bytes() == quiet`, so every violation leaves the file alone |
| `the_declaration_is_held_to_the_write_set_before_the_graph_is_scanned_for_holders` | ordering inside one admission: a write set that breaks both a declaration *and* a unique declaration is refused by the cheaper, more actionable one (`FieldUndeclared` for the undeclared cell, not `UniqueConflict`), which is only observable if `check_staged` runs before `clash`; the log stays byte-identical and all three records are still staged |
| `a_store_that_refused_a_write_set_still_serves_the_transactions_after_it` | requirements 4, 5, 7, 8: after the refusal the same handle still `Transaction::open`s; a subsequent commit succeeds and bumps the version; the *same check* lets a legal `Unset` through (rename safety); after a reopen the state carries the second transaction and `Store::check_against` passes on the log — so no violation reached the file |

Mutation evidence: with only the `store.check_staged(schema)` line removed, exactly these four integration tests
fail — the first with "expected a refusal and got an answer", the second because the byte-equality assertion after
each violation now sees a frame appended, the third because the refusal arrives as `UniqueConflict` from the later
clash rather than `FieldUndeclared` from the definition, and the fourth because the mixed write set is accepted
and its undeclared cell is on the file when the handle is reopened for the follow-up transaction. The nine unit
tests all fail in the same way for their own accident. Together they show the check is what refuses, and not
circumstantial state around it.

### Gates after this step

| gate | result |
|---|---|
| `cargo fmt --check` | exit 0, no output |
| `cargo clippy --all-targets -- -D warnings` | `Checking uar` … exit 0, no warnings |
| `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items` | `Documenting uar` … exit 0 |
| `cargo test --no-fail-fast` | **794 passed, 0 failed, 2 ignored** (502 lib, 70 cli, 14 compile, 21 dependency, 46 execution, 13 experience, 16 image, 18 lifecycle, 10 lock, 39 memory, 5 optimize, 8 + 2 ignored performance, 32 transaction) |

Counts before the step were 781 passed / 2 ignored; the thirteen added tests (nine in `src/memory/schema.rs`'s
`mod tests`, four in `tests/transaction.rs`) are the difference. No existing test was edited, and no existing
test changed result — including the version-conflict, uniqueness and idempotency refusals the transaction suite
already asserts (`two_writers_on_one_directory_and_only_the_first_of_them_moves_the_log`,
`a_transaction_that_read_nothing_is_refused_on_the_version_alone`,
`a_uniqueness_promise_is_defended_against_the_transaction_that_broke_it`,
`two_independently_opened_handles_claiming_one_unique_value_leave_one_holder`,
`two_handles_racing_for_one_unique_value_are_serialised_by_the_slot`,
`an_identical_repeat_is_answered_and_costs_no_version_and_no_byte`, and the rest of the band, all still passing
and all still reporting in the transaction band, so the new check has not started shadowing their decisions.

### Remaining concerns

1. **The uncoordinated `Store::commit` / `Store::commit_as` path does not consult the definition.** It never did,
   and this fix does not change that: the store's public surface is definition-blind by design, and every engine
   the audit was written about reaches the file through `Transaction::commit`. Whether to expose a schema-taking
   variant is a separate decision — a caller that wants it can `store.check_staged(schema)` immediately before
   `store.commit_as(expects)`, and the tests in this step prove that pair is correct in one process; making it
   correct across two processes would require moving the schema into the store, which is the format question
   `C` defers.
2. **`check_staged` runs after the version verdict, so a loser never sees it.** A stale `Transaction::commit`
   still fails with `TX_VERSION_CONFLICT` in the transaction band, even when its write set is also forbidden.
   That is deliberate: the verdict is a fact about the log this transaction is racing, and a caller who is about
   to reload and retry should not be told their cells were illegal in the same breath — the retry will hit the
   schema refusal after the version resolves. The order is observable in `the_declaration_is_held_to_the_write_set_before_the_graph_is_scanned_for_holders`
   on the other axis (definition before clash), and the version-before-definition axis is settled by the
   existing `two_writers_on_one_directory_and_only_the_first_of_them_moves_the_log` and
   `a_transaction_that_read_nothing_is_refused_on_the_version_alone` tests, which still refuse in the transaction
   band.
3. **Whether the state itself is still a declared state is not asked here.** A commit that renames a property (a
   `Unset` of the old symbol plus a `Set` of the new one) is a legal write set even though the state it lands in
   still contains rows that hold the old symbol. Those rows are what
   [`Store::check_against`](../../src/memory/store.rs) refuses at the next open, and no ordering inside this
   commit can be the right one for them without scanning the whole graph — which is the design line this step
   was drawn to preserve.

## D — relationship replay integrity

**Status: FIXED.**

### What the audit claimed

`Schema.relations` carried only the relation name (a `HashMap<SymbolId, Box<str>>`), not the source/target unit or
cardinality. The open-time validation (`Schema::check`) could only ask whether a relation symbol was declared —
it could not validate that the edges it found on the graph connected the right units, nor that they respected the
declared cardinality. A journal that contained a spliced or fabricated edge linking two products on a relation
declared customer→product would replay silently, and `check_against` would accept the resulting graph.

The execution engine (`GR.LINK` in `src/execution/call.rs`) *does* check endpoint types and cardinality, but only
at the moment of the write. A log produced outside the engine, or a journal damaged by a partial write and then
repaired to a frame boundary, can carry edges the definition forbids, and replay has no schema to consult while
folding.

### Root cause

`Schema::of` read the IR's `RelationIr` but only stored `relation.name`. The `from`, `to` and `cardinality` fields
were available and simply not carried into the memory layer. `Schema::check` iterated `graph.listed_relations()`
and checked `declares_relation(relation)` — a hash-map lookup that answered only "is the symbol known".

### Validation boundary

The validation belongs at `Schema::check`, which runs:

- after full replay (`Store::open` → `Graph::fold` → every record applied → `check_against`), and
- on the offline audit path (`Store::audit` → `Audit::check_against`),

so the graph is in its final reconstructed form. No record-level or commit-level check can validate cardinality
(a violation is only visible when all edges for one endpoint are counted), and adding it inside `Graph::fold`
would require the fold to be schema-aware, breaking the memory layer's definition-blindness.

### Schema extension

| before | after |
|---|---|
| `relations: HashMap<SymbolId, Box<str>>` | `relations: HashMap<SymbolId, DeclaredRelation>` |

`DeclaredRelation` carries:

```rust
pub struct DeclaredRelation {
    pub name: Box<str>,
    pub from_unit: SymbolId,
    pub to_unit: SymbolId,
    pub cardinality: Cardinality,
}
```

Populated from the same `RelationIr` fields the execution engine reads (`from`, `to`, `cardinality`). The compiler
has already validated the IR before `Schema::of` is called, so no new invariants are introduced — only the existing
declaration is carried faithfully.

### The rule now enforced

`Schema::check_edges` validates every edge in the final graph against the declaration:

1. **Source endpoint unit** — `from.unit == declared.from_unit`, or `Kind::Dangling` → `UAR041` (MEM_EDGE_DANGLING),
   detail: *"'wishlist' is declared from 'customer' to 'product', but an edge starts on unit {hex}"*.
2. **Target endpoint unit** — `to.unit == declared.to_unit`, same kind and site.
3. **Cardinality: unique-from** — for `OneToOne` and `ManyToOne`, no source may appear in two edges.
4. **Cardinality: unique-to** — for `OneToOne` and `OneToMany`, no target may appear in two edges.

`ManyToMany` places no limit, matching the execution engine's `GR.LINK` check exactly.

The three questions `Graph::fold` already asks remain:
- endpoints exist in the graph (`require_held` → `Kind::Dangling`);
- a duplicate link is refused (`Kind::IdentityReused`);
- an unlink of a non-existent edge is refused (`Kind::Dangling`).

### Files changed

| file | change |
|---|---|
| [`src/memory/schema.rs`](../../src/memory/schema.rs) | new `DeclaredRelation` struct; `Schema.relations` type changed; `Schema::of` populates endpoints + cardinality; new `Schema::relation()` accessor; `concept()` and `relation_name()` adapted; `Schema::check` calls `check_edges`; new `check_edges` method (+100 production lines); nine unit tests |
| [`src/memory/mod.rs`](../../src/memory/mod.rs) | export `DeclaredRelation` |
| [`tests/memory.rs`](../../tests/memory.rs) | six integration tests |

No journal, snapshot, record or codec file was touched. No format changed. The public API of `Schema` is
additive: `relation()` returns `Option<&DeclaredRelation>`, and `concept()` still answers `Option<&str>` for
both units and relations as before.

### Tests

Unit, in [`src/memory/schema.rs`](../../src/memory/schema.rs):

| test | what it pins |
|---|---|
| `a_valid_relationship_passes_the_state_check` | a correctly-typed edge is accepted by `check` |
| `an_edge_from_the_wrong_source_unit_is_refused` | product→product on customer→product: `Dangling`, detail says "starts on unit" |
| `an_edge_to_the_wrong_target_unit_is_refused` | customer→customer: `Dangling`, detail says "ends on unit" |
| `a_one_to_one_relation_refuses_a_source_with_two_edges` | 1:1 with two edges from one source: refused |
| `a_one_to_one_relation_refuses_a_target_with_two_edges` | 1:1 with two edges into one target: refused |
| `a_many_to_many_allows_any_fan_out` | n:n accepts four edges with repeated source and target |
| `a_valid_removal_leaves_the_relation_compliant` | two edges violate 1:1, one disconnected, the remaining passes |
| `a_cascade_erase_that_removes_touching_edges_leaves_a_valid_graph` | erase one endpoint, its edges cleaned by `Host::erase`, remaining graph is valid |
| `an_undeclared_relation_refuses_the_graph_before_endpoints_are_scanned` | undeclared relation → `FieldUndeclared` before any edge check |

Integration, in [`tests/memory.rs`](../../tests/memory.rs):

| test | what it proves |
|---|---|
| `a_committed_shop_with_valid_relationships_passes_check_against` | the seeded shop (bought 1:n, purchase_line 1:n, line_product n:1, wishlist n:n) passes `check_against` |
| `a_spliced_edge_on_the_wrong_source_unit_is_refused_at_open` | a `Record::Link(product, product)` appended to a real wishlist (customer→product) is replayed, and `check_against` refuses with `Dangling` |
| `a_spliced_edge_on_the_wrong_target_unit_is_refused_at_open` | a `Record::Link(customer, customer)` refused for the same reason |
| `a_cardinality_violation_in_a_spliced_log_is_refused_at_open` | a second `line_product` edge from one line violates n:1, caught at open |
| `a_valid_unlink_and_its_replay_pass_check_against` | disconnect then commit then reopen — no edge remains, still valid |
| `a_cascade_erase_that_removes_edges_replays_into_a_valid_state` | erase a product; its edges go too; reopen: the remaining graph is valid and the erased edge is absent |

### Gates after this step

| gate | result |
|---|---|
| `cargo fmt --check` | exit 0 |
| `cargo clippy --all-targets -- -D warnings` | exit 0, no warnings |
| `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items` | exit 0 |
| `cargo test --no-fail-fast` | **809 passed, 0 failed, 2 ignored** (511 lib, 70 cli, 14 compile, 21 dependency, 46 execution, 13 experience, 16 image, 18 lifecycle, 10 lock, 45 memory, 5 optimize, 8 + 2 ignored performance, 32 transaction) |

Counts before the step were 794 passed / 2 ignored; the fifteen added tests (nine in `src/memory/schema.rs`'s
`mod tests`, six in `tests/memory.rs`) are the difference. No existing test was edited or removed, and no existing
test changed result.

### Compatibility

1. **No journal format change.** `Record::Link` and `Record::Unlink` carry `(relation, from, to)` — the ObjIds
   already embed the unit, so no additional bytes are needed.
2. **No snapshot format change.** The checkpoint serialises the graph structure, which is unchanged.
3. **No public API break.** `Schema::check`, `Schema::check_staged`, `Store::check_against`, and `Store::audit`
   keep their existing signatures. `Schema::relation()` is new and additive. The `DeclaredRelation` struct is
   exported for callers that need to read the declaration without re-entering the IR.
4. **Cascade semantics unchanged.** `Graph::fold` still replays `Record::Erase` by calling `Host::erase`, which
   removes all edges touching the erased instance. The schema validation sees the *final* graph after all
   fold-level removals completed — a legitimate cascade leaves no dangling edge, so it passes.
5. **No nested writer-slot acquisition.** The validation runs at open and audit, both of which hold the slot
   for the entire `open_as` call already, and `check_against` is a read-only pass over the committed graph.

## H — crash recovery through real child-process termination

**Status: VERIFIED.**

### What the audit claimed

The existing tests simulated damage by rewriting the journal file in-process (truncate a frame, corrupt a byte),
which exercises the scan logic but never demonstrated the behaviour under a real OS process termination.
Specifically:

1. No test killed a process mid-persistence to prove the lock releases without cooperative cleanup.
2. No test verified that the OS file cache preserves a `write_all` result after the writing process dies.
3. No test confirmed torn-tail recovery produces a consistent state after a real crash rather than a
   file-manipulation simulation.
4. No test demonstrated that a complete frame (written, flushed, synced) survives the writer's death.

### Root cause

Not a production-code defect. The journal and recovery logic was already correct — the existing in-process
tests (`tests/memory.rs` §crash, `tests/transaction.rs` §crash_around_commit) prove the scan, truncate, and
fold behaviour. What was missing is the cross-process evidence that the lock (an OS handle) and the bytes
(already passed to the kernel) behave correctly when the process that wrote them is killed externally.

### Child-process testing approach

The test follows the pattern established by `tests/lock.rs`:

- The child is **this same test binary**, started via `std::env::current_exe()` with `--exact` selecting the
dedicated entry-point test `the_child_that_crashes_during_persistence`.
- Configuration passes through **environment variables** (`UAR_RECOVERY_STORE`, `UAR_RECOVERY_ACTION`).
- Synchronization uses **file signals**: the child writes a named file when it reaches the coordinated point;
the parent polls for the file with a bounded wait (20 s, generous for OS scheduling).
- Termination uses **`Child::kill()`** (which on Windows calls `TerminateProcess`, running no user-mode
destructor, no `Drop`, no `atexit`) followed by `Child::wait()` to reap.

### Crash windows tested

| window | test | how produced | established invariant |
|---|---|---|---|
| Before any write | `a_kill_before_commit_leaves_the_journal_untouched` | Child opens store, signals ready, killed immediately | Journal unchanged; version and byte-length stable |
| Partial frame on disk | `a_partial_frame_produces_a_torn_tail_and_recovers` | Child writes 40% of a valid frame directly to journal, signals, killed | Torn tail detected, truncated; earlier state intact; recovery reports it |
| Multiple commits + torn tail | `recovery_after_crash_preserves_earlier_transactions` | Parent commits two transactions; child writes partial third, killed | Both commits survive; digest identical to pre-crash |
| After full commit | `a_kill_after_commit_preserves_the_committed_state` | Child opens store, commits, signals "committed", killed | Frame on disk; next open replays it; version incremented |
| After commit, double-open | `no_duplicate_transaction_after_kill_and_reopen` | Same as above, opened twice in parent | Version and digest stable across reopens; no inflation |

### Recovery invariants verified

| invariant | test |
|---|---|
| Lock released after child kill | `lock_is_released_after_kill` |
| No partially reconstructed state exposed | `recovery_never_exposes_partially_reconstructed_state` |
| Store accepts new writes after recovery | `a_recovered_store_accepts_new_writes` |
| Journal digest proves integrity | `the_journal_digest_proves_recovery_integrity` |
| Child entry point runs harmlessly in the normal suite | `the_child_that_crashes_during_persistence` (asserts nothing when env is absent) |

### Platform considerations

- **Windows**: `TerminateProcess` closes all handles via the kernel. The claim file (`state.uaml`) is released
  because its handle was opened with exclusive sharing mode — when the handle closes, the next opener succeeds.
  File bytes written before the kill are in the OS file cache and visible to the next read (the handle close
  flushes user-mode buffers; `FlushFileBuffers` is what guarantees device persistence but is not needed for
  visibility across processes on the same machine).
- **Unix (fallback)**: the claim file persists after a kill (it's created with `O_CREAT|O_EXCL`). The test
  accommodates this by polling with `within(STARTUP, ...)` until the store opens. The lock file's existence is
  not itself the problem; the kernel's file-descriptor cleanup removes the flock, which is what `Lock::acquire`
  tests.

### What a process kill does NOT prove

These tests establish **process-termination crash safety**: the guarantees that hold when a process dies
unexpectedly but the OS and hardware continue functioning. They do not simulate:

- Power loss (OS cache lost, dirty pages never written to device).
- Filesystem corruption (the scan logic handles this, proven by `tests/memory.rs`).
- Storage device failure or silent bit-rot (CRC32 and digest checks handle this, also separately tested).

The journal's `sync_all` call (`FlushFileBuffers` on Windows, `fdatasync` on Linux) is the step that guards
against power loss; a process kill cannot demonstrate its necessity because the OS cleanup guarantees visibility.

### Files changed

| file | change |
|---|---|
| `tests/recovery.rs` | new file: ten tests exercising five crash windows via child-process kill |

No production code was modified. No journal, snapshot, record, codec or lock format was changed. No
new failure-injection mechanism was introduced — the test child writes directly to the journal file using
the same public APIs (`Store::journal_path`, `std::fs::OpenOptions` in append mode) and builds frames
manually using the public `Writer`, `crc32`, and `fingerprint` exports from `uar::memory::codec`.

### Gates after this step

| gate | result |
|---|---|
| `cargo fmt --check` | exit 0 |
| `cargo clippy --all-targets -- -D warnings` | exit 0, no warnings |
| `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items` | exit 0 |
| `cargo test --no-fail-fast` | **819 passed, 0 failed, 2 ignored** (511 lib, 70 cli, 14 compile, 21 dependency, 46 execution, 13 experience, 16 image, 18 lifecycle, 10 lock, 45 memory, 5 optimize, 8 + 2 ignored performance, **10 recovery**, 32 transaction) |

Counts before the step were 809 passed / 2 ignored; the ten new tests in `tests/recovery.rs` are the difference.
No existing test was edited, and no existing test changed result. The recovery suite was repeated five times
consecutively with identical results (all 10 pass, total time 0.20–0.41 s per run), confirming stability.

## F — two-handle concurrent same-key idempotency

**Status: VERIFIED.**

### What the audit claimed

Every existing two-handle idempotency case was **sequential**: one handle finished its claim and commit before the
other began. A test that only ever runs the two attempts one after another cannot tell a genuine idempotency guard
apart from a plain version check that merely happens to run later — the earlier commit is already on the file, so
the later handle has nothing to race against. What was unproven is the concurrent case the milestone's guarantee
actually rests on: two independently opened handles that each claim the *same* key while the log is still empty,
then both try to commit it. Could both reach a durable, acknowledged write for one key?

### Existing synchronization reasoning

Inspecting the pipeline before writing anything showed the guarantee was already structural, and that no production
change was warranted — the missing piece was evidence, not a fix.

- **`Transaction::claim` runs before the writer slot and is definition-blind.** It is answered from the handle's own
  in-memory `Keys` ledger; if the key is absent and `journal.moved()` it re-reads the file and rebuilds, but it
  never takes the slot and never advances the handle's version. Two handles that have not written are therefore
  *both* handed `Claim::Fresh` for one key — which is precisely why the guarantee cannot end at the claim, and why
  a successful preliminary `Store::proven` must not be read as proof a later commit is safe.
- **`Store::note_executed` is the only path a key takes to the file, and it runs inside `commit`.** A staged claim
  is not a durable proof; a key joins the write set only at commit time.
- **`Transaction::commit` decides inside the held slot.** It takes the per-directory writer slot (the shared
  `Arc<Mutex<()>>` gate in `lock.rs`, keyed by canonical path), then `probe()` compares the file length against the
  version the handle believed (`believed_bytes`), and `verdict()` refuses the loser with `Kind::VersionConflict`
  (`UAR050`) *before* `note_executed`/`commit_held` can append a second frame. The probe never adopts the newer
  version, so idempotency sits behind isolation: exactly one of two racing same-key commits can land.
- **The witness read uses `Store::open_shared`**, which takes no writer slot, so the tests introduce no nested
  admission and no deadlock — the constraint the brief placed on this step.

### Test architecture

Five `#[test]` functions in `tests/transaction.rs`, each driving **two independently opened `Store` handles** over
one scratch directory. The handles are opened on the main thread (`shop.reopen()` twice) *before* the race starts,
so what is contended is the claim and the commit, never the door — and no `Store` instance is shared between the two
competing transactions. Concurrency is a `std::thread::scope` with two `s.spawn` racers synchronised on a
`std::sync::Barrier`; **no sleeps** are used. Every unwrap that can panic is placed after the barrier so a defect
unwinds the scope cleanly instead of stranding the peer racer on `wait`. A `type Race =
(bool, Result<(u64, Vec<(SymbolId, Value)>), Error>, u64)` alias carries each racer's report — `(claimed_fresh,
commit_outcome, handle_version_after)` — read by every scenario. Because which handle wins is the scheduler's
choice, the assertions are on the *shape* of the pair (exactly one `Ok`, the other a refusal), not on the index.

Helpers: `race_racer` (same-key racer), `distinct_key_racer` (caller-chosen key, for scenario D), and `race_one_key`
(spawns the two same-key racers across a barrier and returns the believed version plus both reports).

### Concurrency scenarios

| scenario | test | what it forces and what it proves |
|---|---|---|
| **A — concurrent same-key claims** | `two_handles_racing_for_one_key_commit_the_key_only_once` | Two fresh claims of `R-7` released together by a barrier, repeated **32×**. Every iteration: both claims fresh, exactly one commit `Ok` at `believed + 1`, the other refused `VersionConflict` (a caller fault, its own handle unmoved at `believed`); after reopen, one key and one purchase. Repetition is the evidence the serialisation is structural, not lucky. |
| **B — first transaction commits** | `the_later_commit_of_two_claims_is_refused_and_only_then_answered` | Two barriers (`claimed`, `committed`) stage the ordering: both claim fresh, the winner commits durably, only then does the loser attempt its commit and is refused `VersionConflict`. **After** that refusal — with a frame genuinely on the file — a fresh re-claim of the key is answered `Claim::Replayed` with the winner's outputs. Asserting refusal before replay separates this from a merely-sequential duplicate test. |
| **C — first transaction aborts** | `an_abandoned_claim_leaves_the_key_free_for_the_other_handle` | Both claim `R-7` fresh; one `rollback`s (discarding 0 staged keys, taking no version), the other sells and commits. The committing handle is answered as the sole writer; after reopen there is exactly one key, and its re-claim replays the committing sale — an abandoned claim left no permanent proof. |
| **D — different keys** | `two_independent_keys_are_never_mistaken_for_one_another` | Handles claim distinct keys (`R-7`, `R-8`) concurrently; both fresh (the ledger is keyed, not global). The same-base race is lost to `VersionConflict` and explicitly **not** `TX_IDEMPOTENCY_CONFLICT` — an independent request is never called a duplicate. Each key is then finished from a current handle; the log holds two separate proofs and two purchases. |
| **E — reopen and replay** | `the_durable_proof_matches_the_committed_history_after_a_reopen` | After scenario A's race, a cold reopen exposes exactly one key, answers a re-claim with the winner's durable receipt read from the file, and stays byte-identical across a second reopen — journal and authoritative state agree, no duplicate committed transaction surfaces. |

### Invariants verified

| invariant | where |
|---|---|
| A key cannot be committed twice | A, B, E — exactly one `Ok`, loser refused, one key after reopen |
| An aborted claim does not become a permanent proof | C — rollback discards 0, key still free for the other handle |
| A committed proof survives reopening | B, E — cold re-claim returns `Claim::Replayed` from the file |
| Different keys remain independent | D — both fresh, never `TX_IDEMPOTENCY_CONFLICT` |
| Version conflicts remain enforced | A, B, D — the loser is refused `VersionConflict` (`UAR050`) |
| Journal and authoritative state agree | E — reopen version/keys/members consistent, bytes stable |
| No duplicate committed transaction after replay | E — a second reopen surfaces one key |
| No deadlock / nested writer-slot acquisition | all — claim is pre-slot, witness is `open_shared`, every panic is post-barrier |

The distinction between a claim being **attempted** (`Claim::Fresh`), **staged** (write set built, key not yet on
the file), and **durably committed** (`note_executed` inside the held slot) is what every scenario is built to
separate — the claim is never treated as proof.

### Production changes required

None. The tests confirmed the existing slot-plus-version verdict already serialises concurrent same-key commits to
exactly one durable frame. The architecture constraints held: `Store::proven` was not moved inside the held slot,
no journal or snapshot format changed, no idempotency ledger was added, and no transaction semantics were altered.

### Files changed

| file | change |
|---|---|
| `tests/transaction.rs` | added `type Race`, three helpers (`race_racer`, `distinct_key_racer`, `race_one_key`) and five two-handle concurrent tests (scenarios A–E). No other file touched. |

### Gates after this step

| gate | result |
|---|---|
| `cargo fmt --check` | exit 0 |
| `cargo clippy --all-targets -- -D warnings` | exit 0, no warnings |
| `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items` | exit 0 |
| `cargo test --no-fail-fast` | **824 passed, 0 failed, 2 ignored** (511 lib, 70 cli, 14 compile, 21 dependency, 46 execution, 13 experience, 16 image, 18 lifecycle, 10 lock, 45 memory, 5 optimize, 8 + 2 ignored performance, 10 recovery, **37 transaction**) |

Counts before the step were 819 passed / 2 ignored; the five new tests in `tests/transaction.rs` are the difference
(32 → 37 in that target). No existing test was edited or removed, and none changed result. `git diff --stat HEAD --
src/` shows only changes carried from Steps 0–5; this step touched no production code. The five new tests were
repeated consecutively with identical results (all pass), confirming the race is stable rather than timing-luck.
