//! Reading back what the state and the Reactive region became once a call has ended.
//!
//! These are the durable half of a report: how much of the state survives the process, what a committed write
//! set owed the cached answers, and the column/value forms a key record holds. They read the store after the
//! call rather than remembering it before, so the numbers describe the directory and not the caller's intention.

use crate::execution::Outcome;
use crate::execution::Runtime;
use crate::identity::SymbolId;
use crate::memory::Binding;
use crate::memory::Store;
use crate::transaction::Receipt;
use crate::value::Value;

use super::{Durable, Judged, Reactive, Remains, Written};

/// The state as this process leaves it, together with what became of the records it was handed.
///
/// The committed halves and not the working one: these are the numbers a second process could read back from the
/// directory after this one exits. That is also why a replay reports through here — the version and the byte
/// count a repeat leaves alone are the evidence, and evidence about a file has to be read off the file.
pub(super) fn resting(
    store: &Store,
    written: Written,
    reactive: Option<Reactive>,
    judged: Judged,
) -> Remains {
    Remains {
        objects: store.state().objects(),
        links: store.state().links(),
        durable: Some(Durable {
            dir: store.dir().display().to_string(),
            version: store.version(),
            commits: store.commits(),
            journal_bytes: store.journal_bytes(),
            recovered: store.recovery().clone(),
            reactive,
            judged,
            written,
        }),
    }
}

/// What the call answered, in the one form a key record holds: one value per declared output.
///
/// A column of several rows becomes a single `Value::List` rather than several entries, because the record's
/// shape is the operation's signature and not the state's. Storing a row per value would make the answer claim
/// *these instances existed*, which a replay has no business repeating.
pub(super) fn recorded(outcome: &Outcome) -> Vec<Binding> {
    outcome
        .columns
        .iter()
        .map(|(field, values)| {
            (
                *field,
                if values.len() == 1 {
                    values[0].clone()
                } else {
                    Value::List(values.iter().cloned().collect())
                },
            )
        })
        .collect()
}

/// The stored answer, rebuilt as the report's columns. The inverse of [`recorded`].
pub(super) fn columns_of(outputs: &[Binding]) -> Vec<(SymbolId, Vec<Value>)> {
    outputs
        .iter()
        .map(|(field, value)| {
            (
                *field,
                match value {
                    Value::List(items) => items.to_vec(),
                    other => vec![other.clone()],
                },
            )
        })
        .collect()
}

/// Ask the Dependency Engine what the write set the log just accepted reaches, and let the store settle it.
///
/// The schedule is rebuilt here rather than carried out of the activation, because the two are claims about
/// different things: the runtime scheduled the facts *as the plan wrote them*, at the version the call read
/// from, and this is the closure of the records the log now acknowledges. They agree because the plan is
/// honest about its writes, and saying so from the receipt is what makes the report checkable — a caller can
/// replay the same question against the same graph after the process that answered it has exited.
///
/// A refused closure is reported, never trimmed. `reached` is then how far the engine got before it stopped,
/// which is the number a caller has to raise `--max-impact` against; `invalidated` stays zero, because a
/// schedule that was never decided is not a decision to throw answers away with.
pub(super) fn reacted(runtime: &Runtime, store: &mut Store, receipt: &Receipt) -> Reactive {
    let ir = &runtime.ir;
    let graph = &runtime.image.graph;
    // The graph's own order is the plan this question has: the operation's recompute list was spent inside the
    // activation, and what is being asked now is what the durable records oblige, not what the call was told.
    match graph.schedule(
        ir,
        &receipt.changes,
        graph.order(),
        runtime.limits.max_impact,
        &*store,
    ) {
        Ok(schedule) => Reactive {
            changes: schedule.changes(),
            reached: schedule.reached(),
            invalidated: store.settle(&schedule.answers()),
            why: schedule.describe(ir),
        },
        Err(refusal) => Reactive {
            changes: receipt.changes.len(),
            reached: match &refusal {
                crate::dependency::Refusal::Impact { reached, .. } => *reached,
                _ => 0,
            },
            invalidated: 0,
            why: vec![refusal.describe(ir)],
        },
    }
}

/// Sweep what a committed write set made untrue, and say how much went and why.
///
/// `ui --press` asks for this: a frame painted over a store still holding cached answers the press invalidated
/// would show the state the button replaced rather than the one the log now acknowledges. Wrapping
/// [`reacted`] rather than repeating it is the point — one schedule, one order, one impact budget for both
/// commands, so a `uar run` and a `uar ui --press` of the same operation cannot owe the derived answers
/// different amounts of work.
pub(crate) fn settle(
    runtime: &Runtime,
    store: &mut Store,
    receipt: &Receipt,
) -> (usize, usize, Vec<String>) {
    let swept = reacted(runtime, store, receipt);
    (swept.reached, swept.invalidated, swept.why)
}
