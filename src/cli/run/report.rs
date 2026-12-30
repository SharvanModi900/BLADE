//! Turning a finished call into what the caller reads: one text report on stdout, or one JSON document.
//!
//! Three shapes reach here from [`execute`](super::execute) — a call that answered, one the log replayed or
//! refused before it ran, and one the engine trapped — and all three print the same vocabulary of lines and
//! keys, because a script must be able to read a run without knowing which of the four outcomes it met. The
//! durable section (`memory`) is built here from the store's own numbers, so the report describes the
//! directory rather than the caller's intention.

use std::io::Write;

use crate::cli::Code;
use crate::cli::emit;
use crate::execution::Outcome;
use crate::execution::Trap;
use crate::experience::{Table, paint};
use crate::memory::Answer;
use crate::memory::Store;
use crate::transaction::Failure;
use crate::transaction::Transaction;
use crate::value::Value;

use super::state::{columns_of, resting};
use super::{Announce, Durable, EPHEMERAL, Judged, Remains, Written};

/// The answer, as text on stdout and as exactly one document in `--json` mode.
pub(super) fn report(
    ask: &Announce<'_>,
    outcome: &Outcome,
    remains: &Remains,
    compiled: &[serde_json::Value],
) -> Code {
    let &Announce {
        json,
        file,
        app,
        runtime,
        invocation,
        plan,
    } = ask;
    let ir = &runtime.ir;
    let columns = outcome
        .columns
        .iter()
        .map(|(field, values)| {
            serde_json::json!({
                "column": ir.symbol_path(*field),
                "values": values.iter().map(Value::render).collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>();
    let rendered = outcome
        .rendered
        .iter()
        .map(|repaint| {
            // `shows` is the sentence the execution engine used to build itself, and `rows` is the milestone's
            // reason for asking: which rows this repaint actually covers. Empty says the repaint is not shaped
            // per row — a heading's label, or a table's one fact about its set — and not that it found nothing.
            let covers = paint::rows(repaint).unwrap_or_default();
            serde_json::json!({
                "binding": ir.symbol_path(repaint.element),
                "shows": paint::shows(repaint),
                "rows": covers
                    .iter()
                    .map(|(obj, cell)| serde_json::json!({
                        "row": obj.to_string(),
                        "shows": paint::cell(cell),
                    }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>();
    let violations = outcome
        .violations
        .iter()
        .map(|(constraint, detail)| {
            serde_json::json!({
                "constraint": ir.symbol_path(*constraint),
                "detail": detail,
            })
        })
        .collect::<Vec<_>>();
    let given = invocation
        .arguments
        .iter()
        .map(|text| {
            let (name, value) = text.split_once('=').unwrap_or((text, ""));
            serde_json::json!({ "name": name, "given": value })
        })
        .collect::<Vec<_>>();
    // A command whose writes found no instance succeeds without changing anything, and that is worth one
    // line: the engine must not invent an instance to satisfy a plan, and the report must not read as
    // though a change happened. Whether "matched nothing" should *fail* the call is a rule a definition
    // would have to declare, and this build does not decide it silently.
    let notice = {
        let writes = ir
            .operation(plan)
            .map(|operation| operation.writes.clone())
            .unwrap_or_default();
        if !writes.is_empty() && remains.objects == 0 && remains.links == 0 {
            let named = writes
                .iter()
                .map(|effect| short(ir.symbol_path(effect.symbol())))
                .collect::<Vec<_>>()
                .join(", ");
            Some(format!(
                "the plan writes {named} and this call found no instance to write to, so it succeeded \
                 without changing anything"
            ))
        } else {
            None
        }
    };

    // A store that refused its write set makes the call undurable, and that is a different verdict: the
    // caller asked for state that survives and got state that does not. Reporting it as a plain success
    // would be the most expensive kind of lie this tool can tell.
    let undurable = remains
        .durable
        .as_ref()
        .is_some_and(|durable| not_durable(&durable.written));
    // Whether the file or an activation answered. Read off the write set rather than passed in, because the two
    // are one fact: a request the log replayed is exactly a call that staged nothing to commit — and a call that
    // ran has a write set for one of the four other outcomes to have happened to.
    let replayed = remains
        .durable
        .as_ref()
        .is_some_and(|durable| matches!(durable.written, Written::Replayed { .. }));
    // A key is only a promise once the log holds it. A commit carries it; a replay found it already there; a
    // discard, an idle call and a refusal all let it die with the records it was meant to travel with.
    let journaled = replayed
        || remains
            .durable
            .as_ref()
            .is_some_and(|durable| matches!(durable.written, Written::Committed(_)));
    let status = if replayed {
        "replayed"
    } else if undurable {
        "executed, not durable"
    } else {
        "executed"
    };
    // A replay prints the first call's columns and nothing else it showed, because a key record holds outputs
    // and no presentation. That belongs in the open rather than in a silent omission: the repaint lines are
    // missing, and a reader who was shown them a moment ago will notice.
    let notice = if replayed {
        Some(
            "the log answered this request, and only its outputs were journaled: this is the first call's \
             answer and not its whole report",
        )
    } else {
        notice.as_deref()
    };
    let verdict = if undurable { Code::Rejected } else { Code::Ok };

    if json {
        emit(serde_json::json!({
            "command": "run",
            "file": file,
            "app": ir.app.name,
            "version": ir.app.version.to_string(),
            "engine": runtime.engine.name(),
            "operation": invocation.operation,
            "identity": ir.symbol_path(plan),
            "status": status,
            "key": invocation.key,
            "key_journaled": invocation.key.map(|_| journaled),
            "replayed": replayed,
            "arguments": given,
            "value": outcome.value.as_ref().map(Value::render),
            "columns": columns,
            "rendered": rendered,
            "violations": violations,
            "cost": {
                "steps": outcome.steps,
                "peak_depth": outcome.peak_depth,
                "rows": outcome.rows,
                "recomputed": outcome.recomputed,
                "verified": outcome.verified,
                "answered": outcome.answered,
            },
            "limits": {
                "max_steps": runtime.limits.max_steps,
                "max_depth": runtime.limits.max_depth,
                "max_rows": runtime.limits.max_rows,
                "max_impact": runtime.limits.max_impact,
            },
            "state": { "objects": remains.objects, "links": remains.links },
            // Asked before the file's numbers, because it answers the question `--state` really poses: is this
            // directory even this application's, and what did finding out cost. `null` for a transient run, in
            // the same shape `memory` already has.
            "lifecycle": remains.durable.as_ref().map(|durable| durable.judged.json()),
            "memory": remains.durable.as_ref().map(durable_json),
            "notice": notice,
            "diagnostics": compiled,
            "note": (remains.durable.is_none()).then_some(EPHEMERAL),
        }));
        return verdict;
    }

    println!(
        "{status}  {}  on {app}  via {}",
        invocation.operation,
        runtime.engine.name()
    );
    if let Some(value) = outcome.value.as_ref() {
        println!("  answer     {}", value.render());
    }
    // A query with no rows still has declared columns, and printing four empty lines for them reads as a
    // table that lost its contents. One line says which columns were asked for and that none answered.
    let rows = outcome
        .columns
        .iter()
        .map(|(_, values)| values.len())
        .max()
        .unwrap_or(0);
    if rows == 0 && !outcome.columns.is_empty() {
        let names = outcome
            .columns
            .iter()
            .map(|(field, _)| short(ir.symbol_path(*field)))
            .collect::<Vec<_>>()
            .join(", ");
        // Plain ASCII: a Windows console without a UTF-8 code page mangles anything else, and this line is
        // read by people running the example on exactly that terminal.
        println!("  columns    {names} - answered nothing");
    }
    let width = columns
        .iter()
        .map(|column| column["column"].as_str().map(short).unwrap_or("").len())
        .max()
        .unwrap_or(0)
        .max(6);
    for column in &columns {
        let name = short(column["column"].as_str().unwrap_or(""));
        let values = column["values"]
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .map(|value| value.as_str().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        if values.is_empty() {
            continue;
        }
        println!("  {name:<width$}  {values}", width = width);
    }
    if !outcome.rendered.is_empty() {
        // One `repaints` label for the block instead of one per binding: what a write reached repeats the same two
        // fields down a page, so they read as columns and a person scans the values instead of re-reading the word
        // `repaint` on every line. The table nests under the label the way the audit's history does, so a report is
        // labelled sections rather than a wall of repeated prefixes.
        println!(
            "  repaints   {} binding(s) this write reached:",
            outcome.rendered.len()
        );
        let mut reached = Table::new(&["binding", "value"], &[false, false]);
        for repaint in &outcome.rendered {
            let shows = paint::shows(repaint);
            reached.push(&[short(ir.symbol_path(repaint.element)), &shows]);
        }
        for line in reached.draw("    ", None) {
            println!("{line}");
        }
    }
    for (constraint, detail) in &outcome.violations {
        // Warning-severity rules do not fail the call, so they must not be invisible either: the
        // definition decided the severity, and this is where that decision shows up.
        println!(
            "  warning    {}: {detail}",
            short(ir.symbol_path(*constraint))
        );
    }
    println!(
        "  cost       {} step(s), depth {}, {} row(s), {} recompute, {} verify, {} answered",
        outcome.steps,
        outcome.peak_depth,
        outcome.rows,
        outcome.recomputed,
        outcome.verified,
        outcome.answered
    );
    println!(
        "  state      {} object(s), {} link(s)",
        remains.objects, remains.links
    );
    // Asked first, before the file's numbers, because it answers the question that made the caller type
    // `--key` at all: did the log already know about this?
    if let Some(said) = key_line(invocation, remains) {
        println!("  key        {said}");
    }
    if let Some(durable) = &remains.durable {
        for line in durable_lines(durable) {
            println!("{line}");
        }
    }
    if let Some(notice) = &notice {
        println!("  notice     {notice}");
    }
    if remains.durable.is_none() {
        println!("# {EPHEMERAL}");
    }
    verdict
}

/// Which request this call was, and whether the log now knows about it.
///
/// Five sentences because there are five things a file can say about a key, and the quiet one matters most: a
/// call that committed no records journals no key either, so the retry the caller is protecting against would
/// run for real. Saying that is worth more than a `replayed: false` a reader may misread as a promise.
fn key_line(invocation: &super::Invocation<'_>, remains: &Remains) -> Option<String> {
    let key = invocation.key?;
    let written = &remains.durable.as_ref()?.written;
    Some(match written {
        Written::Replayed { .. } => format!(
            "'{key}' was answered before: the log holds that answer and this call added no byte"
        ),
        Written::Committed(_) => format!(
            "'{key}' is journaled ahead of this call's records, so a repeat will be answered from the file"
        ),
        Written::Idle { .. } => format!(
            "'{key}' was not journaled: this call staged no records, so asking again runs again"
        ),
        Written::Discarded { .. } => format!(
            "'{key}' died with the records it was meant to travel with, so asking again runs again"
        ),
        Written::Refused(_) => format!(
            "'{key}' was refused with the rest of this call's write set, so asking again runs again"
        ),
    })
}

/// A request the log had already answered, reported as the call it stands in for.
///
/// The receipt is the first call's — same columns, same values, same identity — because the promise is that the
/// caller gets its answer and not a second effect. What a replay is *not* is a re-render: a key record holds
/// outputs and no presentation, so the repaints are absent and the cost is zero, which is the truth rather than
/// an omission.
pub(super) fn answered(
    ask: &Announce<'_>,
    answer: &Answer,
    store: &Store,
    judged: Judged,
    compiled: &[serde_json::Value],
) -> Code {
    let outcome = Outcome {
        operation: Some(ask.plan),
        columns: columns_of(&answer.outputs),
        ..Default::default()
    };
    let remains = resting(
        store,
        Written::Replayed {
            key: ask.invocation.key.unwrap_or_default().to_string(),
        },
        None,
        judged,
    );
    report(ask, &outcome, &remains, compiled)
}

/// A key the log refused before the call ran, because it already meant another request.
///
/// There is no activation to describe, so this report carries no columns and no cost — what it holds is the
/// code, the sentence naming the two requests that collided, and the store's numbers proving the collision cost
/// nothing. Exit `1` rather than `2`: the command line was well-formed and the answer is no, and `retry` says
/// what the caller has to change, which for `UAR055` is the key and not the state.
pub(super) fn conflicted(
    ask: &Announce<'_>,
    failure: &Failure,
    window: &Transaction,
    store: &Store,
    judged: Judged,
    compiled: &[serde_json::Value],
) -> Code {
    let &Announce {
        json,
        file,
        app,
        runtime,
        invocation,
        plan,
    } = ask;
    let refusal = super::Refusal::of(failure, window, 0);
    let retry = refusal.retry;
    let said = refusal.problem.clone();
    let remains = resting(store, Written::Refused(refusal), None, judged);
    if json {
        emit(serde_json::json!({
            "command": "run",
            "file": file,
            "app": runtime.ir.app.name,
            "version": runtime.ir.app.version.to_string(),
            "engine": runtime.engine.name(),
            "operation": invocation.operation,
            "identity": runtime.ir.symbol_path(plan),
            "key": invocation.key,
            "key_journaled": false,
            "replayed": false,
            "status": "refused",
            "conflict": {
                "code": said.code,
                "location": said.location.to_string(),
                "detail": said.message,
                "help": said.hint,
                "retry": retry,
            },
            "state": { "objects": remains.objects, "links": remains.links },
            "lifecycle": remains.durable.as_ref().map(|durable| durable.judged.json()),
            "memory": remains.durable.as_ref().map(durable_json),
            "diagnostics": compiled,
        }));
        return Code::Rejected;
    }
    // The problem belongs on stderr and the verdict on stdout, exactly as a refused call does.
    let _ = writeln!(std::io::stderr(), "{said}");
    println!(
        "refused  {}  on {app}  via {}",
        invocation.operation,
        runtime.engine.name()
    );
    println!(
        "# nothing ran: this key already belongs to another request, so the answer the log holds is not \
         this call's"
    );
    if let Some(durable) = &remains.durable {
        for line in durable_lines(durable) {
            println!("{line}");
        }
    }
    Code::Rejected
}

/// A durable run, as data. Every field is read back from the store after the commit rather than remembered
/// from before it, so the document describes the directory and not the caller's intention.
pub(super) fn durable_json(durable: &Durable) -> serde_json::Value {
    let recovered = &durable.recovered;
    serde_json::json!({
        "dir": durable.dir,
        "version": durable.version,
        "commits": durable.commits,
        "journal_bytes": durable.journal_bytes,
        "written": match &durable.written {
            Written::Idle { reads } => serde_json::json!({
                "outcome": "nothing to write",
                "records": 0,
                "reads": reads,
                "reason": "a call that writes nothing takes no version, so it cannot conflict",
            }),
            Written::Discarded { records, undo } => serde_json::json!({
                "outcome": "discarded",
                "records": records,
                "undo_proved": undo.is_none(),
                "detail": undo,
            }),
            Written::Committed(receipt) => serde_json::json!({
                "outcome": "committed",
                "records": receipt.records,
                "read_version": receipt.believed,
                "version": receipt.version,
                "frame_bytes": receipt.frame_bytes,
                "reads": receipt.reads,
                "derived": receipt.derived,
            }),
            Written::Refused(refusal) => serde_json::json!({
                "outcome": "refused",
                "code": refusal.problem.code,
                "retry": refusal.retry,
                "records": refusal.records,
                "reads": refusal.reads,
                "conflicts": refusal.conflicts,
                "location": refusal.problem.location.to_string(),
                "detail": refusal.problem.message,
                "help": refusal.problem.hint,
                "movements": refusal.movements,
                "caveat": refusal.caveat,
                "undo_proved": refusal.undo.is_none(),
                "undo": refusal.undo,
            }),
            // No write set, because no activation. The answer this call is being given was made durable by an
            // earlier one, and the file has not grown since: that is the whole of what this variant claims.
            Written::Replayed { key } => serde_json::json!({
                "outcome": "replayed",
                "key": key,
                "records": 0,
                "reads": 0,
                "reason": "the log had already answered this request, so it ran no instruction, took no \
                           version and wrote no byte",
            }),
        },
        // The one difference from a definition that is reported and never refused: same application, same
        // schema, different behaviour. Printed apart from `written` because it belongs to the directory and not
        // to this call — a replay and a refusal carry it just as truly.
        "logic_changed": durable.judged.logic_changed,
        "recovered": {
            "checkpoint": recovered.checkpoint.as_ref().map(|path| path.display().to_string()),
            "checkpoint_version": recovered.checkpoint_version,
            "replayed": recovered.replayed,
            "records": recovered.records,
            "torn": recovered.torn.clone(),
            "refused_checkpoints": recovered
                .refused
                .iter()
                .map(|(path, why)| serde_json::json!({ "file": path.display().to_string(), "reason": why }))
                .collect::<Vec<_>>(),
        },
        // Only a commit has a `reactive` section, and its absence is the claim: a call that wrote nothing
        // reached nothing, and a refused write set invalidates no answer.
        "reactive": durable.reactive.as_ref().map(|reactive| {
            serde_json::json!({
                "changes": reactive.changes,
                "reached": reactive.reached,
                "invalidated": reactive.invalidated,
                "why": reactive.why,
            })
        }),
    })
}

/// The same facts as lines, in the column layout the rest of the report uses. Built here rather than
/// inlined so the text and JSON forms have exactly one source.
pub(super) fn durable_lines(durable: &Durable) -> Vec<String> {
    let mut lines = vec![
        // The verdict first, because it is the older fact: this is what the directory turned out to be before
        // this call did anything to it, and it is the same line `memory` prints for the same directory.
        durable.judged.line(),
        format!(
            "  memory     version {}, {} transaction(s), {} byte(s) in '{}'",
            durable.version, durable.commits, durable.journal_bytes, durable.dir
        ),
        format!("  written    {}", written_line(&durable.written)),
    ];
    // Named right under the file's numbers, because it is a claim about the file: these bytes were written by a
    // build whose behaviour differs from this one. A warning and not a refusal, which is why it is a line and
    // not an exit code.
    if durable.judged.logic_changed {
        lines.push(format!(
            "  warning    [UAR046] {}",
            crate::cli::LOGIC_CHANGED
        ));
    }
    if let Some(reactive) = &durable.reactive {
        lines.push(format!(
            "  reactive   {} change(s) reached {} answer(s); {} cached answer(s) dropped",
            reactive.changes, reactive.reached, reactive.invalidated
        ));
        for why in &reactive.why {
            lines.push(format!("  because    {why}"));
        }
    }
    let recovered = &durable.recovered;
    let from = match &recovered.checkpoint {
        Some(path) => format!(
            "checkpoint {} at version {}",
            path.display(),
            recovered.checkpoint_version
        ),
        None => "the beginning of the log".to_string(),
    };
    lines.push(format!(
        "  recovered  {from}, then {} transaction(s) / {} record(s)",
        recovered.replayed, recovered.records
    ));
    if let Some(torn) = &recovered.torn {
        lines.push(format!("  torn tail  {torn}"));
    }
    for (path, why) in &recovered.refused {
        lines.push(format!("  refused    {}: {why}", path.display()));
    }
    lines.extend(proof_lines(&durable.written));
    lines
}

/// The lines that explain a decision the caller did not want: a discard whose proof failed, and a refusal that
/// has to be read before it can be acted on.
///
/// Kept out of [`written_line`] because a headline has to stay one line — `uar run … | Select-String REFUSED`
/// is how this output gets used — while the sentence, the moved facts and the remedy belong under it.
pub(super) fn proof_lines(written: &Written) -> Vec<String> {
    let mut lines = Vec::new();
    let refusal = match written {
        Written::Discarded {
            undo: Some(error), ..
        } => {
            lines.push(format!(
                "  undo       the discard could not be proved: {error}"
            ));
            return lines;
        }
        Written::Refused(refusal) => refusal,
        _ => return lines,
    };
    lines.push(format!("  detail     {}", refusal.problem.message));
    if let Some(hint) = &refusal.problem.hint {
        lines.push(format!("  help       {hint}"));
    }
    // Named before the list, because an empty list is the case most likely to be misread: the version moved,
    // and the facts this call read may all still be true of the state the log now holds.
    lines.push(format!(
        "  basis      the read set held {} fact(s); {} of them disagree with the log now",
        refusal.reads, refusal.conflicts
    ));
    for movement in &refusal.movements {
        lines.push(format!("  moved      {movement}"));
    }
    if let Some(caveat) = &refusal.caveat {
        lines.push(format!("  caveat     {caveat}"));
    }
    if let Some(error) = &refusal.undo {
        lines.push(format!(
            "  undo       the discard could not be proved: {error}"
        ));
    }
    lines.push(format!(
        "  retry      {}",
        if refusal.retry {
            "yes - the remedy is on the caller's side, and the help line says which"
        } else {
            "no - asking again gets the same answer; the help line says what has to change first"
        }
    ));
    lines
}

/// Whether this write set leaves the caller with an answer that dies with the process.
///
/// A decision worth naming, because it is the one place the CLI separates *the call worked* from *the call is
/// durable*: a refusal, and a rollback that could not prove the log still holds the version the window read
/// (part of the call may have reached the file after all), both belong to the second group.
///
/// A replay is not in that group, and the reason is worth the sentence: nothing was staged, so nothing could
/// fail to be durable. The effect the caller asked for is in the file already, which is the only kind of
/// durability `--key` was ever promising.
pub(super) fn not_durable(written: &Written) -> bool {
    matches!(
        written,
        Written::Refused(_) | Written::Discarded { undo: Some(_), .. }
    )
}

pub(super) fn written_line(written: &Written) -> String {
    match written {
        Written::Idle { .. } => "nothing: this call read, so it took no version".to_string(),
        // The engine restores the store it was handed before it returns a trap, so by the time this line is
        // printed there is usually nothing left to discard here. The rollback still runs — a host that failed
        // to restore one is exactly the case a second guard is for — and a non-zero count says that happened.
        Written::Discarded { records: 0, .. } => {
            "nothing: the activation was undone and the log was never written".to_string()
        }
        Written::Discarded { records, .. } => {
            format!("{records} record(s) discarded here; the log is untouched")
        }
        Written::Committed(receipt) => format!(
            "{} record(s) committed: read version {}, produced {}, {} frame byte(s), {} read fact(s) \
             validated",
            receipt.records, receipt.believed, receipt.version, receipt.frame_bytes, receipt.reads
        ),
        Written::Refused(refusal) => format!(
            "REFUSED [{}] - {} record(s) gained no transaction and the file is unchanged",
            refusal.problem.code, refusal.records
        ),
        Written::Replayed { key } => format!(
            "nothing: the log had already answered '{key}', so this call took no version and wrote no byte"
        ),
    }
}

/// A call that did not happen, and the proof that nothing half-happened either.
pub(super) fn refused(
    ask: &Announce<'_>,
    trap: &Trap,
    remains: &Remains,
    compiled: &[serde_json::Value],
) -> Code {
    let &Announce {
        json,
        file,
        app,
        runtime,
        invocation,
        plan,
    } = ask;
    if json {
        emit(serde_json::json!({
            "command": "run",
            "file": file,
            "app": runtime.ir.app.name,
            "version": runtime.ir.app.version.to_string(),
            "engine": runtime.engine.name(),
            "operation": invocation.operation,
            "identity": runtime.ir.symbol_path(plan),
            "status": "refused",
            "trap": trap_json(trap),
            "state": { "objects": remains.objects, "links": remains.links },
            "lifecycle": remains.durable.as_ref().map(|durable| durable.judged.json()),
            "memory": remains.durable.as_ref().map(durable_json),
            "diagnostics": compiled,
            "note": (remains.durable.is_none()).then_some(EPHEMERAL),
        }));
        return Code::Rejected;
    }
    // The problem belongs on stderr and the verdict on stdout, exactly as a rejected definition does, so
    // that `uar run … > report` keeps holding one answer.
    let _ = writeln!(std::io::stderr(), "{trap}");
    println!(
        "refused  {}  on {app}  via {}",
        invocation.operation,
        runtime.engine.name()
    );
    println!(
        "# the call was rolled back whole: {} object(s) and {} link(s) remain",
        remains.objects, remains.links
    );
    if let Some(durable) = &remains.durable {
        for line in durable_lines(durable) {
            println!("{line}");
        }
    }
    Code::Rejected
}

pub(super) fn trap_json(trap: &Trap) -> serde_json::Value {
    serde_json::json!({
        "code": trap.kind.code(),
        "location": trap.at.to_string(),
        "instruction": trap.op,
        "detail": trap.detail,
    })
}

/// The part a person wrote, which is the last segment of the identity. The full path belongs in the JSON,
/// where an identity is being checked rather than read.
fn short(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}
