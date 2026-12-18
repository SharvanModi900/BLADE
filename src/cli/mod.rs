//! The `uar` command line: the one process that compiles a definition, shows what it became, and runs it.
//!
//! The commands answer different questions, which is why they are commands and not flags on one of them:
//! `compile` asks "is this activatable?", `dump` asks "what did it become?", `image` asks "what will
//! happen, in what order?", `run` asks "what does this operation actually answer?", `info` asks
//! "how big is it?" and `erase` asks the only question of the five that cannot be taken back: "should this
//! directory stop existing?".
//!
//! `run` lives in its own submodule (`run`) because it is the first command with something to report
//! *after* the compiler has finished: typed arguments, a chosen machine, budgets, capabilities, and the
//! difference between a call that happened and one that was refused.
//!
//! Since milestone 5 it is also the transaction coordinator, which is the right place for that job: no
//! instruction inside an activation may decide durability, so the process that owns the activation opens the
//! window over the store, hands the call's transcript to it as a read set, and then reports which of four
//! things happened: a commit, a refusal that appended nothing, a write set discarded because the call itself
//! failed, or nothing to write.
//!
//! Milestone 6 did not make that five. A dependency failure — an answer whose basis moved, a write set whose
//! closure the budget refuses — is a *call* that was refused or a report about one, not a new thing a write set can
//! become: the durability of the records a call staged is exactly as expressible as it was. So the four outcomes
//! stand, and the Reactive region's news travels inside the report of the one they landed in.
//!
//! Milestone 8 did make it five, and by adding a case rather than re-describing an old one: a request the log has
//! already answered never activates, so it stages no write set for any of the four to happen to. Its report says
//! `replayed`, prints the answer the journal holds, and shows a version and a byte count that did not move — which
//! is the whole of the idempotency promise, told by a file rather than by a process that happens to remember.
//!
//! `memory` is the second command with something to report after the compiler has finished, and it is a
//! command rather than a flag on `run` because it answers a question no call can answer: what is in the
//! directory *now*, read back from the file rather than from the memory of the process that wrote it. The two
//! commands share the option that names the store, and disagree about whether one is required.
//!
//! `ui` is the third, and the reason it is not `run --paint` is the same one: it answers a question about a view
//! and a directory rather than about a call. It is also the only command that depends downward on the Experience
//! Engine instead of on the machine that produced the answers, which is the one new edge milestone 7 adds to the
//! dependency direction: `cli → experience → execution`. A frame is composed from element identity and printed,
//! and nothing in this directory formats a cell or measures a column itself.
//!
//! # What this directory no longer decides
//!
//! Until milestone 8's 8D phase, the command line owned the answer to *what is this directory, relative to this
//! definition*: it built the store header itself, knew the storage format number, and asked the store's four
//! questions in an order of its own — twice over, once in `run` and once in `ui`, with a third partial copy in
//! `memory`. That decision now belongs to [`lifecycle`](crate::lifecycle), and this directory only reports what
//! it was told. The proof is mechanical: no file here carries the storage format constant, every state-touching
//! command reaches one verdict vocabulary (`fresh`, `current`, `migrated`, `refused`), and a refusal that stops a
//! command carries the same word a report would have printed — which is why `CliError` holds a lifecycle block
//! at all.
//!
//! # Exit codes
//!
//! These are part of the interface, because scripts and CI are the consumers:
//!
//! * `0` the definition was accepted, or the call executed (`run` reports a refusal as `1`),
//! * `1` the definition was rejected, or a call was refused — the diagnostics on stderr are the answer,
//! * `2` the command itself could not run: bad arguments, unreadable file.
//!
//! For `run` the line between `1` and `2` is drawn at activation: anything the CLI can decide from the
//! declaration alone (an unknown operation, an argument that is not typed as its declaration requires) is a
//! mistake in the *invocation* and exits `2`, while anything the engine decided while running is a verdict
//! on the application and exits `1`.
//!
//! # Why output is not formatted for humans only
//!
//! `--json` exists so that an editor or a future AI reasoning layer can read diagnostics
//! without parsing English. A definition format that can only be inspected by a human cannot be
//! tool-checked, and tool-checking is what keeps a unified application honest.
//!
//! In `--json` mode stdout carries **exactly one** JSON document per invocation, including for
//! a bad command line. Emitting a diagnostics document and then a verdict document would make
//! stdout a stream rather than a file, and no consumer could parse it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod erase;
mod memory;
mod run;
mod ui;

use crate::cli::run::Invocation;
use crate::diagnostic::{Diagnostics, Severity};
use crate::lifecycle::{Failure, SnapshotPolicy};

const USAGE: &str = "\
uar - Unified Application Runtime

USAGE:
    uar <COMMAND> [OPTIONS] <FILE> [ARGS]

COMMANDS:
    compile <file>     parse and validate a definition; exit 0 only if activatable
    dump    <file>     print the canonical UAR-IR dump (identity for every concept)
    image   <file>     print the compiled execution image: plan order, then instructions
    info    <file>     print what the definition declares, as counts
    status             print how far this build's implementation actually reaches
    help               show this text

    run <file> <operation> [name=value...]
                       activate the compiled image and execute one operation. Without
                       `--state` the state starts empty and dies with the process; with it
                       the call runs inside a transaction over a journaled store, and its
                       records commit only if the log still holds the version the call read
                       from. Losing that race is exit 1, reported as a refused write set
                       with the code that refused it and whether asking again can help.
                       Arguments are read at their declared types, so `price=9.99` is a
                       decimal(2) and `price=9.999` is refused before anything runs. Without
                       `--as` the caller holds no capability and a gated operation refuses it.
                       `--key <text>` on an idempotent command asks the log whether this request
                       has already been answered: if it has, the call does not run and its stored
                       answer is printed instead, having cost no version and written no byte.

    memory <file> --state <dir> [--keep <n>]
                       report and verify a store: its version, the transactions on its log
                       and what each one believed it read from, what recovery had to do, and
                       the state the file actually produces. `--keep <n>` also prunes the
                       directory's checkpoints, through the Lifecycle Engine's retention
                       policy and never below the floor of two that leaves a fallback to
                       recover to; the report says how many went.

    erase --state <dir> --confirm <app>
                       destroy one store: its journal and its checkpoints, and nothing else
                       in the directory. No definition file is read, because the only fact
                       wanted is which application the header claims. A `--confirm` that is
                       not that application's name refuses with exit 1 and costs no byte, and
                       so does a directory whose header cannot be read - a store that cannot
                       be identified is not this command's to delete. This is the only path in
                       this build that removes a store, and no flag truncates a log: the
                       journal is append-only, so history is kept until a store is destroyed.

    ui <file> --state <dir> --view <name> [--select <n>] [--width <n>]
            [--press <element> [--arg name=value...] [--as <cap>...]] [--diff <dir>]
                       paint one frame of one view from a store that already exists. The
                       frame is laid out from element identity, in the shape the view's kind
                       declares, and the store is opened read-only: a frame changes nothing.
                       One frame per process - there is no event loop, no keyboard and no
                       selection that outlives the invocation. `--diff <dir>` paints the same
                       view from a second store, treats it as the later frame and prints the
                       lines that moved: exit 0 when nothing did, 1 when something did.
                       `--press <element>` is the exception that changes a state, and only by
                       invoking the operation the button declares: the store opens for an
                       activation, the call runs through the same transaction path `run` uses,
                       and the frame is then painted from the committed version in this same
                       process. A word naming a heading, a field or no element at all is
                       refused by name (exit 2); a capability or constraint that refuses the
                       operation exits 1 with the frame of the unchanged state beside it. The
                       frame stays the whole of stdout - the press is reported on stderr, and
                       in the document's `press` block. `--press` and `--diff` are refused
                       together, because a press makes `--state` the later frame.
                       A press is also the one session this command closes: once the frame is
                       painted, the log is verified and checkpointed and a `closed` line reports
                       what the file holds. That checkpoint only buys the next process a shorter
                       replay - a store nobody closed politely reopens to the same version as one
                       everybody did, and no recovery depends on being asked.

OPTIONS:
    --json             emit exactly one JSON document on stdout instead of text
    -V, --version      print version information

    --state <dir>      the directory holding this application's state (`run`, `memory`, `ui`,
                       `erase`).
                       The Lifecycle Engine decides what that directory is before anything runs,
                       and every report prints the word: `fresh` (this command initialized it),
                       `current` (this build, this definition, this schema), `migrated` (carried
                       across a declared migration) or `refused`, which stops the command with
                       the code that refused it. `run` initializes a directory with no journal;
                       `memory` and `ui` refuse one rather than certify an empty answer, and
                       `erase` refuses one because it has nothing to destroy.

    Run options, refused for any other command:
    --engine <name>    interpreter | bytecode (default: interpreter)
    --max-steps <n>    instructions the activation may retire
    --max-depth <n>    how far one read may nest into another derivation
    --max-rows <n>     largest set the call may materialise
    --max-impact <n>   largest derived answer a single write may reach
    --key <text>       this request's idempotency key: needs `--state`, and an operation
                       declaring `idempotent` with a mode of `command`

    --as <capability>  hold this capability for the call (repeatable). Means a plan, so it is
                       accepted by `run` and by `ui --press` and refused everywhere else -
                       including `ui` on its own, which invokes nothing

    Image options, refused for any other command:
    --no-optimize      build the artifact without the optimization pass, so that the same
                       definition can be run, or printed, both ways (`run`, `image`)

    Frame options, refused for any other command:
    --view <name>      the view to paint (required by `ui`)
    --select <n>       which shown row to stand on (default: the first)
    --width <n>        characters the frame must fit (default: 72)
    --diff <dir>       a second store to paint the same view from and compare against
    --press <element>  the button to invoke, by element name or identity path (`ui`)
    --arg name=value   an argument for the pressed button's operation (repeatable, `ui`)

    Destructive and maintenance options, each refused for any other command:
    --confirm <app>    the application whose store `erase` is being told to destroy (required
                       by `erase`, and the name must be the one the header states)
    --keep <n>         how many checkpoints `memory` retains (floor: two)

OUTPUT:
    diagnostics go to stderr; stdout carries only the requested data or verdict

EXIT CODES:
    0  accepted        1  rejected        2  command could not run

    A call that ran and was then refused by the log exits 1, not 2: the command line was
    correct, and what failed was making the answer outlive the process. Read the report's
    `memory.written.code` and `memory.written.retry` to tell a lost race from a file that
    must not be written to again.

    A call the Dependency Engine stopped also exits 1, under its own band: UAR060 when the closure of a write
    set needs more recomputation than --max-impact allows, UAR061 when a plan asks for work its own graph has
    not ordered. Neither is a fifth durability outcome; the write set was refused, which is already one of the
    four.
";

/// What the process should report to the OS.
enum Code {
    Ok,
    Rejected,
    CannotRun,
}

impl Code {
    fn into_exit_code(self) -> ExitCode {
        match self {
            Code::Ok => ExitCode::SUCCESS,
            Code::Rejected => ExitCode::FAILURE,
            Code::CannotRun => ExitCode::from(2),
        }
    }
}

/// The command could not run at all. `json` is carried so that the one-document contract holds
/// even when the arguments themselves are wrong.
///
/// `lifecycle` is `Some` for exactly one kind of failure: the command line named a store this build refuses to
/// bring up. That refusal *is* a verdict, and the whole point of making startup one engine's decision is lost if
/// the vocabulary vanishes the moment a verdict stops the command — so the word travels with the error and
/// [`run_from_env`] prints it in the block a report would have printed.
pub(super) struct CliError {
    json: bool,
    message: String,
    lifecycle: Option<serde_json::Value>,
}

impl CliError {
    fn new(json: bool, message: impl Into<String>) -> Self {
        CliError {
            json,
            message: message.into(),
            lifecycle: None,
        }
    }

    /// A command that could not run because a startup verdict refused it.
    fn refused(json: bool, message: impl Into<String>, failure: &Failure) -> Self {
        CliError {
            json,
            message: message.into(),
            lifecycle: Some(refused_json(failure)),
        }
    }
}

/// A store the command line named and cannot be brought up under, said once for every command that names one.
///
/// Exit `2` rather than `1`: nothing executed, so there is no verdict about the application to report. What is
/// wrong is the pairing of `--state` with this definition, which is a mistake in the command.
///
/// `run` and `ui` meet exactly the same directory and have to say the same thing about it: two sentences for one
/// failure is how a caller learns the tool disagrees with itself. Since 8D the failure arrives from the Lifecycle
/// Engine rather than from whichever store call happened to fail, so the refusing code travels with the sentence
/// instead of being paraphrased out of it.
pub(super) fn unusable(json: bool, dir: &Path, failure: &Failure) -> CliError {
    CliError::refused(
        json,
        format!("'{}' holds no usable store: {failure}", dir.display()),
        failure,
    )
}

/// What this build agrees to pay to undo an activation, as data.
///
/// Printed beside every verdict because it is not a property of the call: a report saying `current` while hiding
/// that a trapped activation restores a *clone* of the committed graph would be omitting the one part of the cost
/// a caller cannot see in a version number. `tests/performance.rs` measures the undo it describes — the largest test
/// write set aborted, and the digest proving the state that came back is the state that was committed.
fn snapshot_json(policy: SnapshotPolicy) -> serde_json::Value {
    serde_json::json!({
        "on_abort": if policy.clone_on_abort { "clone" } else { "undo" },
        "checkpoints": policy.keep_checkpoints,
        "shutdown_required": policy.shutdown_required,
    })
}

/// The startup verdict, in the one block every state-touching command prints.
pub(super) fn lifecycle_json(word: &str, policy: SnapshotPolicy) -> serde_json::Value {
    serde_json::json!({ "verdict": word, "snapshot": snapshot_json(policy) })
}

/// A verdict that stopped a command before any store existed: the same `verdict` key, with the code that refused
/// beside it, so a consumer branches on one shape rather than on whether the report got as far as a store.
pub(super) fn refused_json(failure: &Failure) -> serde_json::Value {
    let said = failure.diagnostic();
    serde_json::json!({
        "verdict": "refused",
        "code": said.code,
        "location": said.location.to_string(),
        "detail": said.message,
        "help": said.hint,
    })
}

/// The same verdict as one line, in the column layout the rest of a report uses.
pub(super) fn lifecycle_line(word: &str, policy: SnapshotPolicy) -> String {
    format!(
        "  lifecycle  {word}  (abort restores {}, {} checkpoint(s) kept, orderly shutdown required: {})",
        if policy.clone_on_abort {
            "a clone"
        } else {
            "an undo log"
        },
        policy.keep_checkpoints,
        policy.shutdown_required,
    )
}

/// Entry point for the `uar` executable. Lives here so the binary is a one-line shim and the whole
/// command line stays testable from inside the crate.
pub fn run_from_env() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code.into_exit_code(),
        Err(failure) => {
            if failure.json {
                emit(serde_json::json!({
                    "accepted": false,
                    "error": failure.message,
                    // `null` when the command line was wrong for a reason no store was involved in. Kept as a
                    // key rather than dropped so that one document shape covers both, which is what lets a script
                    // read the verdict vocabulary without first guessing at the build it is talking to.
                    "lifecycle": failure.lifecycle,
                }));
            } else {
                let _ = writeln!(std::io::stderr(), "uar: {}", failure.message);
            }
            Code::CannotRun.into_exit_code()
        }
    }
}

/// Run one command line. Options are collected in a pass of their own before anything is acted
/// on, because `uar -V --json` has to mean the same as `uar --json -V`: an option whose effect
/// depended on its position would make scripts depend on argument order for no reason.
fn run(args: &[String]) -> Result<Code, CliError> {
    let mut json = false;
    let mut help = false;
    let mut version = false;
    // The optimizer runs unless asked not to. Held as a flag rather than as a `bool` decided at parse time so
    // that a caller who gives `--no-optimize` to a command with no image still gets the refusal below.
    let mut optimize = true;
    let mut unknown: Option<&str> = None;
    let mut missing: Option<&str> = None;
    let mut positional: Vec<&str> = Vec::new();
    // Kept as text until the command is known: `run` is the only command with execution options, and a
    // malformed budget reported by `uar compile` would be a complaint about an option it ignores.
    let mut engine: Option<&str> = None;
    let mut capabilities: Vec<&str> = Vec::new();
    let mut max_steps: Option<&str> = None;
    let mut max_depth: Option<&str> = None;
    let mut max_rows: Option<&str> = None;
    let mut max_impact: Option<&str> = None;
    let mut key: Option<&str> = None;
    let mut state_dir: Option<&str> = None;
    // `ui`'s own four. Held as text for the same reason the run budgets are: the refusal for `--width wide`
    // has to quote what the caller typed, and it is only a mistake once a command has been chosen.
    let mut view: Option<&str> = None;
    let mut select: Option<&str> = None;
    let mut width: Option<&str> = None;
    let mut diff_dir: Option<&str> = None;
    // 8G's two: the element to press, and the arguments its operation binds. `--arg` repeats like `--as`, and
    // stays text for the same reason as everything else here — the refusal quotes what was typed.
    let mut press: Option<&str> = None;
    let mut pressed_args: Vec<&str> = Vec::new();
    // `erase`'s confirmation and `memory`'s retention ask, held as text for the same reason as the rest: a refusal
    // has to quote what the caller typed, and `--keep nine` is only a mistake once a command owns the option.
    let mut confirm: Option<&str> = None;
    let mut keep: Option<&str> = None;

    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        index += 1;
        match arg {
            "--json" => json = true,
            "--no-optimize" => optimize = false,
            "-h" | "--help" => help = true,
            "-V" | "--version" => version = true,
            "--as" | "--engine" | "--max-steps" | "--max-depth" | "--max-rows" | "--max-impact"
            | "--key" | "--state" | "--view" | "--select" | "--width" | "--diff" | "--confirm"
            | "--keep" | "--press" | "--arg" => {
                // A value-taking option consumes the next argument, so that a limit is never mistaken
                // for a positional. An option that gets no value is recorded and reported after the pass,
                // because `--json` later in the line still has to reach the one-document contract.
                match args.get(index).filter(|next| !next.starts_with('-')) {
                    Some(next) => {
                        index += 1;
                        match arg {
                            "--as" => capabilities.push(next.as_str()),
                            "--engine" => engine = Some(next.as_str()),
                            "--max-steps" => max_steps = Some(next.as_str()),
                            "--max-depth" => max_depth = Some(next.as_str()),
                            "--max-rows" => max_rows = Some(next.as_str()),
                            "--max-impact" => max_impact = Some(next.as_str()),
                            "--key" => key = Some(next.as_str()),
                            "--view" => view = Some(next.as_str()),
                            "--select" => select = Some(next.as_str()),
                            "--width" => width = Some(next.as_str()),
                            "--diff" => diff_dir = Some(next.as_str()),
                            "--confirm" => confirm = Some(next.as_str()),
                            "--keep" => keep = Some(next.as_str()),
                            "--press" => press = Some(next.as_str()),
                            "--arg" => pressed_args.push(next.as_str()),
                            _ => state_dir = Some(next.as_str()),
                        }
                    }
                    None => missing = Some(missing.unwrap_or(arg)),
                }
            }
            other if other.starts_with('-') => unknown = Some(unknown.unwrap_or(other)),
            other => positional.push(other),
        }
    }

    if let Some(option) = unknown {
        return Err(CliError::new(
            json,
            format!("unknown option '{option}' (try `uar help`)"),
        ));
    }
    if let Some(option) = missing {
        return Err(CliError::new(
            json,
            format!("'{option}' was given without a value (try `uar help`)"),
        ));
    }
    if help {
        usage(json, true);
        return Ok(Code::Ok);
    }
    if version {
        if json {
            emit(status_json("version"));
        } else {
            println!("uar {}", env!("CARGO_PKG_VERSION"));
            println!("{}", crate::STATUS);
        }
        return Ok(Code::Ok);
    }

    let Some(command) = positional.first().copied() else {
        // Nothing was asked for. The one-document contract still holds, and the shape is the same
        // as any other failure so that a consumer has one field to check.
        if json {
            emit(serde_json::json!({
                "accepted": false,
                "error": "no command given",
                "usage": USAGE,
            }));
        } else {
            usage(false, false);
        }
        return Ok(Code::CannotRun);
    };
    // Checked before anything else about the command: an unknown word is a mistake about the tool, and
    // reporting a missing file or a misplaced option first would hide it. `help` and `status` belong to the
    // tool itself, so they are commands a caller may name.
    if !matches!(
        command,
        "compile"
            | "dump"
            | "info"
            | "image"
            | "run"
            | "memory"
            | "ui"
            | "erase"
            | "help"
            | "status"
    ) {
        return Err(CliError::new(
            json,
            format!("unknown command '{command}' (try `uar help`)"),
        ));
    }
    // An option that changes execution has no meaning for the commands that only report on a definition, or
    // for the two that report on the tool, and accepting one would let `uar compile --engine bytecode app.uar`
    // claim to have tested the VM. `USAGE` promises this for *any* other command, which is why it is checked
    // before `help` and `status` answer: a silently ignored option is the one mistake a caller cannot see.
    if command != "run"
        && (engine.is_some()
            || max_steps.is_some()
            || max_depth.is_some()
            || max_rows.is_some()
            || max_impact.is_some()
            || key.is_some())
    {
        return Err(CliError::new(
            json,
            "`--engine`, `--max-steps`, `--max-depth`, `--max-rows`, `--max-impact` and `--key` belong to \
             `uar run`",
        ));
    }
    // `--as` is the exception 8G made: a pressed button invokes an operation, and an operation asks for
    // capabilities. It is still refused for every command that runs no plan.
    if !capabilities.is_empty() && !matches!(command, "run" | "ui") {
        return Err(CliError::new(
            json,
            "`--as` belongs to `uar run` and to `uar ui --press`",
        ));
    }
    // A key is answered by the log, and a state that dies with the process has no log: without `--state` every
    // call would be fresh, which is the promise `--key` exists to keep and cannot keep here. Refused as a
    // mistake in the command rather than run and reported as a miss, because a caller who typed it meant the
    // guarantee and would read a replay of `false` as evidence that nothing had asked before.
    if key.is_some() && state_dir.is_none() {
        return Err(CliError::new(
            json,
            "`--key` needs `--state`: only a journaled store can remember that a request was answered",
        ));
    }
    // `--state` names a store, so only the three commands that touch one may be given it. `run` may go
    // without: an activation that does not persist is a legitimate thing to ask for. `memory` and `ui` may not,
    // and both say so below.
    if !matches!(command, "run" | "image") && !optimize {
        // `--no-optimize` only means something to a command that builds or runs an artifact. `uar compile
        // --no-optimize` would report on a definition the pass never touched, which is the same kind of lie as
        // accepting `--engine` for it.
        return Err(CliError::new(
            json,
            "`--no-optimize` belongs to `uar run` and `uar image`",
        ));
    }
    if !matches!(command, "run" | "memory" | "ui" | "erase") && state_dir.is_some() {
        return Err(CliError::new(
            json,
            "`--state` belongs to `uar run`, `uar memory`, `uar ui` and `uar erase`",
        ));
    }
    // `ui`'s four are its own, and the refusal is the same argument as the run options above: `uar run --view
    // counter` has no meaning, and accepting it would let a caller believe a frame was selected.
    if command != "ui"
        && (view.is_some()
            || select.is_some()
            || width.is_some()
            || diff_dir.is_some()
            || press.is_some()
            || !pressed_args.is_empty())
    {
        return Err(CliError::new(
            json,
            "`--view`, `--select`, `--width`, `--diff`, `--press` and `--arg` belong to `uar ui`",
        ));
    }
    // A frame that presses takes a caller and arguments; a frame that only paints consults neither. Refused here
    // rather than ignored, because `--as clerk` beside a paint would make an ordinary frame read as though a
    // permission had been weighed when the plan never asked.
    if command == "ui" && press.is_none() && (!capabilities.is_empty() || !pressed_args.is_empty())
    {
        return Err(CliError::new(
            json,
            "`--as` and `--arg` need `--press`: painting a frame invokes no operation",
        ));
    }
    // And the pair that would contradict the diff's own sentence. `--diff` promises `--state` is the *earlier*
    // frame; a press makes it the later one, so the two asks cannot share a command line and stay truthful.
    if press.is_some() && diff_dir.is_some() {
        return Err(CliError::new(
            json,
            "`--press` changes `--state`, which `--diff` treats as the earlier frame: press, then compare",
        ));
    }
    // `memory` is the opposite case: it reports on a store and has nothing else to report on.
    if command == "memory" && state_dir.is_none() {
        return Err(CliError::new(
            json,
            "`memory` needs a store: uar memory <file> --state <dir>",
        ));
    }
    // `ui` needs both halves of its question: which view, and which directory's rows it is showing. An empty
    // in-process state would answer with `no row to show`, which reads as the application's answer and is not.
    if command == "ui" && (state_dir.is_none() || view.is_none()) {
        return Err(CliError::new(
            json,
            "`ui` needs a store and a view: uar ui <file> --state <dir> --view <name>",
        ));
    }
    // `erase`'s whole authority is a typed name, so both halves of it are required before anything is decided:
    // which directory, and which application the caller means by it. A missing half is a mistake in the command
    // (exit 2); a name the header contradicts is a refusal, which `erase` reports as one (exit 1).
    if command == "erase" && (state_dir.is_none() || confirm.is_none()) {
        return Err(CliError::new(
            json,
            "`erase` needs a store and a confirmation: uar erase --state <dir> --confirm <app>",
        ));
    }
    // The other half of the same sentence: `erase` is the one command that reads no definition, so a file named
    // beside it is not an unused input but a mistake — and the mistake worth refusing loudly, because a caller who
    // typed the wrong command's shape at a destructive one may be standing at the wrong directory entirely.
    if command == "erase" && positional.len() > 1 {
        return Err(CliError::new(
            json,
            "`erase` reads no definition: uar erase --state <dir> --confirm <app>",
        ));
    }
    // The two options that change a directory rather than report on it belong to the commands allowed to change
    // one. Accepting `--confirm` for `run` would imply a call could destroy something, and `run` cannot: the worst
    // a refused activation costs is a write set that never reached the file.
    if command != "erase" && confirm.is_some() {
        return Err(CliError::new(
            json,
            "`--confirm` belongs to `uar erase`, the only command that destroys a store",
        ));
    }
    if command != "memory" && keep.is_some() {
        return Err(CliError::new(
            json,
            "`--keep` belongs to `uar memory`, the command that prunes checkpoints",
        ));
    }
    let keep = match keep {
        Some(text) => Some(text.parse::<usize>().map_err(|_| {
            CliError::new(
                json,
                format!("'--keep {text}' is not a number of checkpoints to keep"),
            )
        })?),
        None => None,
    };
    // Dispatched before any definition is read, because `erase` needs none: by the time a person wants to destroy
    // a store, the document that described it may already be gone, and the header states whose store it is anyway.
    if command == "erase" {
        let dir = state_dir.expect("`erase` was given a store directory above");
        let confirm = confirm.expect("`erase` was given a confirmation above");
        return erase::destroy(json, Path::new(dir), confirm);
    }
    if matches!(command, "help" | "status") {
        if command == "help" {
            usage(json, true);
        } else if json {
            emit(status_json(command));
        } else {
            println!("{}", crate::STATUS);
        }
        return Ok(Code::Ok);
    }

    let rest = &positional[1..];
    if rest.is_empty() {
        return Err(CliError::new(
            json,
            format!("`{command}` needs a definition file"),
        ));
    }
    // Only `run` has positionals past the file: the operation, then its arguments. For the reporting
    // commands a second one is a mistake, and ignoring it would silently answer about the wrong file.
    if command != "run" && rest.len() > 1 {
        return Err(CliError::new(json, "more than one input file was given"));
    }
    // Both commands need the same thing from the same definition: what the store must claim about where it
    // came from. Built once, here, so that `run` cannot write a header that `memory` then refuses.
    let store = state_dir.map(PathBuf::from);
    if command == "run" && rest.len() < 2 {
        return Err(CliError::new(
            json,
            "`run` needs an operation to execute: uar run <file> <operation> [name=value...]",
        ));
    }
    let path = PathBuf::from(rest[0]);
    let source = read(&path).map_err(|message| CliError::new(json, message))?;
    // One pipeline run, all projections. Compiling twice to answer `image` and `dump` separately
    // would let the two halves disagree about which definition they were describing.
    let crate::Outcome {
        ir,
        artifact,
        diagnostics,
    } = crate::pipeline_with(&source, &crate::compiler::image::Options { optimize });
    let rejected = diagnostics.has_errors();

    // Text mode puts diagnostics on stderr so that stdout stays a clean data stream for
    // `uar dump`. JSON mode folds them into the single document emitted below.
    if !json {
        let mut out = std::io::stderr().lock();
        for diagnostic in diagnostics.items() {
            let _ = writeln!(out, "{diagnostic}");
        }
    }
    let items = diagnostic_items(&diagnostics);
    let file_name = path.display().to_string();

    let Some(ir) = ir else {
        // Nothing to show: the document could not even be lowered into an IR.
        if json {
            emit(serde_json::json!({
                "command": command,
                "file": file_name,
                "accepted": !rejected,
                "diagnostics": items,
            }));
        } else {
            let counts = diagnostics_count(&diagnostics);
            println!(
                "{}: {} error(s), {} warning(s)",
                if rejected { "rejected" } else { "accepted" },
                counts["error"],
                counts["warning"]
            );
            if command == "run" {
                // A run never started, and saying so prevents the line above being read as the answer
                // to a call that was never made.
                println!("# nothing was executed: `run` needs a definition the compiler accepted");
            }
        }
        return Ok(if rejected { Code::Rejected } else { Code::Ok });
    };

    match command {
        "run" => {
            let call = Invocation {
                operation: rest[1],
                arguments: rest[2..].to_vec(),
                engine,
                capabilities,
                max_steps,
                max_depth,
                max_rows,
                max_impact,
                key,
                state: store.as_deref(),
            };
            let Some(artifact) = artifact else {
                // The checker refused the definition, so there is no image to activate and no answer to
                // report. The diagnostics printed above are the answer.
                if json {
                    emit(serde_json::json!({
                        "command": "run",
                        "file": file_name,
                        "app": ir.app.name,
                        "accepted": false,
                        "status": "not activated",
                        "reason": "the definition was not accepted",
                        "diagnostics": items,
                    }));
                } else {
                    println!("# nothing was executed: the definition was not accepted");
                }
                return Ok(Code::Rejected);
            };
            return run::execute(json, &file_name, artifact, call, &items);
        }
        "memory" => {
            // Unreachable by construction: the option is refused for every other command and required here.
            let dir = store.expect("`memory` was given a store directory above");
            return Ok(memory::report(
                json, &file_name, &dir, &ir, rejected, &items, keep,
            ));
        }
        "ui" => {
            // Also unreachable by construction: both required options are refused above, and a frame of a
            // definition the checker refused would be a picture of concepts that do not exist.
            let dir = store.expect("`ui` was given a store directory above");
            let name = view.expect("`ui` was given a view name above");
            let Some(artifact) = artifact else {
                if json {
                    emit(serde_json::json!({
                        "command": "ui",
                        "file": file_name,
                        "app": ir.app.name,
                        "accepted": false,
                        "status": "not painted",
                        "reason": "the definition was not accepted, so no view of it can be laid out",
                        "diagnostics": items,
                    }));
                } else {
                    println!("# no frame: the definition was not accepted");
                }
                return Ok(Code::Rejected);
            };
            let against = diff_dir.map(PathBuf::from);
            let frame = ui::View {
                state: &dir,
                name,
                select,
                width,
                against: against.as_deref(),
                press,
                arguments: pressed_args,
                capabilities,
            };
            return ui::show(json, &file_name, artifact, frame, &items);
        }
        "dump" => {
            let dump = ir.dump();
            if json {
                emit(serde_json::json!({
                    "command": "dump",
                    "file": file_name,
                    "app": ir.app.name,
                    "accepted": !rejected,
                    "dump": dump,
                    "diagnostics": items,
                }));
            } else {
                if rejected {
                    // A rejected definition can still have a dump, and showing it is how an author
                    // sees what the compiler *thought* they wrote. It is prefixed so a redirected
                    // file cannot be mistaken for an activatable IR.
                    println!("# dump of a rejected definition (not activatable)");
                }
                print!("{dump}");
            }
        }
        "image" => {
            let Some(artifact) = artifact.as_ref() else {
                // No image exists for a definition the checker refused, and pretending otherwise
                // would print an empty plan list where the answer is "nothing was compiled".
                if json {
                    emit(serde_json::json!({
                        "command": "image",
                        "file": file_name,
                        "app": ir.app.name,
                        "accepted": !rejected,
                        "image": serde_json::Value::Null,
                        "diagnostics": items,
                    }));
                } else {
                    println!("# no execution image: the definition was not accepted");
                }
                return Ok(Code::Rejected);
            };
            let dump = artifact.image.dump(&artifact.ir);
            if json {
                emit(serde_json::json!({
                    "command": "image",
                    "file": file_name,
                    "app": ir.app.name,
                    "version": ir.app.version.to_string(),
                    "format": crate::compiler::image::IMAGE_FORMAT,
                    "accepted": !rejected,
                    "entries": artifact.image.entries.len(),
                    "plans": artifact.image.plans.len(),
                    "steps": artifact.image.steps(),
                    // The pass's own report, so that `steps` can be read as a number the pass produced rather
                    // than as one the definition spelled out.
                    "optimize": {
                        "ran": artifact.image.optimized.ran,
                        "removed": artifact.image.optimized.removed,
                    },
                    "cycles": artifact.image.graph.cycles().len(),
                    "dump": dump,
                    "diagnostics": items,
                }));
            } else {
                print!("{dump}");
            }
        }
        "info" => {
            let counts = ir.counts();
            if json {
                emit(serde_json::json!({
                    "command": "info",
                    "file": file_name,
                    "app": ir.app.name,
                    "version": ir.app.version.to_string(),
                    "format": ir.format,
                    "identity_scheme": ir.identity_scheme,
                    "accepted": !rejected,
                    "declared": {
                        "units": counts.units,
                        "properties": counts.properties,
                        "relations": counts.relations,
                        "attributes": counts.attributes,
                        "constraints": counts.constraints,
                        "capabilities": counts.capabilities,
                        "operations": counts.operations,
                        "views": counts.views,
                        "elements": counts.elements,
                        "symbols": counts.symbols,
                    },
                    "diagnostics": items,
                }));
            } else {
                println!("{} {}", ir.app.name, ir.app.version);
                println!("{counts}");
                println!("accepted: {}", !rejected);
            }
        }
        _ => {
            // `compile`: report the verdict on stdout so a script can grep one line.
            let counts = diagnostics_count(&diagnostics);
            if json {
                emit(serde_json::json!({
                    "command": "compile",
                    "file": file_name,
                    "app": ir.app.name,
                    "version": ir.app.version.to_string(),
                    "accepted": !rejected,
                    "units": ir.units.len(),
                    "relations": ir.relations.len(),
                    "operations": ir.operations.len(),
                    "diagnostics": items,
                }));
            } else if rejected {
                println!(
                    "rejected: {} error(s), {} warning(s)",
                    counts["error"], counts["warning"]
                );
            } else {
                println!(
                    "accepted: {} ({} unit(s), {} relation(s), {} operation(s), {} warning(s))",
                    ir.app.name,
                    ir.units.len(),
                    ir.relations.len(),
                    ir.operations.len(),
                    counts["warning"]
                );
            }
        }
    }

    Ok(if rejected { Code::Rejected } else { Code::Ok })
}

/// [`UAR046`](crate::diagnostic::code::MEM_LOGIC_CHANGED) said once, in the words both commands use.
///
/// Two commands can ask this question — `run` compares while it acts, `memory` compares while it reads — and a
/// person who sees the warning in one report and a differently worded one in the other would reasonably suspect
/// two different findings. Only the sentence is shared; the decision to warn stays where both halves exist.
pub(super) const LOGIC_CHANGED: &str = "the state was written by a definition that compiled differently from \
                                        this one: same application, same schema, different behaviour";

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| {
        let kind = match error.kind() {
            std::io::ErrorKind::NotFound => "not found",
            std::io::ErrorKind::PermissionDenied => "permission denied",
            other => {
                if other.to_string().contains("is a directory") {
                    "is a directory"
                } else {
                    "could not be read"
                }
            }
        };
        format!("{}: '{}'", path.display(), kind)
    })
}

/// `help`, `-h` and a bare `uar` share one body so the ways of asking cannot drift apart. Asking
/// is a request and prints on stdout; a bare `uar` is a failure, and a failure belongs on stderr
/// because stdout is reserved for answers.
fn usage(json: bool, requested: bool) {
    if json {
        emit(serde_json::json!({ "command": "help", "usage": USAGE }));
    } else if requested {
        print!("{USAGE}");
    } else {
        let _ = writeln!(std::io::stderr(), "{USAGE}");
    }
}

/// Print exactly one JSON document on stdout. Pretty printing is not decoration: a captured
/// file has to stay readable in a diff when a tool run is recorded.
pub(super) fn emit(value: serde_json::Value) {
    let rendered =
        serde_json::to_string_pretty(&value).expect("verdicts are plain data and always serialise");
    println!("{rendered}");
}

/// What this build knows about itself, as data.
fn status_json(command: &str) -> serde_json::Value {
    serde_json::json!({
        "command": command,
        "program": "uar",
        "version": env!("CARGO_PKG_VERSION"),
        "status": crate::STATUS,
    })
}

/// Diagnostics as JSON values. `finish` has already ordered them, so the array is reproducible
/// and can be diffed between runs.
fn diagnostic_items(diagnostics: &Diagnostics) -> Vec<serde_json::Value> {
    diagnostics
        .items()
        .iter()
        .map(|diagnostic| {
            serde_json::json!({
                "severity": diagnostic.severity.as_str(),
                "code": diagnostic.code,
                "location": diagnostic.location.to_string(),
                "message": diagnostic.message,
                "hint": diagnostic.hint,
            })
        })
        .collect()
}

fn diagnostics_count(diagnostics: &Diagnostics) -> serde_json::Map<String, serde_json::Value> {
    let mut counts = serde_json::Map::new();
    for severity in [Severity::Error, Severity::Warning] {
        counts.insert(
            severity.as_str().to_string(),
            serde_json::Value::Number(
                diagnostics
                    .items()
                    .iter()
                    .filter(|d| d.severity == severity)
                    .count()
                    .into(),
            ),
        );
    }
    counts
}
