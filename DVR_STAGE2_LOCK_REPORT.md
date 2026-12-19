# DVR Stage 2 — Exclusive Store Locking

Requirement: *Stage 2: Exclusive Store Locking* (`DVR_PRE_CODE_REPORT.md` §10), with the twelve implementation
requirements stated by the caller. Every file reference below was read or run for this report.

Verified baseline after the stage:

| Fact | Value | Evidence |
| --- | --- | --- |
| Tests | **741 passing** — 473 unit + 268 integration, 0 failed | `cargo test --no-fail-fast`, exit 0 |
| Dependencies | **2** — `serde`, `serde_json`. Stage 2 added none | `cargo tree` |
| `unsafe` blocks | **0** | `src`, `tests`, `examples`: 111 `.rs` files, one comment mentions the word (`src/lifecycle/migrate.rs:504`) |
| Journal format | unchanged — `src/memory/journal.rs` diff is 3 doc lines out, 6 doc lines in | `git diff --stat src/memory/journal.rs` |
| Snapshot format | untouched — `src/memory/snapshot.rs` is not in the diff at all | `git status --porcelain` |
| Gates | `cargo fmt --check` 0, `cargo clippy --all-targets` 0 (`all = "deny"`), `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items` 0 | last run of each |

---

## 1. Files changed

**New (2)**

| File | Lines | What it is |
| --- | --- | --- |
| `src/memory/lock.rs` | 773 | The claim: `Access`, `Lock`, `LOCK_FILE`, the platform `take`, the process registry, 12 unit tests (10 run on Windows) |
| `tests/lock.rs` | 642 | The cross-process proof: 7 tests, two real `uar` processes each, killed and aborted owners |

**Modified — kernel (8)**

| File | Change |
| --- | --- |
| `src/memory/mod.rs` | `pub mod lock;` and `pub use lock::{Access, LOCK_FILE, Lock};` |
| `src/memory/store.rs` | `lock: Arc<Lock>` field; acquire in `create`/`open_as`; `open_shared`; `access()`/`writes()`; the `writable()` guard at the three file-affecting calls; `audit`'s transient shared claim; module docs |
| `src/memory/error.rs` | `Kind::InUse`, `Kind::ReadOnly`, their codes, hints, `is_caller_fault`, and their rows in the band test |
| `src/diagnostic/code.rs` | `MEM_STORE_LOCKED` = `UAR047`, `MEM_READ_ONLY` = `UAR048`, added to `ALL` and `MEMORY` |
| `src/lifecycle/startup.rs` | `Opening::access()`, the exclusive/shared fork in `opened_at`, `Step` bundle in `carried`, migration doc |
| `src/lifecycle/safety.rs` | `erase` takes the claim after the identity check and releases it before removing the claim file; platform-honest directory-count test |
| `src/transaction/tx.rs` | The witness open (`tx.rs:695`) goes through `Store::open_shared` |
| `src/cli/run.rs` | Two `drop(store)` calls before `remove_dir_all` (`run.rs:1807`, `:1834`) |

**Modified — documentation (6)**

`README.md` (the `state.uaml` row, the new guarantee, exit-code 2 row, `UAR030–049` band row, the `UAR047`
troubleshooting row, the test paragraph, §12), `src/lib.rs` (the closed-gap paragraph, `lib.rs:202-211`),
`src/memory/journal.rs` (the "nothing here is a lock" bullet), `src/lifecycle/error.rs` (the `UAR050/051` race
paragraph now names `UAR047` as the earlier answer), `src/lifecycle/shutdown.rs` (the claim-release paragraph),
`src/transaction/mod.rs` ("No lock" → "No lock manager").

**Modified — existing tests (4)**

`tests/cli.rs`, `tests/memory.rs`, `tests/transaction.rs`, `tests/lifecycle.rs`: imports of `LOCK_FILE`,
`state_of`/`state()`/`Scratch::state()` helpers that filter the claim out of directory listings, three
claim-aware count assertions, two restructured process tests (below), and the band audit extended to
`UAR030`–`UAR048` with in-process scenarios for both new codes.

---

## 2. Implementation details

### The claim is a held handle, never a file's existence

`LOCK_FILE = "state.uaml"` (`src/memory/lock.rs:104`) lives beside `state.uamj` and holds nothing: a claim is the
**open handle**, and the only question the module answers is "may I be in this directory right now", which the
kernel answers. A separate file was chosen over a second handle on the journal because the journal is opened and
closed repeatedly (append, probe, replay, header read), so a claim riding on that handle would either block every
probe or be released by the first commit — and because a claim must be takable on a store whose log this build
cannot parse (`lock.rs:99-103`).

### The share-mode matrix (`lock.rs:25-36`)

| held | its share mode | a later reader | a later writer |
|---|---|---|---|
| `Access::Exclusive` | nothing (`share_mode(0)`) | refused | refused |
| `Access::Shared` | `FILE_SHARE_READ` (`lock.rs:110`) | **admitted** | refused |

The asymmetry that makes those rows real is in the *requests*, not the share modes: an exclusive claim asks for
read **and write** access while sharing nothing, and a reader that shares only reading is refused because the
arriving handle wants write. A claim that asked merely to read would admit the very readers it exists to exclude.
Neither handle ever writes, so a lock cannot be forged, renewed or hijacked by editing its file.

`OpenOptionsExt::share_mode` (`std::os::windows::fs`) is the whole of the platform API used. `FILE_SHARE_READ` is
spelled as a local `const u32`, so **no Windows crate and no new kernel dependency** enters `Cargo.toml`.

Two measured facts shaped `take` (`lock.rs:328-369`), and both fail silently if guessed at:

* a read-only open may not also `create_new` — std refuses with "creating or truncating a file requires write or
  append access" — so a reader that finds no claim file calls `establish` first (`lock.rs:373`);
* a file created for read access arrives read-only and would then permanently block later writers, so every
  creation requests write access.

`create_new(true)` with `share_mode(0)` is one atomic step, so there is no window in which the creator is not the
holder.

### Held for the Store's whole lifetime

`Store` carries `lock: Arc<Lock>` (`store.rs` field, acquired at `store.rs:417` in `create` and `store.rs:475` in
`open_as`). `Lock` is deliberately **not** `Clone`: the `Arc` exists because `Store` is `Clone` and an activation
may hand its store to the engine and get it back, so the release must be the *last* handle's going and not the
first clone's dropping. `Drop for Lock` (`lock.rs:267`) decrements and, only when this process is idle in that
directory, closes the handle.

### Shared read-only access, and where each kind is taken

`Store::open_shared` (`store.rs:458`) is the reporting opening. Which claim a caller gets is derived, not
guessed: `Opening::access()` (`startup.rs:123`) returns `Exclusive` when `create || migrate` and `Shared`
otherwise, and `opened_at` (`startup.rs:382-385`) is the single place the ask becomes a claim.

| Path | Claim |
| --- | --- |
| `uar run --state` | Exclusive (`Opening::ACT`) |
| `uar ui` paint | Shared (`Opening::READ`) |
| `uar ui --press` | Exclusive (`Opening::ACT`) |
| `uar memory` | Shared, transient — `Store::audit` takes it (`store.rs:980`) and `drop`s it before returning (`store.rs` end of `audit`), because an `Audit` is data and outliving the read would turn a report into a hold on somebody else's store |
| `lifecycle::erase` | Exclusive, taken *after* the identity check (`safety.rs:166`) and released before its own file is removed (`safety.rs:180-181`) |
| transaction witness (`tx.rs:695`) | Shared — the witness reads the committed state and is dropped inside `verdict()` |

A read-only handle cannot write: `writable()` (`store.rs:577`) refuses `commit_as`, `checkpoint` and `prune` with
`Kind::ReadOnly` → `UAR048`. It is checked *after* the empty-write-set early return in `commit_as`
(`store.rs:823`), so an activation that changed nothing still writes nothing and needs no permission — the guard
is about changing a state, not about touching a file.

### Abnormal termination

Nothing in the crate releases a claim on a crash path; the operating system does, when the process's handles are
closed on return, panic or `TerminateProcess`. `tests/lock.rs` proves it from both directions: an owner killed by
`Child::kill` (no user code runs) and an owner that calls `std::process::abort()` (no `Drop` runs).

### The registry, and why the OS is asked only once per directory

`Store` handles in one process must not each open the claim file — share modes bind handles, not processes, so a
second handle for the same directory in the same process would refuse the first. `static CLAIMS:
OnceLock<Mutex<BTreeMap<PathBuf, Held>>>` (`lock.rs:179`), keyed on the **canonical** claim path
(`lock.rs:298-320`) so that `data\ledger`, `.\data\ledger` and `D:\UAR\data\ledger` are one entry, counts
`writers` and `readers` and calls `take` only when this process is entering a directory it was not already in.
Reading is granted wherever this process is already inside; writing requires that this process is already writing.
A **write arriving behind this process's own readers is refused** — the state a report is describing must not move
underneath it (`lock.rs:240-248`, tested at `lock.rs:712`). Poison recovery is deliberate and documented
(`lock.rs:187-195`): the counts decide only when a handle closes, and refusing every later claim because a thread
panicked while counting would turn a bookkeeping accident into the exact failure this module exists to prevent.

### Error surface

`Kind::InUse` → `UAR047 MEM_STORE_LOCKED`, `Kind::ReadOnly` → `UAR048 MEM_READ_ONLY`; both
`is_caller_fault() == true` (`error.rs:110-111`) — nothing is damaged, and both clear by asking again. The
refusal names the file a caller can act on (`lock.rs:458`), including the OS sentence. One mapping needed
measurement: std reports `ERROR_SHARING_VIOLATION` as `ErrorKind::Uncategorized`, so `held_elsewhere`
(`lock.rs:442`) matches `raw_os_error()` 32 and 33 rather than trusting the kind.

Exit codes follow the pre-existing convention rather than inventing one: an unusable store is `run`/`ui` → exit
**2** (`cli/mod.rs::unusable`, "nothing executed") and `memory` → exit **1** ("not believed"), which is what
`tests/lock.rs` pins for `UAR047`.

### Honest non-Windows fallback

`#[cfg(not(windows))] take` (`lock.rs:385`) uses an atomic `create_new` as an exclusive claim and states plainly
what it cannot do:

* the claim **is** the file, so a released claim removes it (`lock.rs:282-285`) and a killed owner leaves it
  behind — the refusal says the owner may be gone, names `state.uaml`, says `remove` it, and does not pretend to
  know (`lock.rs:403-414`);
* a shared claim asserts nothing across processes (`Ok(None)`, `lock.rs:390`): one file cannot say how many
  readers it has, so on the fallback `uar memory` and `uar run` may run at once and only the version chain
  catches it;
* the owner's pid is written into the file for a *person* reading the directory and interpreted by nobody in the
  code, because a number cannot prove a process is alive.

Windows keeps the file after release as a fixture and never reads it; `a_claim_file_that_nobody_holds_proves_nothing`
(`lock.rs:525`) is the test that says so. Alternatives were measured and rejected: `FILE_SHARE_DELETE` would make a
live claim stealable (a deleter re-creates it, and two "exclusive" holders exist), rename-then-delete is blocked by
our own unshared handle, and `delete_on_close(true)` produces spurious `ACCESS_DENIED` refusals for an arriving
process.

### Formats preserved

`state.uamj` and `snapshot-*.uam` are byte-identical in structure: no field, header, frame, tag or checksum
changed. The claim is a *new member of the directory*, not a change to any file format — which is why four test
files needed count assertions that filter it out rather than assertions that it not exist.

---

## 3. Tests executed

**New: `src/memory/lock.rs` unit tests — 12 written, 10 run on Windows** (`cargo test --lib`, 473 passed)

`a_claim_file_that_nobody_holds_proves_nothing` (windows + fallback variants) ·
`the_claim_is_the_handle_and_closing_it_is_the_release` (both) ·
`an_exclusive_claim_excludes_a_reader_as_well_as_a_writer` ·
`readers_coexist_and_a_writer_is_the_one_that_is_refused` ·
`a_write_arriving_behind_this_processs_own_readers_is_refused` ·
`two_guards_for_one_directory_are_one_entry_counted_twice` ·
`two_spellings_of_one_directory_are_one_claim` ·
`a_claim_is_taken_from_a_directory_that_does_not_exist_yet` ·
`a_read_only_claim_refuses_a_directory_that_is_not_there_without_making_one` ·
`the_refusal_names_the_file_a_caller_can_act_on`

They call the private `take` directly, because the registry would otherwise answer a second claim from this
process before the operating system ever saw it and the cross-process promise would be untested rather than
merely unexercised.

**New: `tests/lock.rs` — 7 tests** (`cargo test --test lock`, 7 passed)

| Test | What it pins |
| --- | --- |
| `a_store_held_by_another_process_refuses_a_writer_and_says_why` | `Kind::InUse`/`UAR047`; the message names `state.uaml` and "another process holds the store open"; `uar run` exits 2 and `uar memory` exits 1 with the code in the document; the store's bytes are unchanged while refused; after the holder exits, `Store::open` succeeds and `writes()` |
| `a_killed_process_releases_the_store_without_running_any_code` | `Child::kill` (TerminateProcess): on Windows the abandoned claim file still sits in the directory *and* the store opens; on the fallback the refusal names the remedy and removing the file works |
| `an_abort_that_skipped_every_destructor_still_releases_the_store` | the owner's own `std::process::abort()` — no `Drop` ran, the kernel released it |
| `a_store_holds_its_claim_for_its_whole_lifetime_and_not_until_a_clone_drops` | a probe is refused after `drop(store)` while a clone lives, and admitted after the last handle goes |
| `a_reader_in_another_process_is_admitted_where_a_writer_is_refused` | a shared holder admits another shared probe, refuses an exclusive one, and its own `checkpoint()` is refused `UAR048` |
| `an_abandoned_claim_is_honest_about_what_it_cannot_know` | the fallback's refusal text, asserted where the fallback is what runs |
| `the_child_that_holds_or_probes_a_store` | the child entry point (not a case; it is how the pairs above get a second real process) |

Coordination is by **signal files**, not pipes, because libtest captures the child's stdout: the test binary
re-executes itself (`std::env::current_exe()` with `--exact <child> --nocapture`) under
`UAR_LOCK_STORE/SIGNALS/ROLE/ACCESS/WAY`, and the parent polls with a bounded `within(Duration, probe)`. Each
child gets its own signal directory. A `Drop` reaper kills any child left alive.

**Existing suites, all run**: `--lib` 473 · `cli` 69 · `compile` 13 · `dependency` 21 · `execution` 46 ·
`experience` 13 · `image` 16 · `lifecycle` 18 · `lock` 7 · `memory` 29 · `optimize` 5 · `performance` 8 ·
`transaction` 23 · `main.rs` 0.

---

## 4. Test results

```
cargo test --no-fail-fast          exit 0
  unittests src\lib.rs      473 passed   0 failed
  cli                        69 passed   0 failed      compile   13   dependency  21
  execution                  46 passed   0 failed      experience 13  image     16
  lifecycle                  18 passed   0 failed      lock      7*  memory    29
  optimize                     5 passed   0 failed     performance  8  transaction 23
  Doc-tests uar               0 tests
  * 10.48 s of the 741: most of it is the child's abort() going through Windows Error Reporting
```

Four pre-existing tests had to be repaired, and each repair is a statement about the new rule rather than a
workaround:

1. `a_store_written_by_one_process_is_read_by_the_next_two` — the writer's handle now `drop`s before the two
   readers run, because the test's name is a promise about processes. The final "the log gained nothing"
   assertion reopened the store (`open_shared`) instead of reading it off the live handle, which is the stronger
   form: it asks the file.
2. `a_committed_transaction_is_the_next_process_present` — restructured into the sequence it always claimed to
   test: make the state, **end the process**, read it from the next one, migrate the open, end again.
3. `a_torn_tail_costs_one_transaction_across_a_restart` — `drop(store)` before the truncation and the recovery
   runs; the recovery being tested could not otherwise start.
4. `every_reserved_memory_code_fires_from_a_store_operation` — gained in-process scenarios for `UAR047`
   (a shared handle present, then `Store::open` on the same directory) and `UAR048`
   (`checkpoint()` through that handle), the band range moved `UAR030`–`UAR046` → `UAR030`–`UAR048`, and the
   actor-split lists extended so both new kinds are counted as caller faults.

Gates: `cargo fmt --check` 0 · `cargo clippy --all-targets` 0 (it found and this stage fixed an 8-argument
`carried`, bundled into `Step`; a `useless_conversion` and an `err_expect` in test code) ·
`RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items` 0 (three redundant explicit link
targets and one private-item link fixed).

---

## 5. Dependency count

**Two, unchanged**: `serde`, `serde_json` (`Cargo.toml:13-15`), with the transitive set identical to the pre-stage
tree. Stage 2 added **zero** crates and zero `windows`-api bindings — the only platform surface is
`std::os::windows::fs::OpenOptionsExt::share_mode` plus one `u32` constant. `unsafe` remains **0**.

---

## 6. Remaining risks

1. **The fallback cannot detect a dead owner.** Off Windows, a killed process leaves `state.uaml` and the store is
   unopenable until a person removes the file. The refusal says exactly that and names the file; the tests assert
   the limitation rather than hiding it. `Shared` claims assert nothing at all across processes there.
2. **A claim has no timeout and no queue.** A busy store is refused immediately with `UAR047`; nothing waits or
   retries. That is the chosen shape (a command line must not hang), but it means a person running two commands
   at once sees a refusal rather than a turn.
3. **A second writer inside one process is still not prevented**, only counted: `Store` is `Clone`, so the claim
   cannot arbitrate two handles of one store. The version chain does, and `two_writers_without_a_coordinator_are_detected_rather_than_merged`
   is the test that keeps that honest.
4. **Two narrow windows where the claim is deliberately not held.** `carried` (`startup.rs:411-413`) drops the
   migrating store before re-opening it, and `erase` releases its claim before removing the claim file
   (`safety.rs:146-149`). In both cases the worst outcome is a refusal for the other process (no journal, or
   `UAR047` after the migration already committed) rather than a corrupted store — but a migration whose re-open
   is refused leaves the caller with `UAR047` on a store that did migrate.
5. **Share modes are only as strong as the file system.** Over SMB the server decides, and a server that ignores
   or normalises sharing gives the fallback's semantics rather than Windows's. On FAT/ExFAT over removable media
   the sharing check is the local redirector's. Nothing here can verify that from inside.
6. **Canonical paths can be defeated by the namespace, not by the code.** Two spellings of one directory are one
   registry entry, but a junction or a different volume mount could produce two keys; the operating system then
   still refuses the second handle for the same file, so the outcome is a refusal rather than two holders.
   Not tested — `two_spellings_of_one_directory_are_one_claim` covers the string cases only.
7. **A live `state.uaml` is a new directory member.** Anything that inventories a store directory must filter it:
   `Snapshot::find` is prefix-matched and unaffected, and the four test sites that counted files now go through
   `state_of`/`state()`. An external tool that asserts "exactly one file" in a store directory will now see two.
8. **A clone extends the hold.** Because release is the `Arc`'s last going, an activation that parks a `Store`
   somewhere long-lived keeps the directory claimed. Nothing in this build does that today, and the lifetime test
   (`a_store_holds_its_claim_for_its_whole_lifetime_and_not_until_a_clone_drops`) is the guard that a future change
   cannot do it quietly.
9. **Test cost is a Windows dialog.** `an_abort_that_skipped_every_destructor_still_releases_the_store` spends the
   majority of `tests/lock.rs`'s 10.48 s in Windows Error Reporting for the child's `abort()`. Suppressing it would
   need a platform knob this crate does not have.

---

**Stopped at the end of Stage 2.** Uniqueness is not implemented, the visual projection is untouched, no Cargo
workspace was added, and no GPU rendering or asset storage was started. Awaiting approval before Stage 3.
