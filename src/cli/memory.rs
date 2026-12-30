//! `uar memory <file> --state <dir> [--keep <n>]` — what a store holds, read back from the file.
//!
//! # Why this is a command and not a flag on `run`
//!
//! `run` answers what an activation did. This answers what a *directory* is, and the difference is the whole
//! point: a process that has just committed is holding a state in memory and could report anything it likes.
//! The only evidence that milestone 4's promises are kept is a second process that opens the file cold,
//! recovers the graph from the checkpoint and the journal, re-derives the indexes, and says whether the
//! numbers agree. That is what this command is, so §5's "restart and recover the exact committed state" is
//! checkable from a terminal rather than only from inside a test binary.
//!
//! # What it checks, and what it refuses to claim
//!
//! | check | what it would catch |
//! |---|---|
//! | the header against this definition | another application's directory, a moved schema, a changed identity scheme |
//! | the header's definition fingerprint against this build's | behaviour that changed while the state stayed — warned about, never refused (`UAR046`) |
//! | every frame's checksum and version | a torn tail, a spliced log, a transaction that lied about its contents |
//! | every frame's stated belief | two transactions that each believed they were first, which is a log holding two histories |
//! | the checkpoint's digest and the log's tail | a checkpoint that is ahead of, or disagrees with, its journal |
//! | a second replay from the log alone | a checkpoint whose state is not the state the transactions produce |
//! | rebuilding the derived answers | an index that survived into the file, which would make it a fact |
//!
//! It reports; it never repairs. There is no `--fix`: a store whose log has a bad frame in the middle cannot
//! be made honest by deleting that frame, because every transaction after it was written assuming the fact it
//! carried. The only safe action is to stop and say which byte offset stopped making sense, which is what
//! this command does with the memory codes (UAR030…UAR045) and, since milestone 5, the transaction codes
//! (UAR050…UAR054) that describe a log whose frames each parse but do not add up to one history.
//!
//! `--keep <n>` is the one exception, and it is a different kind of act rather than the same one under a new name:
//! it removes *recovery points*, which are derived in the durability sense — the journal plus replay always
//! produces the same state — so deleting one costs work and never costs truth. It goes through the Lifecycle
//! Engine's [`retain`] like every other pruning in this build, is applied only after every check in the table
//! above has passed, and is reported in its own block with the floor that was applied. No path here rewrites,
//! truncates or reorders a record, and there is still no `--fix`.
//!
//! The definition is still required even though none of the checks need it: a journal of fingerprints is
//! unreadable without the symbol table that named them, so the records would be reported as `a3f1…` where a
//! person needs `set product-3.price = 12.50`.
//!
//! # What it does not decide either
//!
//! The first check in the table above belongs to the Lifecycle Engine. This command reads the header the file
//! states — as its own records make it, since a store's version is a fact in the log and not a byte above it —
//! asks [`classify`] what the directory is relative to this definition, and refuses before interpreting a
//! single record: the same call `run` and `ui` make through
//! [`startup`](crate::lifecycle::startup::startup), reaching the same word for the same bytes. It cannot use
//! `startup` itself, because `startup` hands back a *handle* and this command's whole claim is that no process is
//! holding the log it is describing.
//!
//! `--keep` is the one case that claim is relaxed for, and honestly: pruning needs the handle that
//! [`retain`] takes. So a `memory` run that only reports reads the directory the way it always has, and a run
//! asked to prune opens a handle after the report has been proved — which is also why the retention block can
//! state the version and digest the log proved rather than the ones this process believes.

use std::path::Path;

use crate::cli::{Code, emit, lifecycle_json, lifecycle_line, refused_json};
use crate::definition::ir::ApplicationIr;
use crate::diagnostic::Diagnostic;
use crate::experience::Table;
use crate::lifecycle::{
    Failure, Opening, Retained, SnapshotPolicy, Verdict, classify, expect, retain,
};
use crate::memory::{Audit, Error, Graph, Indexes, Journal, Schema, Store, StoreHeader};
use crate::transaction::isolation;

/// How many committed transactions a report describes. A store with ten thousand commits is not served by a
/// report that prints all of them, and the ones a person wants are the recent ones.
const RECENT: usize = 5;

/// The verdict as this command states it: the one word `run` prints for the same directory, with the refusing
/// code beside it when the word is `refused`.
fn verdict_json(verdict: &Verdict) -> serde_json::Value {
    match verdict {
        Verdict::Refused(failure) => refused_json(failure),
        verdict => lifecycle_json(verdict.word(), SnapshotPolicy::CURRENT),
    }
}

/// What `--keep` produced, kept apart from the audit because it is a second question about the same directory:
/// the audit asks what the file holds, retention says what this command was allowed to remove from it.
enum Kept {
    /// The checkpoints went, with the numbers [`retain`] proved.
    Done(Retained),
    /// Nothing went, because the ask or the directory refused it. The report still describes the store as it
    /// stands, which is the whole point of a command that reports before it maintains.
    Refused(Failure),
}

/// Who was asked, about which directory, and what the compile pass already said.
///
/// Five values every `memory` document repeats. Gathered into one place because a refusal and a verified audit are
/// two reports of the same question, and the half that identifies the request must not drift between them.
struct Asked<'a> {
    json: bool,
    file: &'a str,
    dir: &'a Path,
    ir: &'a ApplicationIr,
    /// What this build requires the directory's header to claim — printed in a refusal beside what the file
    /// actually states, which is the comparison a person needs in order to act on the refusal.
    header: StoreHeader,
    compiled: &'a [serde_json::Value],
}

/// A store's own verdict, in the same shape a compile-time diagnostic already uses, so that `--json` has one
/// kind of problem to read rather than two.
pub(super) fn report(
    json: bool,
    file: &str,
    dir: &Path,
    ir: &ApplicationIr,
    rejected: bool,
    compiled: &[serde_json::Value],
    keep: Option<usize>,
) -> Code {
    if rejected {
        // Every record below is described against this definition. An audit of a store whose identities come
        // from a definition the checker refused would name concepts that do not exist.
        if json {
            emit(serde_json::json!({
                "command": "memory",
                "file": file,
                "app": ir.app.name,
                "version": ir.app.version.to_string(),
                "store": dir.display().to_string(),
                "status": "not audited",
                "accepted": false,
                // No verdict, because no directory was weighed: the definition itself was refused, and every
                // answer below depends on one. `null` rather than absent, so a consumer sees the same key in
                // every `memory` document and never mistakes an older build for a different outcome.
                "lifecycle": serde_json::Value::Null,
                "reason": "the definition was not accepted, so the identities in the journal have no names",
                "diagnostics": compiled,
            }));
        } else {
            println!("# no audit: the definition was not accepted");
        }
        return Code::Rejected;
    }
    let asked = Asked {
        json,
        file,
        dir,
        ir,
        header: expect(ir),
        compiled,
    };
    let header = &asked.header;
    // The verdict comes first, and from the few bytes at the head of the file rather than from the records past
    // them: a directory that is another application's is settled before a single one of them is interpreted
    // against identities the file has no business supplying. Same `classify` as the other two commands, so the
    // same contradiction reaches the caller in the same sentence.
    // The effective header, which is the only one a verdict about a version can be weighed against: a store this
    // build carried says so in its records and not in the bytes at its head. Reading the raw header here would
    // make `memory` report a migrated store as one still needing the step, contradicting `run` about a directory
    // both of them opened.
    let verdict = match Journal::effective(&Store::journal_path(dir)) {
        Ok(stored) => classify(&stored, ir, Opening::READ),
        // Nothing readable to classify. The store's own words about the file are the refusal, reported under the
        // same verdict vocabulary rather than as a separate kind of failure.
        Err(error) => Verdict::Refused(Failure::Store(error)),
    };
    if let Verdict::Refused(failure) = &verdict {
        return damaged(&asked, &verdict, failure.diagnostic());
    }
    let audit = match Store::audit(dir, header) {
        Ok(audit) => audit,
        Err(error) => {
            return damaged(&asked, &verdict, error.diagnostic());
        }
    };
    let checks = match check(dir, header, &audit, &Schema::of(ir)) {
        Ok(checks) => checks,
        Err(error) => {
            return damaged(&asked, &verdict, error.diagnostic());
        }
    };
    // `Some(false)` is the case the open path cannot see: the directory's two files each parse, and they
    // disagree about what the state is. That is not a store to hand to an application.
    if checks.agrees == Some(false) {
        let error = Error::new(
            crate::memory::Kind::DigestMismatch,
            crate::diagnostic::Loc::field(["store", "checkpoint"]),
            "audit",
            "replaying the whole journal produces a different state than the newest checkpoint plus its \
             tail: these files are one directory but not one history",
        );
        return damaged(&asked, &verdict, error.diagnostic());
    }
    // Milestone 5's check, and the only one here that a corrupt byte cannot cause: the log is not just a
    // sequence of frames that each checksum correctly, it is a sequence of *beliefs*, and the transaction that
    // produced version n must have read from n-1. A frame where that arithmetic fails is two writers who each
    // believed they were first, and the state the log describes is the one the loser never saw.
    let promises = match isolation::history(&audit.log.frames) {
        Ok(promises) => promises,
        Err(error) => {
            return damaged(&asked, &verdict, error.diagnostic());
        }
    };

    let (objects, links, cells, edge_cells) = audit.counts();
    // The header's fifth field is the one difference between a state and a definition that is reported and not
    // refused, and an audit is the better place to say it: `run` can only warn about the store it opened itself,
    // while this reads a directory no process is holding. Same application, same schema, different behaviour — a
    // fact about the file, so it belongs beside the file's other facts. See `UAR046`.
    let moved = audit.header.logic_changed(header);
    let digest = match audit.digest() {
        Ok(digest) => digest,
        Err(error) => {
            return damaged(&asked, &verdict, error.diagnostic());
        }
    };
    let history = audit
        .recent(RECENT)
        .iter()
        .map(|frame| {
            (
                frame.version,
                frame.expects,
                frame
                    .records
                    .iter()
                    .map(|record| record.describe(ir))
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();

    // Retention comes last and only here: every check above has passed, so the directory about to be pruned is one
    // whose log was just replayed and whose state was just digested. What the asked-for number may mean is the
    // Lifecycle Engine's decision, not this command's, which is why the block below reports a floor as well as a
    // count.
    let retained = keep.map(|keep| match Store::open(dir, header) {
        Err(error) => Kept::Refused(Failure::Store(error)),
        Ok(mut handle) => match retain(&mut handle, keep) {
            Ok(kept) => Kept::Done(kept),
            Err(failure) => Kept::Refused(failure),
        },
    });
    let refused = matches!(retained, Some(Kept::Refused(_)));

    if json {
        emit(serde_json::json!({
            "command": "memory",
            "file": file,
            "app": ir.app.name,
            "version": ir.app.version.to_string(),
            "store": dir.display().to_string(),
            "status": "verified",
            "accepted": true,
            // What this directory turned out to be, in the word `run` and `ui` would have printed for it. The
            // audit below says whether the file can be believed; this says whether it was ever this
            // application's to begin with, which is the older of the two questions.
            "lifecycle": verdict_json(&verdict),
            "header": {
                "format": audit.header.format,
                "app": format!("{:x}", audit.header.app),
                // Where the store *is*, which is the question a reader of a header block is asking. The version
                // the header frame states is where it was created, and that belongs in `migration` below.
                "schema": audit.reached.to_string(),
                "identity_scheme": audit.header.identity_scheme,
                "definition": format!("{:016x}", audit.header.definition),
                "logic_changed": moved,
            },
            // Absent-by-value (`null`) for a store that was never carried, so one shape serves both. A migration
            // is a fact in the log, which is why this block can state the created version and the reached one at
            // once: no byte above the records had to change for the second number to be true.
            "migration": (!audit.migrations.is_empty()).then(|| serde_json::json!({
                "created": audit.header.version.to_string(),
                "reached": audit.reached.to_string(),
                "transactions": audit.carried_by(),
                "steps": audit
                    .migrations
                    .iter()
                    .map(|(from, to)| serde_json::json!({
                        "from": from.to_string(),
                        "to": to.to_string(),
                    }))
                    .collect::<Vec<_>>(),
            })),
            // Printed apart from the header it comes from so that a reader looking for problems finds one list,
            // and apart from `failure` because nothing here failed: the store is whole and openable.
            "warning": moved.then(|| serde_json::json!({
                "severity": "warning",
                "code": crate::diagnostic::code::MEM_LOGIC_CHANGED,
                "message": crate::cli::LOGIC_CHANGED,
            })),
            "journal": {
                "version": audit.version,
                "commits": audit.commits,
                "records": audit.records,
                "bytes": audit.journal_bytes,
                // Printed only when it holds: every frame's stated belief matched the version before it.
                "sequence": "unbroken",
            },
            "state": {
                "objects": objects,
                "links": links,
                "cells": cells,
                "edge_cells": edge_cells,
                "digest": format!("{digest:016x}"),
            },
            "recovery": {
                "checkpoint": audit.recovery.checkpoint.as_ref().map(|path| path.display().to_string()),
                "checkpoint_version": audit.recovery.checkpoint_version,
                "replayed": audit.recovery.replayed,
                "records": audit.recovery.records,
                "torn": audit.recovery.torn.clone(),
                "refused_checkpoints": audit
                    .recovery
                    .refused
                    .iter()
                    .map(|(path, why)| serde_json::json!({
                        "file": path.display().to_string(),
                        "reason": why,
                    }))
                    .collect::<Vec<_>>(),
            },
            "derived": {
                "written": false,
                "rebuilt_from": audit.version,
                "entries": checks.entries,
                "sections": {
                    "forward": checks.sections.0,
                    "reverse": checks.sections.1,
                    "holders": checks.sections.2,
                },
                "digest": format!("{:016x}", checks.digest),
                "agrees_with_full_replay": checks.agrees,
            },
            "schema": "authorised",
            // `null` when nothing was asked for, so one document shape serves the report and the maintenance act.
            "retention": retained.as_ref().map(|kept| match kept {
                Kept::Done(kept) => serde_json::json!({
                    "status": "pruned",
                    "asked": kept.asked,
                    "floor": kept.floor,
                    // True when the ask was below the floor, which is the case a caller must be able to see:
                    // a report saying `kept 2` for `--keep 0` without this would read as though the ask won.
                    "clamped": kept.clamped(),
                    "kept": kept.kept,
                    "removed": kept.removed,
                    "believed": kept.believed,
                    "version": kept.version,
                    "digest": format!("{:016x}", kept.digest),
                    "journal_bytes": kept.journal_bytes,
                }),
                Kept::Refused(failure) => {
                    let problem = failure.diagnostic();
                    serde_json::json!({
                        "status": "refused",
                        "asked": keep,
                        "failure": {
                            "severity": problem.severity.as_str(),
                            "code": problem.code,
                            "location": problem.location.to_string(),
                            "message": problem.message,
                            "hint": problem.hint,
                        },
                        "note": "nothing was removed: a store is only pruned once its log has been replayed",
                    })
                }
            }),
            "history": history
                .iter()
                .map(|(version, expects, records)| serde_json::json!({
                    "version": version,
                    "expected": expects,
                    "records": records,
                }))
                .collect::<Vec<_>>(),
            "diagnostics": compiled,
        }));
        // The store was audited and is whole, so a refused prune is the only thing that can make this document
        // report a failure — and it must, in both output modes or a script reading JSON would see success where
        // a person reading text sees the ask that did not happen.
        return if refused { Code::Rejected } else { Code::Ok };
    }

    println!(
        "verified  '{}' at version {} ({} transaction(s), {} record(s), {} byte(s))",
        dir.display(),
        audit.version,
        audit.commits,
        audit.records,
        audit.journal_bytes
    );
    println!(
        "{}",
        lifecycle_line(verdict.word(), SnapshotPolicy::CURRENT)
    );
    if !audit.migrations.is_empty() {
        println!(
            "  migration  created at {}, migrated to {} by {} transaction(s)",
            audit.header.version,
            audit.reached,
            audit.carried_by()
        );
    }
    println!(
        "  state      {objects} object(s), {links} link(s), {cells} cell(s), {edge_cells} edge attribute(s)"
    );
    println!("  digest     {digest:016x}");
    match &retained {
        Some(Kept::Done(kept)) => println!("{}", kept.line()),
        Some(Kept::Refused(failure)) => println!("  retention  refused: {failure}"),
        None => {}
    }
    println!(
        "  schema     every stored field is declared, none of them derived, and each still fits its type"
    );
    if moved {
        println!("  warning    [UAR046] {}", crate::cli::LOGIC_CHANGED);
    }
    let recovered = &audit.recovery;
    let from = match &recovered.checkpoint {
        Some(path) => format!(
            "checkpoint {} at version {}",
            path.display(),
            recovered.checkpoint_version
        ),
        None => "the beginning of the log".to_string(),
    };
    println!(
        "  recovered  {from}, then {} transaction(s) / {} record(s)",
        recovered.replayed, recovered.records
    );
    if let Some(torn) = &recovered.torn {
        println!("  torn tail  {torn}");
    }
    for (path, why) in &recovered.refused {
        println!("  refused    {}: {why}", path.display());
    }
    println!(
        "  isolation  {} transaction(s), each naming the version it read from, with no gap in the chain",
        promises.len()
    );
    println!(
        "  derived    {} entr(ies) rebuilt from the state, never read from a file{}",
        checks.entries,
        match checks.agrees {
            Some(true) => ", and the whole-journal replay produces the same state",
            Some(false) => ", and the whole-journal replay DISAGREES",
            None => " (no checkpoint to compare against)",
        }
    );
    if history.is_empty() {
        println!("  history    the store has committed nothing");
    } else {
        println!(
            "  history    the last {} transaction(s), one row per record:",
            history.len()
        );
        // The version a frame produced and the version it believed it read from are columns, because that chain of
        // beliefs is the whole report: scanning twenty rows should show the arithmetic lining up without anyone
        // counting indentation. Each record keeps its own sentence whole, which is why no width is asked for.
        let mut table = Table::new(&["version", "read", "record"], &[true, true, false]);
        for (version, expects, records) in &history {
            for record in records {
                table.push(&[&format!("v{version}"), &format!("v{expects}"), record]);
            }
        }
        for line in table.draw("    ", None) {
            println!("{line}");
        }
    }
    // The store was verified either way, so a refused prune is the only thing that can make this exit 1: the caller
    // asked for something that did not happen, and a script must not read the audit as a success of the ask.
    if refused { Code::Rejected } else { Code::Ok }
}

/// What an audit can establish about a directory beyond having read it.
struct Checks {
    /// Whether replaying every transaction produces the state the checkpoint and tail produced. `None` when
    /// recovery replayed from the beginning, because then both paths are the same path and the question —
    /// does the checkpoint tell the truth? — has no content.
    agrees: Option<bool>,
    entries: usize,
    sections: (usize, usize, usize),
    digest: u64,
}

/// Re-derive everything from the bytes, by a route the open path did not take.
fn check(
    dir: &Path,
    header: &StoreHeader,
    audit: &Audit,
    schema: &Schema,
) -> Result<Checks, Error> {
    // First, and before any byte is counted: a directory that holds concepts this definition does not declare
    // is not a damaged store but a different application's store, and saying so is more useful than a replay.
    schema.check(&audit.state)?;
    let agrees = if audit.recovery.replayed_from_the_beginning() {
        None
    } else {
        // A checkpoint is a claim about a version. The only way to test the claim offline is to refuse to
        // believe it and replay the journal from the first transaction, which is what this does. Read-only on
        // purpose: an audit that found a torn tail reports it, and the bytes stay for a writer to decide over.
        let replay = Journal::read(&Store::journal_path(dir), header)?;
        let mut whole = Graph::new();
        for frame in &replay.frames {
            whole.fold_all(&frame.records)?;
        }
        Some(whole.digest()? == audit.digest()?)
    };
    // Rebuilding the derived answers proves they *are* derivable. Nothing here reads an index from disk,
    // because a store that could is a store whose derived facts have become authoritative.
    let indexes = Indexes::build(&audit.state, audit.version)?;
    indexes.verify(&audit.state)?;
    Ok(Checks {
        agrees,
        entries: indexes.entries(),
        sections: indexes.sections(),
        digest: indexes.digest()?,
    })
}

/// A store that could not be believed, reported with the code that says why.
///
/// This is exit `1` and not `2`: the command ran, read the directory and got an answer. The answer is that
/// the state is not trustworthy, which is a verdict about the application's file rather than a mistake in the
/// command line.
///
/// It takes a [`Diagnostic`] rather than an error because two engines can make this report fail: the memory
/// engine, which cannot read the bytes, and the transaction engine, which can read them and finds that they
/// describe two histories at once. Both already render themselves as one diagnostic, and a report that needed
/// a second shape for the second refusal would be a report nobody checks.
///
/// The verdict travels beside the problem because they are not the same finding: a directory can be
/// unambiguously this application's (`current`) and still hold a log that cannot be believed, and the two
/// answers send a caller to different things to fix.
fn damaged(asked: &Asked, verdict: &Verdict, problem: Diagnostic) -> Code {
    let ir = asked.ir;
    if asked.json {
        emit(serde_json::json!({
            "command": "memory",
            "file": asked.file,
            "app": ir.app.name,
            "version": ir.app.version.to_string(),
            "store": asked.dir.display().to_string(),
            "status": "not believed",
            "accepted": false,
            "lifecycle": verdict_json(verdict),
            "header": {
                "format": asked.header.format,
                "app": format!("{:x}", asked.header.app),
                "schema": asked.header.version.to_string(),
                "identity_scheme": asked.header.identity_scheme,
            },
            "failure": {
                "severity": problem.severity.as_str(),
                "code": problem.code,
                "location": problem.location.to_string(),
                "message": problem.message,
                "hint": problem.hint,
            },
            "diagnostics": asked.compiled,
            "note": "nothing was repaired: a store that cannot be read whole must not be written",
        }));
    } else {
        println!("not believed  '{}'", asked.dir.display());
        println!(
            "{}",
            lifecycle_line(verdict.word(), SnapshotPolicy::CURRENT)
        );
        println!("{problem}");
    }
    Code::Rejected
}
