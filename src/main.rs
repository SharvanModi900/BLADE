//! The `uar` executable.
//!
//! Deliberately one statement. Everything the command line does lives in [`uar::cli`], so the
//! behaviour is reachable from tests and from a future embedder without spawning a process, and the
//! binary stays what it is: one process, one entry point.

use std::process::ExitCode;

fn main() -> ExitCode {
    uar::cli::run_from_env()
}
