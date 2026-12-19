//! `uar run` â€” activate a compiled definition and execute one operation against it.
//!
//! # What this command is evidence of
//!
//! Milestone 3 promises an execution engine: an image that activates, instructions that retire, a state
//! graph that answers, budgets that stop runaway work, and a refusal that leaves nothing applied. `run` is
//! that promise reachable from a terminal, and not only from inside a test binary.
//!
//! # The two states a call can run against
//!
//! Without `--state` the state begins **empty** and dies with the process. That is a deliberate default
//! rather than a missing feature: a run that quietly remembered a shop's products between invocations would
//! be claiming a durability the caller never asked for, and one that overwrote a directory nobody named
//! would be worse. With `--state <dir>` the same plan runs against the journaled [`Store`](crate::memory::Store): the store is
//! opened (or initialized) from that directory, the activation runs inside a [`Transaction`] window over it,
//! and the write set becomes the state only if the call succeeded *and* the log still holds the version the
//! call read from.
//!
//! The report distinguishes the two, because the counts alone cannot. "4 object(s), 2 link(s)" means
//! something different in a heap and in a file, so a durable run prints the version, the transaction count
//! and what became of this call's records â€” including when the answer is that the store *refused* them and
//! the file is unchanged.
//!
//! # Where the store comes from
//!
//! `--state <dir>` names a directory; it does not decide what the directory *is*. That is the Lifecycle Engine's
//! call, and since milestone 8's 8D phase this command makes none of its own:
//! [`startup`](crate::lifecycle::startup::startup) weighs the header the file states against this definition and
//! hands back an [`Opened`] carrying a verdict â€” `fresh`, `current`, `migrated` or `refused` â€” together with the
//! store, the schema it was authorised against, and what this build promises about undoing an activation. A refusal
//! here is a mistake in the command (exit `2`), because nothing executed, and it prints the same verdict vocabulary
//! a report would have. [`Opened::activate`] is the only route from that verdict to the transaction window below,
//! which is what lets `tests/lifecycle.rs` claim that no write set in this build reached a file through a store
//! nobody classified.
//!
//! # What `--key` buys
//!
//! A durable call may be given a name for its request: `--key R-7`. The name is asked of the log *before*
//! anything activates, because a repeat that still ran the call would have bought nothing. The log answers one
//! of two ways. **Fresh**: the call proceeds, and its key travels as the first record of the frame the call's
//! own records go into, so the file says which request produced them. **Answered**: the call never happens â€”
//! the report prints the outputs the journal holds at a cost of nothing, under a version and a byte count that
//! did not move. Exit `0` either way, with `replayed` saying which of the two the caller is reading.
//!
//! Two refusals belong to this flag, and neither is a fifth durability outcome. `--key` on an operation the
//! definition does not declare idempotent, or on a query, is a mistake in the *command* (exit `2`): whether
//! repeating an effect is safe is a business decision, and `add_stock` says twice is two facts. One key handed
//! a second meaning is the transaction engine's `UAR055`, reported as a refused call (exit `1`, `retry: true`)
//! from a decision taken before an activation existed â€” so its report carries no cost and no columns, because
//! there was no call to measure.
//!
//! A key is a name and not a lock. Two processes asking about `R-7` at the same instant both hear *fresh*, and
//! the version race described below is what lets only one of them write; the loser's retry then finds the
//! winner's answer already in the log. `tests/transaction.rs` proves both halves of that sentence.
//!
//! # What a lost race costs
//!
//! Milestone 5 added the second condition, and it changes what a line reading `executed` can mean: a call that
//! computed its answer and then had the log refuse it is **executed but not durable**. That is exit `1` â€” the
//! same verdict a refused call already gets, because the command line was fine and the outcome was not â€” and it
//! carries the transaction engine's own code (`UAR050` for a version conflict) plus a `retry` flag saying
//! whether asking again can help. No third exit code is invented for it, and no half-written state is left
//! behind to make the refusal cheaper to ignore.
//!
//! # Why the caller starts with nothing
//!
//! Capabilities are presented, not assumed: without `--as`, the caller holds no capability and every
//! operation whose plan carries `CAP.CHECK` refuses it. Defaulting to a grand caller would make the
//! permission system observable only by accident, and Â§I of the architecture makes it a requirement.

use std::io::Write;
use std::path::Path;

use crate::Artifact;
use crate::cli::{CliError, Code, emit, lifecycle_json, lifecycle_line, unusable};
use crate::diagnostic::Diagnostic;
use crate::execution::{Engine, Limits, LiveState, Runtime};
use crate::identity::SymbolId;
use crate::lifecycle::{Opened, Opening, SnapshotPolicy, startup};
use crate::memory::Recovery;
use crate::transaction::{Claim, Failure, Receipt, Transaction};
use crate::value::Value;

mod bind;
mod report;
mod state;

use bind::{bind_arguments, bind_key, declared};
pub(super) use bind::{bind_caller, bind_inputs, count};
use report::{answered, conflicted, refused, report, trap_json};
pub(super) use state::settle;
use state::{reacted, recorded, resting};

/// The call as the command line spelled it. Everything stays text until the definition has been compiled,
/// because whether `9.99` is a legal argument is a question about a *declaration* that does not exist yet
/// when the arguments are parsed.
pub(super) struct Invocation<'a> {
    pub(super) operation: &'a str,
    /// `name=value`, in the order typed. Order carries no meaning, but repeating a name does.
    pub(super) arguments: Vec<&'a str>,
    pub(super) engine: Option<&'a str>,
    pub(super) capabilities: Vec<&'a str>,
    pub(super) max_steps: Option<&'a str>,
    pub(super) max_depth: Option<&'a str>,
    pub(super) max_rows: Option<&'a str>,
    /// A budget on *reach* rather than on work: how many derived answers one write may oblige the runtime to
    /// rebuild. It belongs with the three above because the command line spells it the same way, and it is
    /// separate because running out of it refuses the write set instead of stopping the interpreter.
    pub(super) max_impact: Option<&'a str>,
    /// The directory holding this application's state, or `None` for a state that ends with the process.
    pub(super) state: Option<&'a Path>,
    /// This request's idempotency key, as the caller spelled it. Asked of the log before the activation, and
    /// journaled with the records it bought, which is why it needs [`state`](Invocation::state) to mean
    /// anything: a state that dies with the process forgets the request along with the effect.
    pub(super) key: Option<&'a str>,
}

/// A bound argument list, as the runtime takes it: one declared input name per value typed for it.
///
/// Named because the same pair appears in a signature that returns it and in the report that reads it, and a
/// `Vec<(&'a str, Value)>` in both places says less than `Args` does. Shared with `ui --press`, which binds a
/// button's arguments by exactly these rules.
pub(super) type Args<'a> = Vec<(&'a str, Value)>;

/// Said once, in text and in JSON alike, so that the limitation cannot be forgotten by whoever reads the
/// output and cannot drift away from whoever writes it. Only a transient run carries it: a run that
/// committed has a version number to point at instead.
const EPHEMERAL: &str = "the state lives in this process alone and is discarded by it: pass --state <dir> to \
                         run against a journaled store that survives the call";

/// The part of a report that describes the *call* rather than what it answered.
///
/// Both report shapes â€” the one that ran and the one that was refused â€” need these six, so they travel as one
/// value. Folding them is what keeps a new command-line flag from turning either signature into a list a
/// reader has to count against a call site.
struct Announce<'a> {
    json: bool,
    file: &'a str,
    /// `name version`, as the definition spells it.
    app: &'a str,
    runtime: &'a Runtime,
    invocation: &'a Invocation<'a>,
    /// The operation the name resolved to, which the report prints as an identity rather than a word.
    plan: SymbolId,
}

/// What became of the write set an activation left behind.
///
/// Five cases and not two, because the ones that matter most are the quiet ones. A call that only read must
/// not claim a transaction it did not write, and a store that refused a write set has left the file exactly
/// as it was â€” which a report reading "executed" would hide.
///
/// The fifth is not a thing a write set became: a replayed request never activated, so it staged nothing for
/// the other four to happen to. It is here rather than beside this enum because a caller reading `memory`
/// wants one answer to "what did this call cost the file", and the answer is *nothing, twice over* â€” the
/// records are already there, and the version that would have carried them did not move.
enum Written {
    /// Nothing was staged: the call read, so it took no version and no frame. `reads` is the read set it
    /// still built, which is what makes this an answer rather than a silence.
    Idle { reads: usize },
    /// The activation was undone, and the records staged with it. `undo` is `Some` when the rollback could not
    /// prove that the log still holds the version this window read from, which is a discard the caller must not
    /// believe â€” so it is reported rather than smoothed over.
    Discarded {
        records: usize,
        undo: Option<String>,
    },
    /// The records reached the log as one transaction, under a belief the log agreed it held.
    Committed(Receipt),
    /// A write set the log refused. The call *did* run; what failed was making it outlive this process, and the
    /// refusal says which engine spoke and whether asking again is the remedy.
    Refused(Refusal),
    /// The log had already answered this key, so no call ran. `key` is what was asked, and the answer travels
    /// in the report's columns rather than here: this variant's claim is about the file, and the file grew.
    Replayed { key: String },
}

/// A write set that did not become the state, and everything either engine said about it.
///
/// The diagnostic is kept whole rather than flattened into a sentence: the band code is what a script branches
/// on, the message is what a person reads, and the hint is the remedy decided by the same code that decided the
/// refusal. `retry` is a field and not a guess made from the code, because the two answers send the caller in
/// opposite directions â€” one says run it again, the other says stop touching this directory.
struct Refusal {
    /// The verdict, with its code, location, message and help.
    problem: Diagnostic,
    /// Whether asking again, against the state the log now holds, can succeed.
    retry: bool,
    /// The records that did not become durable.
    records: usize,
    /// How many facts the read set held, and how many of them the newer state contradicted. A conflict with no
    /// contradicted fact is real â€” a fresh instance identity moves without any value the call read moving â€” and
    /// these two numbers are how the report says so without implying the caller's facts were stale.
    reads: usize,
    conflicts: usize,
    /// The facts that moved, named as the read set spelled them.
    movements: Vec<String>,
    /// Why the list above may be shorter than the verdict implies.
    caveat: Option<String>,
    /// Set when discarding the refused records could not be proved. See [`Written::Discarded`].
    undo: Option<String>,
}

impl Refusal {
    /// Describe a refusal from the window that received it, which still holds the read set and the movements
    /// the judgement found. The window is asked rather than the verdict because the two engines refuse in
    /// different places, and only the window sees both of their evidence.
    fn of(failure: &Failure, window: &Transaction, records: usize) -> Self {
        Refusal {
            problem: failure.diagnostic(),
            retry: failure.is_caller_fault(),
            records,
            reads: window.reads().len(),
            conflicts: window.conflicts(),
            movements: window
                .movements()
                .iter()
                .map(|movement| movement.to_string())
                .collect(),
            caveat: window.caveat().map(str::to_string),
            undo: None,
        }
    }
}

/// What the Lifecycle Engine decided about the directory this call ran against.
///
/// Held apart from the [`Opened`] it came from because the report needs it while the activation still borrows the
/// store. Every field is decided *before* the first instruction retires, which is the point: a verdict read off
/// the file afterwards would be reporting what this process did rather than what it found.
#[derive(Clone, Copy)]
struct Judged {
    /// `fresh` or `current`, in the one word `ui` and `memory` print for the same directory too.
    word: &'static str,
    /// Whether the definition running now compiled differently from the one that wrote this state. A warning
    /// and not a refusal â€” [`MEM_LOGIC_CHANGED`](crate::diagnostic::code::MEM_LOGIC_CHANGED) says why â€” but a
    /// run whose answer came from behaviour nobody edited deserves to say so.
    logic_changed: bool,
    /// What this build pays to undo the activation it is about to open, read off the store that came up rather
    /// than restated here.
    snapshot: SnapshotPolicy,
}

impl Judged {
    /// The verdict a report of a store this build brought up itself carries, for the tests that build one by
    /// hand rather than by opening a directory.
    #[cfg(test)]
    const CURRENT: Judged = Judged {
        word: "current",
        logic_changed: false,
        snapshot: SnapshotPolicy::CURRENT,
    };

    fn of(opened: &Opened) -> Self {
        Judged {
            word: opened.word(),
            logic_changed: opened.logic_changed(),
            snapshot: opened.snapshot(),
        }
    }

    /// The verdict as one line, in the column layout the rest of the report uses.
    fn line(&self) -> String {
        lifecycle_line(self.word, self.snapshot)
    }

    /// The verdict as data, under the one key every state-touching command prints it.
    fn json(&self) -> serde_json::Value {
        lifecycle_json(self.word, self.snapshot)
    }
}

/// The part of a report that exists only when a directory holds the state.
struct Durable {
    dir: String,
    version: u64,
    commits: usize,
    journal_bytes: u64,
    /// What opening the store had to do to reach that version. A run that committed onto a log with a torn
    /// tail should say the tail was dropped, because that is the run a person will ask about later.
    recovered: Recovery,
    written: Written,
    /// What the Reactive region owed the write set, held apart from [`written`](Durable::written) because it
    /// exists exactly when a commit did â€” and never for a refusal, which made no fact and invalidated none.
    reactive: Option<Reactive>,
    /// What this directory turned out to be, decided before the call ran and reported whatever became of it.
    judged: Judged,
}

/// What one durable write set owed the derived answers the store was holding.
///
/// The three counts are the honest form of the claim milestone 6 makes: a change reaches a number of answers,
/// and the cache loses exactly those. `why` is what each reached answer was reached *by*, because a report that
/// says work happened without saying why is the transcript rather than the reasoning â€” the same reason
/// milestone 5's refusals name the facts that moved.
struct Reactive {
    /// Distinct facts the commit made durable.
    changes: usize,
    /// Derived answers the closure of those facts reaches.
    reached: usize,
    /// Cached answers actually dropped, which is the smaller number whenever nothing was cached yet.
    invalidated: usize,
    /// One line per scheduled entry, or the one line saying the schedule was refused.
    why: Vec<String>,
}

/// What the state looked like when the call ended, and how much of it survives the process.
struct Remains {
    objects: usize,
    links: usize,
    durable: Option<Durable>,
}

pub(super) fn execute(
    json: bool,
    file: &str,
    artifact: Artifact,
    invocation: Invocation<'_>,
    compiled: &[serde_json::Value],
) -> Result<Code, CliError> {
    let engine = match invocation.engine {
        None => Engine::default(),
        Some(text) => Engine::parse(text).ok_or_else(|| {
            CliError::new(
                json,
                format!(
                    "'{text}' is not a machine this build runs; it runs `{}` and `{}`",
                    Engine::Interpreter.name(),
                    Engine::Bytecode.name()
                ),
            )
        })?,
    };
    let mut limits = Limits::DEFAULT;
    if let Some(text) = invocation.max_steps {
        limits.max_steps = count(json, "--max-steps", text)?;
    }
    if let Some(text) = invocation.max_depth {
        limits.max_depth = count(json, "--max-depth", text)?;
    }
    if let Some(text) = invocation.max_rows {
        limits.max_rows = count(json, "--max-rows", text)?;
    }
    if let Some(text) = invocation.max_impact {
        limits.max_impact = count(json, "--max-impact", text)?;
    }

    // Naming has to survive the move into the runtime, which takes the artifact whole.
    let app = format!("{} {}", artifact.ir.app.name, artifact.ir.app.version);
    let runtime = match Runtime::new(artifact).map(|runtime| runtime.configure(engine, limits)) {
        Ok(runtime) => runtime,
        // An image that does not match its definition, or a program the register allocator refuses, is a
        // load failure: no instruction retired, so there is no call to report on.
        Err(trap) => {
            if json {
                emit(serde_json::json!({
                    "command": "run",
                    "file": file,
                    "status": "not activated",
                    "engine": engine.name(),
                    "trap": trap_json(&trap),
                    "diagnostics": compiled,
                }));
            } else {
                let _ = writeln!(std::io::stderr(), "{trap}");
                println!("not activated  {app}  via {}", engine.name());
            }
            return Ok(Code::Rejected);
        }
    };

    let caller = bind_caller(json, &runtime, &invocation.capabilities)?;
    let (plan, arguments) = bind_arguments(json, &runtime, &invocation)?;
    bind_key(json, &runtime, &invocation, plan)?;

    // Whichever host the command line asked for, the same `run` is entered: the plan an instruction executes
    // must not depend on whether the caller wanted a file, or the durable path would be the one nobody tests.
    // What the directory *is* is not decided here any more. The Lifecycle Engine weighs the header the file
    // states against this definition and hands back a store together with the schema it was authorised against,
    // so the open check and the commit answer one question about which stored fields a call was allowed to have
    // read rather than two.
    let mut durable = match invocation.state {
        None => None,
        Some(dir) => Some(
            startup(&runtime.ir, dir, Opening::ACT)
                .map_err(|failure| unusable(json, dir, &failure))?,
        ),
    };

    let (outcome, remains) = match &mut durable {
        Some(opened) => {
            // Both `Copy`, and both taken before the bracket opens: the report needs the verdict and the
            // fingerprint warning while the activation holds the store, and a verdict read back afterwards would
            // be describing what this command did rather than what it found.
            let judged = Judged::of(&*opened);
            // The window opens before the call runs. Its belief is the version the activation reads from, and
            // a belief captured afterwards would be inferred from a file this command has already been allowed
            // to change.
            let mut window = opened.activate();
            // A key is asked of the log before anything activates, because a repeat that still ran the call
            // would have bought nothing. The two paths that end here end the command: a replayed request has no
            // activation to report on, and a refused one never started.
            if let Some(key) = invocation.key {
                let asked = declared(&runtime, plan, &arguments);
                let naming = |id| runtime.ir.symbol_path(id).to_string();
                match window.claim(key.as_bytes(), plan, &asked, &naming) {
                    Ok(Claim::Fresh) => {}
                    Ok(Claim::Replayed(answer)) => {
                        return Ok(answered(
                            &Announce {
                                json,
                                file,
                                app: &app,
                                runtime: &runtime,
                                invocation: &invocation,
                                plan,
                            },
                            &answer,
                            window.store(),
                            judged,
                            compiled,
                        ));
                    }
                    Err(failure) => {
                        return Ok(conflicted(
                            &Announce {
                                json,
                                file,
                                app: &app,
                                runtime: &runtime,
                                invocation: &invocation,
                                plan,
                            },
                            &failure,
                            window.window(),
                            window.store(),
                            judged,
                            compiled,
                        ));
                    }
                }
            }
            let outcome = runtime.run(
                invocation.operation,
                &arguments,
                window.store_mut(),
                &caller,
            );
            if let Ok(outcome) = &outcome {
                // The transcript is the read set: every answer the store gave, and the `TX.BEGIN`/`TX.COMMIT`
                // markers saying the plan treated its own writes as one unit. A trap leaves no transcript, and
                // that costs nothing â€” an activation that decided nothing claims no fact.
                window.absorb(&outcome.trace);
            }
            // The answer a key stands for is handed to the window before the commit, because the two are one
            // claim: *this request happened, and this is what it answered*. Whether either half reaches the file
            // is the commit's decision below â€” a call that staged no records journals no key, so its retry runs
            // for real instead of being answered from a request that never took effect.
            if window.key().is_some() {
                if let Ok(outcome) = &outcome {
                    window
                        .executed(recorded(outcome))
                        .expect("a window that answered with a key holds that key");
                }
            }
            // `invoke` restored the store before returning a trap, so the records still staged here are
            // exactly the ones the failed activation had prepared and the log has never seen.
            let staged = window.staged();
            let written = match &outcome {
                // Both discards go through the window rather than calling `Store::abort` directly, because a
                // rollback returns the count *and* proves the log still acknowledges the version this window
                // read. That proof is the difference between "nothing of mine reached the file" and an
                // assumption about a directory a second process may have written.
                Err(_) => match window.rollback() {
                    Ok(records) => Written::Discarded {
                        records,
                        undo: None,
                    },
                    // The records were removed and only the proof failed, so the count is the one staged
                    // above. Saying so is worth a field: an unproved rollback is the case where part of a
                    // refused call might be durable, and the report must not read as a clean undo.
                    Err(error) => Written::Discarded {
                        records: staged,
                        undo: Some(error.diagnostic().message),
                    },
                },
                Ok(_) if staged == 0 => Written::Idle {
                    reads: window.reads(),
                },
                // The commit is judged by the schema the store was authorised against, which the bracket holds
                // for exactly that reason: no caller can hand this write set a different reading of the
                // definition than the one that let the directory open.
                Ok(_) => match window.commit() {
                    Ok(receipt) if receipt.wrote() => Written::Committed(receipt),
                    // Unreachable through `Store::commit_as`, which refuses an empty write set, and still
                    // asked: a commit that appended no frame made nothing durable whatever it returned, and
                    // the honest report for that is the one it shares with a call that wrote nothing.
                    Ok(_) => Written::Idle {
                        reads: window.reads(),
                    },
                    Err(failure) => {
                        let mut refusal = Refusal::of(&failure, window.window(), staged);
                        // The remedy the engine offers after a refusal is to discard and reason again from the
                        // version the log now holds. Taking it here is not tidying up for the report: it proves
                        // the refused records are gone, so nothing later in this process can commit them.
                        if let Err(error) = window.rollback() {
                            refusal.undo = Some(error.diagnostic().message);
                        }
                        Written::Refused(refusal)
                    }
                },
            };
            // A write set the log accepted owes the derived answers behind the facts it moved. Only a commit
            // owes anything: a refusal made no fact at all, and an answer that was true of the state before a
            // discarded write set is true of it after, so sweeping the cache there would be reporting an
            // invalidation that never happened.
            let reactive = match &written {
                Written::Committed(receipt) => Some(reacted(&runtime, window.store_mut(), receipt)),
                Written::Idle { .. }
                | Written::Discarded { .. }
                | Written::Refused(_)
                | Written::Replayed { .. } => None,
            };
            let remains = resting(window.store(), written, reactive, judged);
            (outcome, remains)
        }
        None => {
            let mut state = LiveState::new();
            let outcome = runtime.run(invocation.operation, &arguments, &mut state, &caller);
            let remains = Remains {
                objects: state.objects(),
                links: state.links(),
                durable: None,
            };
            (outcome, remains)
        }
    };

    Ok(match outcome {
        Ok(outcome) => report(
            &Announce {
                json,
                file,
                app: &app,
                runtime: &runtime,
                invocation: &invocation,
                plan,
            },
            &outcome,
            &remains,
            compiled,
        ),
        // The activation was undone before this point, so the state on this side of the line is the state
        // the call started from â€” which is the guarantee worth printing.
        Err(trap) => refused(
            &Announce {
                json,
                file,
                app: &app,
                runtime: &runtime,
                invocation: &invocation,
                plan,
            },
            &trap,
            &remains,
            compiled,
        ),
    })
}

#[cfg(test)]
mod tests {
    //! The durable report, checked where it is written.
    //!
    //! `tests/cli.rs` runs the real binary, and one process from a shell is not a race: a conflict needs two
    //! activations holding the same read version, so the verdicts below are built from the [`Error`] a
    //! coordinator returns rather than printed by a command line. That is the reason these lines live here
    //! rather than there — milestone 5's promise to a caller is a *report*, and a report no test has printed is a
    //! report that will surprise somebody the first time a race really is lost.

    use super::report::{durable_json, durable_lines, not_durable, proof_lines, written_line};
    use super::*;
    use crate::dependency::Delta;
    use crate::identity::{AppVersion, fingerprint};
    use crate::memory::{Store, StoreHeader};
    use crate::transaction::Error;

    /// A store in a directory of its own, which the test that asked for it removes again.
    fn shelf(tag: &str) -> (std::path::PathBuf, Store) {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let nth = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("uar-run-{}-{tag}-{nth}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory to write a store into");
        let header = StoreHeader::of(
            fingerprint("test.shop"),
            AppVersion::parse("1.0.0").expect("a strict version"),
        );
        let store = Store::create(&dir, &header).expect("an empty store can be initialized");
        (dir, store)
    }

    /// The store's own numbers, so each test says only what it means to claim about the write set.
    fn report(written: Written) -> Durable {
        Durable {
            dir: "store".to_string(),
            version: 7,
            commits: 3,
            journal_bytes: 197,
            recovered: Recovery::default(),
            // The reactive section is a commit's, and a test that means to print one builds its own `Durable`
            // rather than reaching through this one.
            reactive: None,
            judged: Judged::CURRENT,
            written,
        }
    }

    /// The write set as `--json` carries it, under `memory.written`.
    fn json_of(written: Written) -> serde_json::Value {
        durable_json(&report(written))["written"].clone()
    }

    #[test]
    fn a_query_takes_no_version_and_says_so_in_both_reports() {
        let written = Written::Idle { reads: 1 };
        assert_eq!(
            written_line(&written),
            "nothing: this call read, so it took no version"
        );
        assert!(
            !not_durable(&written),
            "a call that wrote nothing promised nothing"
        );
        let said = json_of(written);
        // This `outcome` string is the milestone 4 contract `tests/cli.rs` still asserts, kept word for word.
        assert_eq!(said["outcome"], "nothing to write");
        assert_eq!(said["records"], 0);
        assert_eq!(said["reads"], 1);
    }

    #[test]
    fn a_commit_names_the_version_it_read_and_the_one_it_produced() {
        let receipt = Receipt {
            version: 7,
            believed: 6,
            records: 3,
            frame_bytes: 58,
            reads: 4,
            derived: 1,
            changes: Delta::new(),
        };
        assert!(receipt.wrote());
        let line = written_line(&Written::Committed(receipt.clone()));
        assert!(
            line.contains("read version 6, produced 7"),
            "the pair is what a later conflict is defined against: {line}"
        );
        assert!(!not_durable(&Written::Committed(receipt.clone())));
        let said = json_of(Written::Committed(receipt));
        assert_eq!(said["outcome"], "committed");
        assert_eq!(said["read_version"], 6);
        assert_eq!(said["version"], 7);
        assert_eq!(said["frame_bytes"], 58);
        assert_eq!(said["derived"], 1);
    }

    #[test]
    fn only_a_commit_owes_a_reactive_section_and_it_names_what_died() {
        // `reacted` needs a compiled definition to hold a graph, so this checks the half that is reachable from
        // a unit test: that the three counts and the reasons reach both reports, and that a write set which was
        // never made durable carries no reactive section at all.
        let why = || {
            vec![
                "derived 'shop.purchase.total' for row 1 via a cell write".to_string(),
                "derived 'shop.customer.spent' for row 1 over 'bought'".to_string(),
            ]
        };
        let said = durable_json(&Durable {
            reactive: Some(Reactive {
                changes: 2,
                reached: 3,
                invalidated: 1,
                why: why(),
            }),
            ..report(Written::Idle { reads: 0 })
        });
        assert_eq!(said["reactive"]["changes"], 2);
        assert_eq!(said["reactive"]["reached"], 3);
        assert_eq!(said["reactive"]["invalidated"], 1);
        assert_eq!(said["reactive"]["why"].as_array().map(Vec::len), Some(2));
        let lines = durable_lines(&Durable {
            reactive: Some(Reactive {
                changes: 2,
                reached: 3,
                invalidated: 0,
                why: why(),
            }),
            ..report(Written::Idle { reads: 0 })
        });
        assert!(
            lines.iter().any(|line| {
                line.starts_with(
                    "  reactive   2 change(s) reached 3 answer(s); 0 cached answer(s) dropped",
                )
            }),
            "the counts belong to the write set: {lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("  because    "))
                .count(),
            2,
            "every entry in the closure is named, not counted"
        );
        // A call that wrote nothing has no answer to have invalidated, and inventing a zeroed section would make
        // the report look like it had checked.
        let idle = durable_json(&report(Written::Idle { reads: 1 }));
        assert!(idle["reactive"].is_null());
        assert!(
            !durable_lines(&report(Written::Idle { reads: 1 }))
                .iter()
                .any(|line| line.contains("reactive")),
            "an idle call reports nothing about the Reactive region"
        );
    }

    #[test]
    fn a_refusal_carries_its_code_before_its_sentence() {
        let (dir, store) = shelf("refused");
        let window = Transaction::open(&store);
        let failure = Failure::Refused(Error::conflict(6, 7, 3));
        let refusal = Refusal::of(&failure, &window, 3);
        assert_eq!(refusal.problem.code, "UAR050");
        assert!(refusal.retry, "a lost race is the one case a retry is for");
        // A window that was never told anything has no facts to contradict. The report has to carry those
        // numbers, or an empty movement list reads as "nothing was stale" instead of "nothing was claimed".
        assert_eq!(refusal.reads, 0);
        assert_eq!(refusal.conflicts, 0);
        assert!(refusal.movements.is_empty());
        assert_eq!(refusal.caveat, None);
        let written = Written::Refused(refusal);
        assert_eq!(
            written_line(&written),
            "REFUSED [UAR050] - 3 record(s) gained no transaction and the file is unchanged"
        );
        let said = json_of(written);
        assert_eq!(said["outcome"], "refused");
        assert_eq!(said["code"], "UAR050");
        assert_eq!(said["retry"], true);
        assert_eq!(said["records"], 3);
        drop(window);
        // The store's claim is a held handle, so the directory cannot be removed while it is open. Dropping here
        // rather than at the end of the test is the honest order: a real process closes its store first.
        drop(store);
        std::fs::remove_dir_all(&dir).expect("the store directory is this test's to remove");
    }

    #[test]
    fn the_refusal_lines_name_the_facts_that_moved_and_the_next_ask() {
        let (dir, store) = shelf("moved");
        let failure = Failure::Refused(Error::conflict(6, 7, 3));
        let written = Written::Refused(Refusal {
            reads: 4,
            conflicts: 1,
            movements: vec!["stock of #product:3 was read as 4, the log says 3".to_string()],
            caveat: Some("the newer state could not be read back".to_string()),
            ..Refusal::of(&failure, &Transaction::open(&store), 3)
        });
        assert!(not_durable(&written));
        let text = durable_lines(&report(written)).join("\n");
        for expected in [
            "  detail     transaction: this transaction read version 6 and the log holds 7",
            "  help       re-read the state and run the call again",
            "  basis      the read set held 4 fact(s); 1 of them disagree with the log now",
            "  moved      stock of #product:3 was read as 4, the log says 3",
            "  caveat     the newer state could not be read back",
            "  retry      yes - the remedy is on the caller's side",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        drop(store);
        std::fs::remove_dir_all(&dir).expect("the store directory is this test's to remove");
    }

    #[test]
    fn a_rollback_that_cannot_prove_itself_is_not_reported_as_a_clean_undo() {
        let written = Written::Discarded {
            records: 2,
            undo: Some("the store now holds version 8".to_string()),
        };
        assert_eq!(
            proof_lines(&written),
            vec![
                "  undo       the discard could not be proved: the store now holds version 8"
                    .to_string()
            ]
        );
        assert!(written_line(&written).contains("2 record(s) discarded"));
        assert!(
            not_durable(&written),
            "an unproved discard may have left part of the call on the log"
        );
        let said = json_of(written);
        assert_eq!(said["outcome"], "discarded");
        assert_eq!(said["undo_proved"], false);
    }

    #[test]
    fn a_proved_rollback_needs_no_explanation() {
        let written = Written::Discarded {
            records: 0,
            undo: None,
        };
        assert!(proof_lines(&written).is_empty());
        assert_eq!(
            written_line(&written),
            "nothing: the activation was undone and the log was never written"
        );
        assert!(!not_durable(&written));
        assert_eq!(json_of(written)["undo_proved"], true);
    }

    #[test]
    fn a_replay_reports_the_answer_it_read_and_the_byte_it_never_wrote() {
        let replayed = || Written::Replayed {
            key: "R-7".to_string(),
        };
        // The headline a caller greps for, and the two numbers the milestone's promise is about: no version, no
        // byte. A replay that reported a write would be claiming the effect happened twice.
        assert_eq!(
            written_line(&replayed()),
            "nothing: the log had already answered 'R-7', so this call took no version and wrote no byte"
        );
        assert!(
            !not_durable(&replayed()),
            "the effect the caller asked for is already in the file"
        );
        let said = json_of(replayed());
        assert_eq!(said["outcome"], "replayed");
        assert_eq!(said["key"], "R-7");
        assert_eq!(said["records"], 0);
        assert_eq!(said["reads"], 0);
        // A replay commits nothing, so it invalidates nothing — and inventing a zeroed reactive section would
        // claim the store was asked. The field is `null` and not missing, as for an idle call: one document
        // shape whatever happened, so a consumer never has to guess whether an absent key means old build.
        assert!(durable_json(&report(replayed()))["reactive"].is_null());
        assert!(
            !durable_lines(&report(replayed()))
                .iter()
                .any(|line| line.contains("reactive")),
            "an answered request moved no fact, so it reached no answer"
        );
    }

    #[test]
    fn a_state_left_behind_by_other_behaviour_warns_and_still_opens() {
        // `UAR046` is the band's one non-refusal, so the report has to carry it as a line a person reads rather
        // than as a verdict that stops the run — and has to stay quiet when the fingerprints agree.
        let lines = durable_lines(&Durable {
            judged: Judged {
                logic_changed: true,
                ..Judged::CURRENT
            },
            ..report(Written::Idle { reads: 1 })
        });
        assert!(
            lines.iter().any(|line| {
                line.starts_with("  warning    [UAR046] the state was written by a definition")
            }),
            "a changed definition is reported: {lines:?}"
        );
        assert_eq!(
            durable_json(&Durable {
                judged: Judged {
                    logic_changed: true,
                    ..Judged::CURRENT
                },
                ..report(Written::Idle { reads: 1 })
            })["logic_changed"],
            true
        );
        assert!(
            !durable_lines(&report(Written::Idle { reads: 1 }))
                .iter()
                .any(|line| line.contains("UAR046")),
            "two silences agree, and warning on them would make the fingerprint a trap"
        );
    }

    #[test]
    fn the_verdict_is_the_first_line_and_carries_the_snapshot_policy() {
        // The claim is that one directory gets one word from three commands, and the word is worth nothing unless
        // the cost it hides is printed with it: a caller cannot read an abort restoring a clone of the graph out
        // of a version number. The `--json` block holds the same two values and is pinned end to end by
        // `tests/lifecycle.rs`, which runs the real binary — checking them against the function that builds them
        // here would only restate this file.
        let lines = durable_lines(&report(Written::Idle { reads: 1 }));
        assert_eq!(
            lines
                .first()
                .expect("a durable report always says what the store was"),
            "  lifecycle  current  (abort restores a clone, 2 checkpoint(s) kept, orderly shutdown \
         required: false)"
        );
        // The checkpoint count printed is the one `memory` prunes to, not a number written into a report.
        assert!(
            lines[0].contains(&format!(
                "{} checkpoint(s)",
                SnapshotPolicy::CURRENT.keep_checkpoints
            )),
            "the line reports the policy rather than a copy of it: {lines:?}"
        );
        // A `fresh` store says so in the same column, which is what lets one grep cover both commands.
        let fresh = durable_lines(&Durable {
            judged: Judged {
                word: "fresh",
                ..Judged::CURRENT
            },
            ..report(Written::Idle { reads: 1 })
        });
        assert!(
            fresh[0].starts_with("  lifecycle  fresh"),
            "the verdict leads the file's numbers: {fresh:?}"
        );
    }
}
