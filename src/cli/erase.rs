//! `uar erase --state <dir> --confirm <app>` — the one command in this build that destroys a store.
//!
//! # Why it takes no definition file
//!
//! Every other command asks a question about a definition *and* a directory, so it compiles first and then opens.
//! This one asks whether a directory should stop existing, and the only fact it needs from the definition is the
//! application's name — which is what `--confirm` is. Requiring the file would make the destructive command fail
//! when the definition had already moved or gone missing, which is precisely the moment a person needs to be able
//! to clean up; and reading it would invite the wrong comparison, since a definition's name is a string in a
//! document while a store's is an identity in a header. So the name typed at `--confirm` is minted through the
//! same canonical path the compiler mints an application identity from
//! ([`app_path`](crate::definition::ir::app_path)), and compared against the header. Nothing else is consulted,
//! which also means nothing else can disagree with the answer.
//!
//! # Where its exit codes sit, and why they are not the `--state` ones
//!
//! `2` is a mistake in the command: no `--state`, no `--confirm`, a definition file in the way. `1` is the
//! command having run and refused: the name does not match the header, or the header cannot be read. `0` is the
//! store being gone.
//!
//! A refusal is exit `1` rather than `2` because the *engine* decided it, and a script that wants to destroy a
//! directory it is not sure of needs to distinguish "you asked me wrongly" from "the directory said no". The
//! three commands that read a state draw the same line at the same place — see the exit-code section of
//! [`cli`](super) — and the refusal block below is the same shape they print.
//!
//! # What it deletes, and what it leaves
//!
//! Only the journal and the checkpoints, and only after [the erase act](crate::lifecycle::erase) reads the header
//! successfully. A directory holding a person's own files is not emptied, an absent store is refused rather than
//! reported as a success, and there is no flag that deletes history while keeping the store: the log is
//! append-only, so `erase` is the only deletion, and one store at a time is the largest blast radius this command
//! line has.

use std::path::Path;

use crate::cli::{CliError, Code, emit};
use crate::lifecycle::erase;

/// Destroy one store, or refuse, and print whichever happened.
///
/// The directory and the confirmation are printed in every document, accepted or not: after a deletion the report is
/// the only evidence left that anything was there, and a report naming neither is a sentence about nothing.
pub(super) fn destroy(json: bool, dir: &Path, confirm: &str) -> Result<Code, CliError> {
    let outcome = erase(dir, confirm);
    match outcome {
        Ok(erased) => {
            if json {
                emit(serde_json::json!({
                    "command": "erase",
                    "store": erased.dir.display().to_string(),
                    "confirmed": confirm,
                    "status": "erased",
                    "accepted": true,
                    // What the store was, read while it still existed. `app` is an identity and not a name,
                    // because the header holds an identity and no definition was compiled to name it.
                    "erased": {
                        "app": format!("{:#018x}", erased.app),
                        "version": erased.version.to_string(),
                        "journal_bytes": erased.journal_bytes,
                        "checkpoints": erased.checkpoints,
                    },
                }));
            } else {
                println!("{}", erased.line());
                println!(
                    "  left       every other file in the directory, which this command does not own"
                );
            }
            Ok(Code::Ok)
        }
        Err(failure) => {
            let problem = failure.diagnostic();
            if json {
                emit(serde_json::json!({
                    "command": "erase",
                    "store": dir.display().to_string(),
                    "confirmed": confirm,
                    "status": "not erased",
                    "accepted": false,
                    "failure": {
                        "severity": problem.severity.as_str(),
                        "code": problem.code,
                        "location": problem.location.to_string(),
                        "message": problem.message,
                        "hint": problem.hint,
                    },
                    "note": "nothing was deleted: a store this command cannot identify is not its to destroy",
                }));
            } else {
                println!("not erased  '{}'", dir.display());
                println!("{problem}");
            }
            Ok(Code::Rejected)
        }
    }
}
