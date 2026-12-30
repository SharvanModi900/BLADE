//! # UAR — Unified Application Runtime
//!
//! One application model, one process, one executable. An application is declared in a surface
//! format (JSON today), compiled into a typed intermediate representation (`UAR-IR`), and executed
//! by a runtime that owns state, relationships, derivation and user experience as views of that
//! single representation.
//!
//! ## Module map — one directory per logical subsystem
//!
//! The directories are the architecture, not an incidental file layout. Each one is a subsystem
//! from the design, and the milestones say how far each has been built out.
//!
//! | Module | Subsystem | Milestone |
//! |---|---|---|
//! | [`identity`] | unified stable identity | 1 |
//! | [`value`] | typed values | 1 |
//! | [`diagnostic`] | diagnostics shared by every pass | 1 |
//! | [`definition`] | Application Definition Engine: surface, expression grammar, UAR-IR | 1, 8 (operation bodies, declared migrations) |
//! | [`compiler`] | Representation Compiler: lowering, checking, dependency, image | 2, 8 (body lowering and static footprint checks, the optimizer) |
//! | [`dependency`] | Dependency Engine: what changes when a value changes | 2 (static), 6 (incremental), 7 (repaints) |
//! | [`execution`] | Execution Engine: ISA interpreter, bytecode VM, limits, recovery | 3, 5 (transcript), 6 (write set), 7 (presentation), 8 (the instructions a body needs) |
//! | [`memory`] | Memory Engine: object, relationship, journal, snapshot | 4, 5 (expected version), 6 (derived answers), 8 (`Executed`, `Upgraded`, retention) |
//! | [`transaction`] | Transaction Engine: read/write sets, atomic commit | 5, 8 (idempotency keys decided by the file) |
//! | [`experience`] | Experience Engine: UI tree, bindings, terminal renderer, report tables | 7, 8 (a button names the operation it invokes) |
//! | [`lifecycle`] | Lifecycle and Safety Engine: startup verdicts, activation brackets, shutdown, retention | 8 |
//! | [`cli`] | the command line: the first face of every engine above | 1, 3, 4, 5, 8 (`--key`, `--no-optimize`, `--press`, `erase`, `--keep`) |
//!
//! The execution subsystem reads and writes state through [`execution::Host`], and that contract now has two
//! answers. [`execution::LiveState`] is the smallest graph that can satisfy it, built so that every
//! instruction was verifiable before allocation policy, journaling or snapshots existed; [`memory::Store`] is
//! the durable one behind the *same* trait — journaled, versioned, recoverable across a crash — and
//! `uar run --state` selects it while a run without `--state` keeps the transient one. No instruction knows
//! the difference, which is the point of putting the choice in the host rather than in the plan.
//!
//! ## Direction of dependency
//!
//! `definition::ir` depends on `identity` and `value` but never on `definition::surface` or
//! `compiler::lower`. The IR is the contract every later engine consumes; if it ever learns that a
//! definition came from JSON, the runtime has reintroduced a serialization layer under a different
//! name. Nothing below `definition` knows that a compiler exists, and nothing above it is allowed to
//! mutate an IR.
//!
//! The three engines that touch state point the same way. [`execution`] knows a [`execution::Host`] and nothing
//! else, [`memory`] implements that trait over a journal and holds an opinion about nothing, and
//! [`transaction`] sits above the pair: it is the only subsystem allowed to ask *whether* a write set may
//! become the state, which is why [`execution::Host`] has no `commit` method and never will. Since milestone 5
//! that asking is real code rather than a rule about where code may go: [`transaction::Transaction`] opens a
//! window over a [`memory::Store`], turns the activation's [`execution::Trace`] into a read set, and refuses a
//! commit whose believed version the log no longer acknowledges — before appending a byte. [`cli`] is the
//! coordinator that calls it, because a transaction belongs to no instruction.
//!
//! Milestone 6 added exactly one edge to that shape, and it runs the way the others do: [`memory`] may ask
//! [`dependency`] what a write set reached. The edge exists because the store is where the records live —
//! [`Store::delta`](crate::memory::Store::delta) translates the store's own [`memory::Record`] alphabet into a
//! [`dependency::Delta`], and a [`dependency::Cache`] sits inside the store because the Reactive region is the
//! store's to rebuild. What the edge does not carry is evaluation or knowledge of files: `dependency` imports
//! `definition::ir`, `diagnostic`, `identity` and `value` and never `memory` or `execution`, so the mapping between
//! a record and a change is written in `src/memory/store.rs` rather than on dependency's types, and an answer is
//! computed by whoever can evaluate an expression. Since [`dependency`] went incremental the same graph the plan
//! was ordered by is what decides what a real write rebuilds — there is still no second model of what-depends-on-what.
//!
//! Milestone 7 added one edge as well, and it runs the other way down the stack: [`cli`] asks [`experience`] what a
//! view looks like. What crosses the boundary is a set of answers and nothing else — [`experience`] imports
//! [`execution`]'s answer types ([`Cell`](crate::execution::Cell), [`Repaint`](crate::execution::Repaint),
//! [`Shows`](crate::execution::Shows)), [`definition::ir`], [`diagnostic`], [`identity`] and [`value`], and never
//! [`memory`], [`transaction`] or [`dependency`]. The rows a repaint covers arrive *with* the repaint, because the
//! Dependency Engine had already decided them; a renderer that re-walked the graph to find them again would be a
//! second model of what-depends-on-what, sitting where a user could watch it disagree. Formatting moved here for the
//! mirrored reason: an expression evaluated twice is two chances to disagree, so a frame lays out what the machine
//! answered and answers nothing itself.
//!
//! Milestone 8 added the one edge that points the other way, and it is deliberately the narrowest edge possible:
//! the image's [optimizer](compiler::image::Optimized) asks [`execution::kernel`] what a literal pair comes to
//! instead of carrying arithmetic of its own. A compiler stage reaching into the runtime looks backwards, since the
//! runtime is supposed to consume what the compiler produces — but the alternative is the failure this milestone's
//! two-engine approach exists to prevent. A fold that recomputes `12 - 2` by hand is a second evaluator, two
//! evaluators drift, and the drift is a plausible business total rather than a crash. What crosses the boundary is
//! therefore only the kernel's own answers, and
//! [`Op::produces`](compiler::image::Op::produces) now states a stack effect once for both halves rather than once
//! per side.
//!
//! Milestone 8's 8D phase added the engine that the module map had been promising since milestone 1, and took an
//! edge away rather than only adding one: [`lifecycle`] sits above [`memory`], [`transaction`], [`execution`] and
//! [`definition`], and is the only place that combines a storage format with a definition. Before it, the command
//! line decided that question three times — `run` paired an open with a schema check, `ui` paired a different
//! open with the same check, and `cli` itself held a copy of `STORE_FORMAT` — so two commands could disagree about
//! one directory and both sound certain. Now the verdict is computed once, in one order, and carried: every
//! refusal that belongs to the Memory Engine keeps the Memory Engine's code and sentence, and lifecycle reports
//! only what it decides itself. What crosses the boundary downwards is a definition, a path and what the caller is
//! prepared to do about the directory; what comes back is a store, the schema it was authorised against, and the
//! word a report prints. Nothing below asks lifecycle anything — the direction is the point, and
//! `tests/lifecycle.rs` audits it.
//!
//! Milestone 8's final phase added no edge to that map, and that absence is the claim worth recording. A pressed
//! button means a view now sits at the end of a write path rather than only beside a read one —
//! [`cli`] drives [`startup`](crate::lifecycle::startup::startup), then
//! [`Opened::activate`](crate::lifecycle::Opened::activate), then the commit and the sweep, then
//! [`lifecycle::shutdown::shutdown`] — and what reaches [`experience`] is still a set of answers and nothing else.
//! It imports no [`memory`], no [`transaction`] and no [`dependency`], was never asked to write, and never learned
//! to: it was handed the rows the commit moved. A renderer that could reach state would
//! be a second route to it, and one route is the whole reason the Transaction Engine sits where it does.
//!
//! ## What is real versus proposed
//!
//! Only what is in this file tree exists. See [`STATUS`] for the current milestone. Every module in the map above
//! has a directory now, so nothing there is a promise about code that has not been written; what is not built is
//! named as a gap below instead of being left for a reader to discover.
//!
//! One boundary is worth naming here rather than leaving to the reader, because it is the one milestone 8 moved:
//! an operation body is authored, compiled and run. `examples/shop.uar`'s commands create a row, fill it, link it
//! and refuse a sale the stock cannot cover, and `uar run --state` writes all of that through the same activation
//! path a library caller uses — no test hands the [`memory::Store`] a row first. Two instructions no definition in
//! this repository states are `MEM.DROP` and `GR.UNLINK`: `plan.rs` lowers a body's `erase` and `unlink` to them
//! and `tests/execution.rs` runs both hand-built, because a shop that retires a product by
//! flipping `listed` never deletes one. The plan assembler (`src/compiler/image/plan.rs`) says why the compiler
//! refuses to invent any of them.
//!
//! The Transaction Engine sits on that same path, and its claim is now the whole one: a command-mode plan emits
//! `TX.BEGIN`, the body's writes, the impact tail and `TX.COMMIT`, so the write set a commit judges arrives from
//! the artifact rather than from a caller holding [`execution::Host`]. Replay is decided by the file too:
//! `"idempotent"` names an intention that `--key` carries into a record, so a request the log has already answered
//! never activates — `uar run --state … --key R-7` twice prints one answer and takes no second version.
//!
//! The Lifecycle Engine owns the door that path comes through, and since 8E it spends every verdict it states:
//! [`lifecycle::Verdict::Migrate`] is produced for exactly the pair a definition declares, and carrying it is one
//! transaction — the renamed cells and one [`Record::Upgraded`](crate::memory::Record::Upgraded) in one
//! frame, with the header left stating where the directory was created. A store therefore says where it is by
//! replaying rather than by promising, a refusal appends no byte, and the older build that meets a carried store is
//! refused by the same record. One step per run is the limit, and [`migrate`](crate::lifecycle::migrate)
//! says why.
//! The same engine shuts the door, and since 8G a shipped command turns it. `uar ui --press` is the one session that
//! holds a directory across more than one activation — the operation's write, then the frame painted from the version
//! it committed — so it ends through [`lifecycle::shutdown::shutdown`], printing `closed` beside the press with the
//! version, the byte count, the digest and the checkpoint it wrote. The next `uar memory` chooses that file and
//! replays nothing, which is the whole of what an orderly end buys: a store nobody closed reopens to the same version
//! and the same state as one everybody did, because [`lifecycle::SnapshotPolicy::CURRENT`] states
//! `shutdown_required: false` and the tests hold it to that. A one-shot `uar run --state` closes nothing, since it
//! has already appended its one transaction and a checkpoint after every shell command would be a slower report
//! saying nothing new; a migration deliberately does not need it either — durability there is the commit, and a
//! checkpoint would be a second copy of a state the log already proves.
//!
//! The Dependency Engine's half of the same boundary is the inverse, and it is worth naming because it bounds what the
//! cache is worth: invalidation is now driven by the instances a write reached, but a cached answer is *dropped on
//! open* rather than made incremental. Making a derived answer survive a process would put derived data on disk,
//! which [`memory::Region`] forbids for the Reactive region — the journal holds facts, and the rebuilt half is
//! rebuilt. So a cold process answers `0 answered` and re-derives every answer from the state the log proves,
//! which is the same promise [`memory::Indexes`] makes about the index and the reason [`dependency::Cache`] has no
//! `encode` method at all.
//!
//! The Experience Engine meets the same path from the far side, and its half is now demonstrable from a shell:
//! a frame paints state an application's own command wrote, and a body's write repaints the rows whose value
//! moved rather than the whole unit — the sequence `tests/cli.rs` drives as `uar run … add_stock` and then
//! `uar ui … --view counter`. Since 8G the frame is also an input: `uar ui … --press sell` resolves the button to
//! the operation its declaration names, runs it through the transaction path `run` uses, and paints the answer from
//! the version that commit reached — so a business act can be completed, journalled and watched to move in one
//! command, and the frame still evaluates nothing of its own.
//! It still paints **one frame per process** — no event loop,
//! no keyboard, no focus that outlives the invocation. That is not a shortfall but the promise
//! [`memory::Region::Experience`] already made: presentation state is derived, so
//! a [`Site`](crate::experience::Site) lives in a process and dies with it, which is why nothing in
//! `src/experience/` has an `encode` method either.
//!
//! ## Safety — each guarantee, the code that states it, the test that fires it
//!
//! Everything below is a promise this build keeps and a caller can be refused under. *Code* is the diagnostic a
//! refusal reports, *test* is the function that makes an engine actually refuse, and *file* is where that test
//! lives. The audit sits here rather than in each engine's own doc because a guarantee nothing tests is a
//! guarantee nobody keeps: `tests/compile.rs`'s `every_reserved_code_is_triggered_or_explained` already fails the
//! build when a code exists that nothing reports, and this table is the same claim read by a person instead of by
//! a test — including the rows 8F added, which are the only ones about destroying something.
//!
//! | Guarantee | Code | Test | File |
//! |---|---|---|---|
//! | A capability gates an operation, and holding nothing is the ordinary case | `UAR012` | `every_reserved_runtime_code_fires_from_a_call`, `a_caller_holding_nothing_is_refused_by_the_plan_and_that_exit_is_one` | `tests/execution.rs`, `tests/cli.rs` |
//! | A required argument is absent rather than defaulted | `UAR010` | `a_missing_argument_is_the_engines_refusal_and_not_the_command_lines` | `tests/cli.rs` |
//! | An argument is read at its declared type, before anything runs | `UAR011` | `an_argument_is_read_at_its_declared_type_and_a_grammar_mistake_never_reaches_the_engine` | `tests/cli.rs` |
//! | A guard is the caller's own claim, and a false one refuses the call | `UAR013` | `every_reserved_runtime_code_fires_from_a_call` | `tests/execution.rs` |
//! | A constraint is the application's rule, verified against the state the call would leave | `UAR018` | `every_reserved_runtime_code_fires_from_a_call` | `tests/execution.rs` |
//! | A write outside the declared footprint is refused as it would happen | `UAR017` | `every_reserved_runtime_code_fires_from_a_call` | `tests/execution.rs` |
//! | …and the same claim is refused at compile time, now that an operation states a body | `UAR506`, `UAR507` | `every_rejection_code_has_a_trigger` | `tests/compile.rs` |
//! | Steps, nesting and rows are counted and stopped, never sampled | `UAR001`–`UAR003` | `each_budget_stops_the_work_it_bounds`, `a_budget_given_on_the_command_line_bounds_the_real_call` | `tests/execution.rs`, `tests/cli.rs` |
//! | One write's reach is bounded, and an over-wide closure is reported instead of skipped | `UAR060` | `the_dependency_band_reports_only_dependency_truth` | `tests/dependency.rs` |
//! | A panic inside the runtime fails one call rather than the process | `UAR020` | `a_panicking_store_fails_one_call_instead_of_the_process` | `tests/execution.rs` |
//! | Two writers on one log are detected, and the loser learns it lost | `UAR050`, `UAR051` | `two_uncoordinated_writers_are_detected_rather_than_interleaved`, `every_reserved_transaction_code_fires_from_a_decision_and_no_other_engine_reports_it` | `tests/memory.rs`, `tests/transaction.rs` |
//! | **One directory has one writer, this process included, and a reader never waits for one** | `UAR047` for an admission carried from another directory; waiting for the slot is never a refusal | `one_directory_has_one_writer_slot_whatever_handle_arrived_at_it`, `a_second_handles_append_waits_for_the_held_slot_instead_of_interleaving`, `a_reader_beside_a_writing_thread_believes_whole_frames_and_changes_nothing`, `two_directories_have_two_queues_and_neither_waits_for_the_other` | `tests/memory.rs` |
//! | A property the definition declared unique has one holder, across the whole working graph | `UAR056`, with `UAR308` refusing a unique relationship attribute at compile time | `two_independently_opened_handles_claiming_one_unique_value_leave_one_holder`, `two_handles_racing_for_one_unique_value_are_serialised_by_the_slot`, `a_clash_names_the_two_holders_in_identity_order`, `the_three_uniqueness_refusals_say_which_rule_was_broken` | `tests/transaction.rs`, `src/memory/schema.rs`, `tests/compile.rs` |
//! | A request the log answered is answered again, and one key cannot mean two calls | `UAR055` | `a_keyed_request_is_written_once_and_answered_from_the_log_after`, `one_key_handed_two_requests_is_refused_before_anything_runs` | `tests/cli.rs` |
//! | A store that cannot be believed is reported and never rewritten | `UAR030`–`UAR045`, with the report's own `nothing was repaired` | `a_store_from_another_application_is_refused_by_both_commands`, `every_reserved_memory_code_fires_from_a_store_operation` | `tests/cli.rs`, `tests/memory.rs` |
//! | A directory is decided before a single record is interpreted, in one word | `UAR034`, `UAR035`, `UAR080`–`UAR083` | `one_directory_gets_one_word_from_the_three_commands_that_touch_it`, `a_verdict_refuses_before_a_record_is_interpreted`, `the_lifecycle_band_fires_only_from_lifecycles_own_decision` | `tests/lifecycle.rs` |
//! | A store crosses a schema version only along a declared, walkable step | `UAR035`, and one [`Record::Upgraded`](crate::memory::Record::Upgraded) in the log | `a_declared_step_carries_a_store_and_says_so`, `a_declared_step_that_cannot_be_walked_refuses_and_costs_the_state_nothing` | `tests/lifecycle.rs` |
//! | **A store is destroyed only by a confirmation naming its own application** | `UAR034` for a wrong name, `UAR030` for a store that cannot be identified | `a_store_yields_only_to_a_confirmation_naming_its_own_application`, `a_store_is_erased_only_by_a_confirmation_naming_its_own_application`, `the_command_line_neither_prunes_nor_deletes_by_itself` | `tests/cli.rs`, `tests/lifecycle.rs`, `src/lifecycle/safety.rs` |
//! | **A recovery point survives every pruning ask, and the log survives the pruning** | none — an ask below the floor is clamped and *reported* as clamped | `retention_holds_its_floor_and_a_key_outlives_every_frame_around_it`, `retention_is_reported_by_the_command_that_applies_it` | `tests/memory.rs`, `tests/cli.rs` |
//! | **A session ends by verifying and checkpointing, and being closed politely is never what makes a store recoverable** | none — `shutdown_required: false` is the claim, printed beside every verdict | `a_press_writes_only_through_a_commit`, `a_closed_session_says_what_a_second_process_audits`, `a_store_that_was_never_closed_reopens_as_one_that_was` | `tests/cli.rs`, `tests/lifecycle.rs`, `src/lifecycle/shutdown.rs` |
//! | The line between a mistake in the command and a verdict on the application | exits `0`, `1`, `2` | `the_exit_code_alone_distinguishes_the_three_outcomes`, `a_command_line_that_cannot_run_says_so_and_writes_nothing_to_stdout`, `run_options_are_refused_for_the_commands_that_only_report_on_a_definition` | `tests/cli.rs` |
//!
//! The four destructive acts are deliberately not one mechanism, and [`lifecycle::safety`] holds the table that
//! says why: erasing an instance and removing a relationship are *business* acts, authorized by a declared
//! operation, its capability and its footprint, and needing no confirmation because the application meant them;
//! erasing a store is external to every application and so is authorized by a human typing `--confirm`, and one
//! name only; and destroying persisted history is not offered at all, because the journal is append-only and
//! `erase` is the only deletion in this build. `--confirm` is not a capability — a definition that could
//! authorize the destruction of its own store would make the compiler the only thing checking it.
//!
//! The gap that used to sit here is closed. Two writers used to be *detected* after the fact, by the version each
//! believed, and not prevented; now [`Store::create`](crate::memory::Store::create) and
//! [`Store::open`](crate::memory::Store::open) hold an operating-system claim on the directory for their whole
//! lifetime ([`memory::lock`]), so the second process is refused
//! [`UAR047`](crate::diagnostic::code::MEM_STORE_LOCKED) before its write set exists, and the losing work is never
//! started. What remains after-the-fact is the version chain, and it now has a different job: it catches the writers
//! a sharing mode cannot see — a person editing `state.uamj`, a build that opens the journal without asking here,
//! a network share whose server decides sharing.
//!
//! Two handles in *this* process are the case a claim cannot decide, because a [`Store`](crate::memory::Store) is
//! `Clone` and a second exclusive claim on one directory is counted rather than refused. Each directory therefore
//! carries one writer slot ([`memory::lock`]), and a commit holds it across its whole decision — the probe, the
//! verdict, the uniqueness scan over the working graph and the append including its `sync_all` — so a second writer
//! waits for the first to finish and is then refused by the log rather than interleaving with it. A held admission
//! also cannot be detached from the directory's coordinator, since it keeps the registry entry alive. Readers ask
//! for no slot at all: a journal is believed a whole frame at a time, so a read landing beside an append sees
//! either that frame or a torn tail it reports and leaves standing rather than repairing.
//!
//! Everything else this milestone set out to build is reached from a
//! command that needs it — including [`lifecycle::shutdown::shutdown`], which since 8G ends a press's session and
//! prints the `closed` line rather than being a module with tests and no caller.
//!
//! What was deliberately *not* built is a shorter list than what was, and every omission is recorded beside the
//! code that could have made it: no event loop, no keyboard and no focus surviving an invocation, because
//! [`memory::Region::Experience`] is `Rebuilt`; no `MEM.DROP` or `GR.UNLINK` stated by any definition in this
//! repository, though the lowering, both machines and `tests/execution.rs` run them; one migration step per run, and
//! no chain of storage formats to walk — a directory written under another
//! [`STORE_FORMAT`](crate::memory::STORE_FORMAT) is refused
//! [`UAR080`](crate::diagnostic::code::LIF_FORMAT_UNMIGRATABLE) rather than interpreted by a reader that is not
//! there; and no way to destroy a store without a person typing the name the header gives it.

pub mod cli;
pub mod compiler;
pub mod definition;
pub mod dependency;
pub mod diagnostic;
pub mod execution;
pub mod experience;
pub mod identity;
pub mod lifecycle;
pub mod memory;
pub mod transaction;
pub mod value;

/// One line of truth about how far the implementation actually reaches. Kept as a constant
/// so that documentation and the `--version` output cannot drift apart.
pub const STATUS: &str = "milestone 8/8: identity, types, IR, parser, semantic validation, an optimizing compiler, execution image, UAR-ISA interpreter and typed bytecode VM with counted limits and per-call recovery, a durable Memory Engine, a Transaction Engine, a Dependency Engine, an Experience Engine and a Lifecycle and Safety Engine: recomputation is driven by the instances a write reached rather than the ones a call happened to read, a binding repaints the rows a write reached and a frame is laid out from element identity rather than position, a cached derived answer dies when the cells it was read from move, and neither a derived answer nor any presentation state survives an open. An operation states a body — its own statements create, fill, link, branch, refuse and return — so `uar run --state` writes the state a frame paints rather than a coordinator staging a write set across the Host boundary for a plan that could not. One directory gets one verdict before a record is interpreted, a declared migration carries a store across a schema step in one transaction, `--key` makes a replayed request answer from the file instead of running twice, `uar memory` prints the chain of beliefs a log holds and prunes it to a stated floor, `uar ui` paints one view of a store as one frame and presses a button through the same transaction path a command uses, a pressed session closes by verifying and checkpointing what the log already proves, and `uar erase --confirm <app>` is the only thing in this build that destroys a store. `--max-impact` bounds how far one write may reach, and `tests/performance.rs` counts what every phase costs rather than timing it.";

/// UAR representation format version this build emits and accepts.
///
/// `uar-ir/2` because the representation gained declaration kinds this build used not to know about: an
/// operation's [`body`](crate::definition::statement::Body) and the [`Migration`] steps an author declares. Both are
/// *absentable* — a document that states neither lowers to exactly what `uar-ir/1` produced — so the bump records
/// that an IR read by a build claiming `1` cannot have carried either, rather than that any existing definition
/// changed meaning. Nothing persisted under a format string is rewritten by it: a store's bytes are governed by
/// [`STORE_FORMAT`](crate::memory::STORE_FORMAT), and an image by its own app-and-version check.
///
/// [`Migration`]: crate::definition::migration::Migration
pub const IR_FORMAT: &str = "uar-ir/2";

use std::path::Path;

use crate::compiler::image::{ExecutionImage, Options};
use crate::definition::ir::ApplicationIr;
use crate::diagnostic::{Diagnostics, Failure};

/// What the whole compiler produces: the contract and its executable form.
///
/// Both halves are kept together because an image is only meaningful against the representation it
/// was built from — the operands are [`identity::SymbolId`]s of that exact definition. A runtime
/// loading an image without its IR would have nothing to check the image's app id and version
/// against, which is precisely the accident the artifact type exists to prevent.
#[derive(Clone, Debug)]
pub struct Artifact {
    pub ir: ApplicationIr,
    pub image: ExecutionImage,
}

/// Compile a surface document into a validated IR.
///
/// This is the milestone 1 contract, kept deliberately: an IR is printable and inspectable even when
/// the definition was rejected, so `uar dump` can show an author what their file meant before saying
/// why it cannot run. Use [`build`] when the execution image is wanted too.
///
/// Warnings alone do not cause an error here, but they are *not* discarded: use
/// [`compile_verbose`] when the caller must show them.
pub fn compile(source: &str) -> Result<ApplicationIr, Failure> {
    let (ir, diagnostics) = compile_verbose(source);
    match ir {
        Some(ir) => diagnostics.into_result(ir),
        None => Err(Failure(diagnostics)),
    }
}

/// Compile and hand back every diagnostic that was produced, including the warnings that did
/// not block acceptance. A command line tool needs this: reporting only the failure set would
/// hide the `UAR501 unprotected operation` warnings from the author whose file *did* compile.
pub fn compile_verbose(source: &str) -> (Option<ApplicationIr>, Diagnostics) {
    let outcome = pipeline(source);
    (outcome.ir, outcome.diagnostics)
}

/// Run the full pipeline, up to and including the execution image.
pub fn build(source: &str) -> Result<Artifact, Failure> {
    let (artifact, diagnostics) = build_verbose(source);
    match artifact {
        Some(artifact) => diagnostics.into_result(artifact),
        None => Err(Failure(diagnostics)),
    }
}

/// [`build`], with the diagnostics kept. The image is absent whenever the definition was rejected —
/// not because the later passes were unwilling, but because a plan built on an unvalidated assumption
/// is a crash scheduled against live state instead of a compile error.
pub fn build_verbose(source: &str) -> (Option<Artifact>, Diagnostics) {
    let outcome = pipeline(source);
    (outcome.artifact, outcome.diagnostics)
}

/// One run of the pipeline, before anyone decides what to do with it.
///
/// The two halves have different survival conditions, which is why they are separate fields rather
/// than one `Option<Artifact>`: an IR survives any amount of semantic error, because showing an author
/// what the compiler *thought* they wrote is the whole point of `uar dump`. An artifact may not survive
/// one, because it is what gets executed.
#[derive(Debug)]
pub struct Outcome {
    pub ir: Option<ApplicationIr>,
    pub artifact: Option<Artifact>,
    pub diagnostics: Diagnostics,
}

/// Run the whole compiler: lower, check, order, image. Returns everything, in one pass.
///
/// A caller wanting only one projection should still use this rather than re-run the pipeline twice:
/// two runs over the same bytes are guaranteed to agree, but a program that compiles the same file
/// twice and shows different halves of it has given its user two definitions to compare.
pub fn pipeline(source: &str) -> Outcome {
    pipeline_with(source, &Options::default())
}

/// [`pipeline`], with the image stage's options stated.
///
/// One option exists today, and it exists so that a claim can be tested rather than asserted: the optimizer must
/// not change what a call answers, and the only way to show that is to build the unoptimized artifact from the
/// same bytes and compare the two reports. `uar run --no-optimize` reaches this function.
pub fn pipeline_with(source: &str, options: &Options) -> Outcome {
    let mut diagnostics = Diagnostics::new();
    let ir = compiler::lower::build(source, &mut diagnostics);
    if ir.is_none() && diagnostics.is_empty() {
        // Structural failure with nothing recorded: say so rather than reporting success with
        // no application. An IR that was never constructed cannot be semantically checked.
        diagnostics.error(
            diagnostic::code::SURFACE_MALFORMED,
            diagnostic::Loc::Whole,
            "definition produced no application",
        );
    }
    let mut artifact = None;
    if let Some(ir) = &ir {
        let analysis = compiler::check::check(ir, &mut diagnostics);
        // Dependency analysis and image generation read what the checker proved. If the checker
        // refused the definition, what it proved is not trustworthy, and compiling further would
        // turn one honest error into a list of invented ones.
        if !diagnostics.has_errors() {
            let image = ExecutionImage::build(ir, &analysis, options, &mut diagnostics);
            // Ordering is decided while the image is built, so this is the first moment a cycle can be
            // known. An image with no entries would still be a loadable artifact that quietly does
            // nothing, which is worse than no artifact at all.
            if !diagnostics.has_errors() {
                artifact = Some(Artifact {
                    ir: ir.clone(),
                    image,
                });
            }
        }
    }
    diagnostics.finish();
    Outcome {
        ir,
        artifact,
        diagnostics,
    }
}

/// Convenience for tools: read a document from disk.
pub fn compile_file(path: impl AsRef<Path>) -> std::io::Result<Result<ApplicationIr, Failure>> {
    let text = std::fs::read_to_string(path)?;
    Ok(compile(&text))
}
